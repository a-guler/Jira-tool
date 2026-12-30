//! Missing stories: behaviour the system has (it is tested, or reported in NCRs and bugs) or that an
//! epic promises, but that no story describes.
//!
//! 1. Find: tests linked to no story, and NCRs / bugs linked to no story, are compared with the
//!    stories (embedding model, else shared words); what no story covers is grouped by similarity and
//!    the AI names each group and says whether a story already covers it. Epics' descriptions are
//!    compared with their stories; a behaviour only counts when the AI quotes it from the epic.
//! 2. Draft: for a gap the user picks, the AI writes one story from the evidence only (user story,
//!    Given/When/Then criteria each tied to evidence keys, open questions), checked by rules.
//! 3. Publish: after review the story is created in Jira, put under its epic and linked to its
//!    evidence. Nothing is written to Jira before that, and dry run is respected.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::{anyhow, bail, Result};
use futures::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{complete_json_with, Entries, Learned, NoAnswers, Together};
use crate::ai_work::Work;
use crate::analyzer::{
    clip, coverage_map, fingerprint, language_rule, shorten, wait_cancelled, Analyzer,
};
use crate::answer::jira_key;
use crate::embed::{cosine, embed_cached, issue_text};
use crate::fit;
use crate::jira::NewIssue;
use crate::models::Issue;
use crate::progress::{Stage, Tracker};
use crate::types::match_types;

pub const NAME_SYSTEM: &str = "You are a requirements engineer looking for behaviour of a system \
that is tested or reported but never written down as a user story. You get groups of evidence: test \
cases, non-conformance reports (NCRs) and bugs that are linked to no story, each group with the \
existing stories nearest to it, and the project's epics.
For each group answer:
- covered_by: the key of an existing story that already describes this behaviour (then it is not \
  missing; the evidence only needs a link), or empty.
- title: a short name of the missing story (max 80 characters), e.g. \"Wishlist keeps saved products\".
- behaviour: one sentence: what the system does, as the evidence shows it. Do not add anything the \
  evidence does not show.
- why: one sentence: why this looks like a missing story (e.g. \"3 tests check it, no story describes it\").
- confidence: high (several items or one clear test of a distinct function), medium, or low (vague \
  or the items may not belong together).
- epic: the key of the epic it clearly belongs to, or empty.
- parts: a story is ONE feature a user can pick or use on its own: one tool, command, button, \
  screen, panel, report or setting. When the group's items name several features, the short titles \
  of the stories it should be, one per feature (2 or more); otherwise empty. Features that work alike are \
  still separate stories (\"Draw a line\", \"Draw a curve\", not \"Draw shapes\").
Answer for every group, using its number.";

pub const SPLIT_SYSTEM: &str = "You are a requirements engineer. A candidate user story, found from \
test cases, non-conformance reports, bugs or specification requirements that no story describes, \
covers several features. Split it into small stories that can each be built, tested and accepted on \
their own.
What is one story: ONE feature a user can pick or use on its own - one tool, command, button, menu \
item, screen, panel, report, export or setting. Read the candidate and every item word by word: each \
feature they name separately gets its own story, even when it works like the others.
What stays in a story: the cases of that one feature (normal use, errors, limits, cancel, undo), and \
options of that one feature when the text shows them as settings of it (e.g. \"rectangle with \
rounded or slanted corners\" when it is one rectangle tool). Never split by test type or error case.
What is NOT a story: a family of features (\"Draw shapes\", \"Measurement tools\", \"Panel \
functions\"). That is the group name, not a story.
Example: \"The drawing panel lets the user draw lines, curves and curved arrows, add stars, measure \
distance over several points, hide or show measurements and see all results in a measurement panel\" \
-> Draw a line / Draw a curve / Draw a curved arrow / Add a star / Measure distance over several \
points / Hide and show measurements / See all measurement results in the measurement panel; group: \
Drawing panel. (\"Hide and show\" is one toggle, so one story.)
For each story: title (max 80 characters, in the style of the given title, naming exactly one \
feature), behaviour (one sentence, from the evidence only), evidence (the keys of the items that show \
this feature; an item that names several features goes to each of their stories; every item in at \
least one story).
group: a short name for all of them together, as an epic would be named.
Check before answering: a title with \"and\", a comma, a slash or a plural family word (shapes, \
tools, functions, options) names more than one feature - split it, unless it is one toggle or one \
setting. As many stories as there are features; when it is really one feature, return one.";

pub const EPIC_SYSTEM: &str = "You are a requirements engineer checking whether each epic is fully \
broken down into stories. You get epics with their description and the stories under them.
For each epic list the functions or behaviours that the epic's description explicitly mentions but \
that none of its stories covers. For each: epic (key), title (a short story name, max 80 characters), \
behaviour (one sentence), quote (the exact words from the epic's description that mention it, copied \
word for word). List nothing that is not in the description. An epic may have no gaps.";

pub const STORY_SYSTEM: &str = "You are a requirements engineer documenting behaviour that already \
exists in a system but was never written down as a user story. You get the evidence (test cases, \
non-conformance reports, bugs, an epic's description and/or requirements from a specification \
document) and examples of the project's stories.
Write ONE user story that describes this existing behaviour. A story is one capability a user \
can use on its own (one tool, command, screen, panel, report or setting). When the evidence names \
several such features, write the story for the main one and list the others in split.
- Describe only what the evidence shows. Do not invent features, limits, numbers, roles, messages or \
  time-outs that are not in the evidence. When something a story needs is unclear, add an open question.
- summary: short, in the style of the project's stories (max 100 characters).
- user_story: \"As a <role>, I want <goal>, so that <benefit>.\"
- description: 1-4 sentences of context: what the behaviour is and where it appears. No implementation.
- acceptance_criteria: 2-8 criteria in Given/When/Then form, each testable, unambiguous and with an \
  observable result. evidence: the keys of the items each criterion comes from. Include the error or \
  limit case when the evidence shows one; for an NCR or bug include the criterion that prevents it.
- open_questions: what the product owner must confirm (may be empty).
- split: when the behaviour is really several stories, their short titles; otherwise empty.";

pub const CATEGORY_SYSTEM: &str = "You are a test engineer and systems engineer checking whether \
the stories of each component cover the usual quality concerns, not only the functions. You get \
components, each with its stories and with the tests, non-conformance reports (NCRs) and bugs about it.
The categories are: error handling, permissions, security, performance and limits, data validation, \
audit and logging, interfaces, data retention and migration, accessibility, notifications.
For each component list the categories that clearly matter for it but that none of its stories covers. \
A category matters only when the evidence shows it: a test or NCR checks such behaviour (an error \
message, a lock-out, a time-out, a role check), or the stories' functions plainly need it (a payment \
needs error handling; a login needs security). For each: component (as given), category (exactly as \
listed), title (a short story name, max 80 characters), behaviour (one sentence: what a story should \
state), evidence (keys of the listed tests, NCRs or bugs that show it; may be empty), why (one \
sentence). At most 3 per component; list nothing for a component whose stories cover it.";

pub const CATEGORIES: &[&str] = &[
    "error handling",
    "permissions",
    "security",
    "performance and limits",
    "data validation",
    "audit and logging",
    "interfaces",
    "data retention and migration",
    "accessibility",
    "notifications",
];

/// Components checked against the checklist (those with the most stories), per AI request.
const CHECK_COMPONENTS: usize = 12;
const COMPONENTS_PER_CALL: usize = 4;

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct CategoryGaps {
    pub gaps: Vec<CategoryGap>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct CategoryGap {
    pub component: String,
    pub category: String,
    pub title: String,
    #[serde(default)]
    pub behaviour: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub why: String,
}

/// Bump when the prompts or the result formats change, so cached answers are not re-used.
const STORIES_VERSION: &str = "stories-3";
/// Most groups and epics per AI request.
const GROUPS_PER_CALL: usize = 15;
const EPICS_PER_CALL: usize = 8;
/// Most groups looked at in one run (the largest first) and items per group.
const MAX_GROUPS: usize = 60;
const GROUP_SIZE: usize = 12;
/// Words that make a criterion hard to test.
const VAGUE: &[&str] = &[
    "fast",
    "quickly",
    "user-friendly",
    "user friendly",
    "easy",
    "easily",
    "appropriate",
    "properly",
    "correctly",
    "etc",
    "as needed",
    "if possible",
    "sufficient",
    "reasonable",
    "intuitive",
    "hızlı",
    "kolay",
    "uygun",
    "düzgün",
    "vb.",
    "gerekirse",
    "makul",
];

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Naming {
    pub gaps: Vec<NamedGap>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct NamedGap {
    /// The group's number
    pub group: u32,
    #[serde(default)]
    pub covered_by: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub behaviour: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["high", "medium", "low"]))]
    pub confidence: String,
    #[serde(default)]
    pub epic: String,
    #[serde(default)]
    pub parts: Vec<String>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Split {
    #[serde(default)]
    pub group: String,
    pub stories: Vec<SplitPart>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SplitPart {
    pub title: String,
    #[serde(default)]
    pub behaviour: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct EpicGaps {
    pub gaps: Vec<EpicGap>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct EpicGap {
    pub epic: String,
    pub title: String,
    #[serde(default)]
    pub behaviour: String,
    #[serde(default)]
    pub quote: String,
}

/// A draft saved before the model's mixed quotes were read correctly: the rest of the answer in
/// its user story or description is put back into the fields it belongs to.
fn repair_draft(d: &mut Value) {
    let text_of = |k: &str| d[k].as_str().unwrap_or_default().to_string();
    if !["summary", "user_story", "description"]
        .iter()
        .any(|k| text_of(k).contains("','") || text_of(k).contains("', '"))
    {
        return;
    }
    let mut v = json!({
        "summary": d["summary"], "user_story": d["user_story"], "description": d["description"],
        "acceptance_criteria": d["criteria"], "open_questions": d["questions"], "split": d["split"],
    });
    let keys: std::collections::BTreeSet<String> = [
        "summary",
        "user_story",
        "description",
        "acceptance_criteria",
        "open_questions",
        "split",
        "text",
        "evidence",
    ]
    .iter()
    .map(|k| k.to_string())
    .collect();
    crate::ai::fix_mixed_quotes(&mut v, &keys);
    if v["user_story"] == d["user_story"]
        && v["summary"] == d["summary"]
        && v["description"] == d["description"]
    {
        return;
    }
    for (from, to) in [
        ("summary", "summary"),
        ("user_story", "user_story"),
        ("description", "description"),
        ("acceptance_criteria", "criteria"),
        ("open_questions", "questions"),
        ("split", "split"),
    ] {
        d[to] = v[from].clone();
    }
    // the checks were made on the broken draft
    let has_criteria = d["criteria"].as_array().is_some_and(|c| !c.is_empty());
    if let Some(checks) = d["checks"].as_array_mut() {
        checks.retain(|c| !(has_criteria && c == "No acceptance criteria."));
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct StoryDraft {
    pub summary: String,
    #[serde(default)]
    pub user_story: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    #[schemars(length(min = 1))]
    pub acceptance_criteria: Vec<Criterion>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub split: Vec<String>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Criterion {
    pub text: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// Similarity between texts: the embedding model's, else the share of words they have in common.
pub(crate) enum Vectors {
    Embedded(Vec<Vec<f32>>),
    Words(Vec<BTreeSet<String>>),
}
impl Vectors {
    /// Without an embedding model.
    pub(crate) fn of_words(texts: &[String]) -> Self {
        Vectors::Words(texts.iter().map(|t| words(t)).collect())
    }
    pub(crate) fn sim(&self, a: usize, b: usize) -> f32 {
        match self {
            Vectors::Embedded(v) => cosine(&v[a], &v[b]),
            Vectors::Words(w) => {
                let (x, y) = (&w[a], &w[b]);
                if x.is_empty() || y.is_empty() {
                    return 0.0;
                }
                2.0 * x.intersection(y).count() as f32 / (x.len() + y.len()) as f32
            }
        }
    }
    pub(crate) fn embedded(&self) -> bool {
        matches!(self, Vectors::Embedded(_))
    }
}

/// Words that say nothing about what a text is about.
pub(crate) const FILLERS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "are", "can", "into", "when", "then",
    "given", "should", "shows", "show", "user", "users", "test", "verify", "check", "after",
    "before", "page", "click", "open", "ile", "için", "bir", "olarak", "veya",
];

/// Lower-case words of 3+ letters, without the most common filler words.
pub fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 && !FILLERS.contains(w))
        .map(String::from)
        .collect()
}

/// Thresholds (covered by a story, same group, duplicate draft) for the kind of similarity.
fn limits(a: &Analyzer, embedded: bool) -> (f32, f32, f32) {
    let (matched, dup) = a.sim_thresholds();
    if embedded {
        (matched, matched, dup)
    } else {
        (0.5, 0.34, 0.6)
    }
}

fn is_bug(i: &Issue) -> bool {
    let t = i.issue_type.to_lowercase();
    t == "bug" || t == "defect"
}

fn kind_of(i: &Issue, ncr_keys: &HashSet<String>) -> &'static str {
    if ncr_keys.contains(&i.key) {
        "ncr"
    } else if is_bug(i) {
        "bug"
    } else {
        "test"
    }
}

fn setting_key(project: &str) -> String {
    format!("stories:{project}")
}

/// In place of a specification document: a gap that is made of needs of projects which use the
/// product (`crate::portfolio`).
pub(crate) const PROJECT_NEEDS: &str = "portfolio";

/// A gap's id: stable across runs and app updates for the same evidence.
/// Only a safety cap on the size of one answer or request, not a rule: a gap is split into as
/// many stories as it has features.
pub const MAX_SPLIT: usize = 60;

fn gap_id(keys: &[String], extra: &str) -> String {
    let mut k = keys.to_vec();
    k.sort();
    let joined = k.join(",");
    format!("g{}", &fingerprint(&[&joined, extra])[..12])
}

fn evidence_text(i: &Issue) -> String {
    let mut t = format!("{} [{}] {}", i.key, i.issue_type, clip(&i.summary, 160));
    let body = clip(&i.test_text().replace('\n', " "), 1000);
    if !body.is_empty() {
        t.push_str(" | ");
        t.push_str(&body);
    }
    t
}

impl Analyzer {
    pub(crate) async fn vectors(&self, texts: &[String]) -> Vectors {
        if let Some(e) = &self.embedder {
            match embed_cached(e.as_ref(), &self.store, texts).await {
                Ok(v) => return Vectors::Embedded(v),
                Err(err) => tracing::warn!("embedding failed, comparing words instead: {err:#}"),
            }
        }
        Vectors::of_words(texts)
    }

    pub(crate) async fn epics_of(&self, project: &str) -> Vec<Issue> {
        let types = self.jira.issue_types(project).await.unwrap_or_default();
        let epic = match_types(&["Epic".to_string()], &types);
        let Some(t) = epic.first() else {
            return vec![];
        };
        self.jira
            .search(
                &format!("project = \"{project}\" AND issuetype = \"{t}\" ORDER BY key"),
                300,
            )
            .await
            .unwrap_or_default()
    }

    /// The saved result of the last search, with drafts.
    pub fn missing_stories(&self, project: &str) -> Result<Option<Value>> {
        let mut v: Option<Value> = self.store.get_setting(&setting_key(project))?;
        if let Some(gaps) = v.as_mut().and_then(|v| v["gaps"].as_array_mut()) {
            gaps.iter_mut()
                .filter(|g| g["draft"].is_object())
                .for_each(|g| repair_draft(&mut g["draft"]));
        }
        Ok(v)
    }

    /// Look for behaviour without a story. Keeps the gaps already drafted, published or dismissed.
    pub async fn find_missing_stories(&self, project: &str, tracker: &Tracker) -> Result<Value> {
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::Fetch);
        // stories, tests, NCRs and epics at the same time
        let (fetched, ncrs, epics) = tokio::join!(
            self.fetch_all(project),
            self.fetch_ncrs_with_note(project),
            self.epics_of(project)
        );
        let fetched = fetched?;
        let mut notes: Vec<String> = fetched.notes.clone();
        // behaviour with a finished story has a story
        let all = fetched.all();
        let (reqs, mut tests) = (fetched.reqs, fetched.tests);
        // what a test shows is often only in its steps
        notes.extend(self.read_steps(&mut tests, &HashSet::new()).await);
        let ncrs = match ncrs {
            Ok((n, note)) => {
                notes.extend(note);
                n
            }
            Err(e) => {
                notes.push(format!("NCRs not read: {e:#}"));
                vec![]
            }
        };
        let epic_keys: HashSet<&str> = epics.iter().map(|e| e.key.as_str()).collect();
        let ncr_keys: HashSet<String> = ncrs.iter().map(|n| n.key.clone()).collect();
        let stories: Vec<&Issue> = all
            .iter()
            .filter(|r| {
                !is_bug(r) && !ncr_keys.contains(&r.key) && !epic_keys.contains(r.key.as_str())
            })
            .collect();
        let story_keys: HashSet<&str> = stories.iter().map(|s| s.key.as_str()).collect();
        // linked to a story in either direction
        let linked_to_story = |i: &Issue| {
            i.links.iter().any(|l| story_keys.contains(l.key.as_str()))
                || stories
                    .iter()
                    .any(|s| s.links.iter().any(|l| l.key == i.key))
        };
        let cov = coverage_map(&all, &tests);
        let tested: HashSet<&str> = cov
            .iter()
            .filter(|(k, _)| story_keys.contains(k.as_str()))
            .flat_map(|(_, v)| v.iter().map(|t| t.key.as_str()))
            .collect();
        let mut evidence: Vec<&Issue> = tests
            .iter()
            .filter(|t| !tested.contains(t.key.as_str()) && !linked_to_story(t))
            .collect();
        let orphan_tests = evidence.len();
        let reports: Vec<&Issue> = reqs
            .iter()
            .filter(|r| is_bug(r))
            .chain(ncrs.iter())
            .filter(|r| !linked_to_story(r))
            .collect();
        let orphan_reports = reports.len();
        evidence.extend(reports);

        // compare with the stories
        tracker.stage(Stage::Embed);
        let mut texts: Vec<String> = evidence.iter().map(|i| issue_text(i)).collect();
        texts.extend(stories.iter().map(|s| issue_text(s)));
        let vecs = self.vectors(&texts).await;
        let (covered_at, group_at, _) = limits(self, vecs.embedded());
        let n = evidence.len();
        let mut nearest: Vec<Vec<(usize, f32)>> = Vec::with_capacity(n);
        let mut left: Vec<usize> = Vec::new();
        let mut covered = 0usize;
        for e in 0..n {
            let mut near: Vec<(usize, f32)> = (0..stories.len())
                .map(|s| (s, vecs.sim(e, n + s)))
                .collect();
            near.sort_by(|a, b| b.1.total_cmp(&a.1));
            near.truncate(3);
            if near.first().is_some_and(|(_, sim)| *sim >= covered_at) {
                covered += 1;
            } else {
                left.push(e);
            }
            nearest.push(near);
        }
        // group what is left: each item joins the first group it is close enough to
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for e in left {
            match groups
                .iter_mut()
                .find(|g| g.len() < GROUP_SIZE && g.iter().any(|m| vecs.sim(e, *m) >= group_at))
            {
                Some(g) => g.push(e),
                None => groups.push(vec![e]),
            }
        }
        groups.sort_by_key(|g| std::cmp::Reverse(g.len()));
        if groups.len() > MAX_GROUPS {
            notes.push(format!(
                "{} groups found; the {MAX_GROUPS} largest are shown.",
                groups.len()
            ));
            groups.truncate(MAX_GROUPS);
        }

        // the AI names the groups and checks them against the nearest stories; epics are checked
        let lang = language_rule(&self.s.output_language);
        let name_system = format!(
            "{NAME_SYSTEM}{}{lang}",
            self.knowledge(project).story_rules_text()
        );
        let epic_system = format!("{EPIC_SYSTEM}{lang}");
        let epics_text = if epics.is_empty() {
            "(none)".to_string()
        } else {
            epics
                .iter()
                .map(|e| format!("- {} {}", e.key, clip(&e.summary, 100)))
                .collect::<Vec<_>>()
                .join("\n")
        };
        // system, text before the entries, entries, kind (0 groups, 1 epics, 2 checklist)
        type Call = (String, String, Vec<(String, String)>, u8);
        let mut calls: Vec<Call> = Vec::new();
        let head = format!("Project {project}.\nEPICS\n{epics_text}\n\nGROUPS");
        let mut entries = vec![];
        for (g, members) in groups.iter().enumerate() {
            let no = g + 1;
            let mut user = format!("=== Group {no}\nEvidence:\n");
            for m in members {
                user.push_str(&format!("- {}\n", evidence_text(evidence[*m])));
            }
            user.push_str("Nearest existing stories:\n");
            let mut seen = BTreeSet::new();
            for m in members {
                for (s, _) in &nearest[*m] {
                    if seen.insert(*s) {
                        let st = stories[*s];
                        user.push_str(&format!("- {} {}\n", st.key, clip(&st.summary, 120)));
                    }
                }
            }
            if seen.is_empty() {
                user.push_str("(none)\n");
            }
            entries.push((no.to_string(), user.trim_end().to_string()));
        }
        for entries in fit::batches(entries, GROUPS_PER_CALL, |e| &e.1) {
            calls.push((name_system.clone(), head.clone(), entries, 0));
        }
        let children = |e: &Issue| -> Vec<&Issue> {
            stories
                .iter()
                .copied()
                .filter(|s| {
                    s.parent == e.key
                        || s.links.iter().any(|l| l.key == e.key)
                        || e.links.iter().any(|l| l.key == s.key)
                })
                .collect()
        };
        let described: Vec<&Issue> = epics
            .iter()
            .filter(|e| e.description.trim().chars().count() >= 40)
            .collect();
        for chunk in described.chunks(EPICS_PER_CALL) {
            let mut entries = vec![];
            for e in chunk {
                let kids = children(e);
                let mut user = String::new();
                user.push_str(&format!(
                    "=== EPIC {} {}\nDescription:\n{}\nStories under it ({}):\n",
                    e.key,
                    e.summary,
                    fit::text(&e.key, &e.description, fit::ISSUE),
                    kids.len()
                ));
                for k in kids.iter().take(60) {
                    user.push_str(&format!("- {} {}\n", k.key, clip(&k.summary, 120)));
                }
                entries.push((e.key.clone(), user.trim_end().to_string()));
            }
            calls.push((
                epic_system.clone(),
                format!("Project {project}."),
                entries,
                1,
            ));
        }
        // the checklist: per component, the stories and the tests, NCRs and bugs about it
        let mut comps: BTreeMap<String, Vec<&Issue>> = BTreeMap::new();
        for s in &stories {
            for c in &s.components {
                comps.entry(c.clone()).or_default().push(s);
            }
        }
        if comps.is_empty() && stories.len() >= 3 {
            comps.insert(String::new(), stories.clone());
        }
        let mut comps: Vec<(String, Vec<&Issue>)> =
            comps.into_iter().filter(|(_, v)| v.len() >= 2).collect();
        comps.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
        comps.truncate(CHECK_COMPONENTS);
        let about = |c: &str| -> Vec<&Issue> {
            let mut v: Vec<&Issue> = ncrs
                .iter()
                .chain(reqs.iter().filter(|r| is_bug(r)))
                .chain(tests.iter())
                .filter(|i| c.is_empty() || i.components.iter().any(|x| x == c))
                .collect();
            v.truncate(40);
            v
        };
        let category_system = format!("{CATEGORY_SYSTEM}{lang}");
        for chunk in comps.chunks(COMPONENTS_PER_CALL) {
            let mut entries = vec![];
            for (c, st) in chunk {
                let mut user = String::new();
                user.push_str(&format!(
                    "=== COMPONENT {}\nStories ({}):\n",
                    if c.is_empty() { "(whole project)" } else { c },
                    st.len()
                ));
                for s in st.iter().take(60) {
                    user.push_str(&format!("- {} {}\n", s.key, clip(&s.summary, 120)));
                }
                user.push_str("Tests, NCRs and bugs about it:\n");
                let items = about(c);
                if items.is_empty() {
                    user.push_str("(none)\n");
                }
                for i in items {
                    user.push_str(&format!(
                        "- {} [{}] {}\n",
                        i.key,
                        kind_of(i, &ncr_keys),
                        clip(&i.summary, 120)
                    ));
                }
                entries.push((c.clone(), user.trim_end().to_string()));
            }
            calls.push((
                category_system.clone(),
                format!("Project {project}."),
                entries,
                2,
            ));
        }
        tracker.set_total(calls.len());
        tracker.stage(Stage::Stories);
        let learned = &Learned::default();
        // the kind, the answer, the entries without one, and why
        type Answered = (u8, Value, usize, Option<anyhow::Error>);
        let answers: Vec<Answered> = stream::iter(calls)
            .map(|(system, head, entries, kind)| async move {
                let stop = || tracker.cancelled() || tracker.over_budget();
                let of = entries.len();
                if stop() {
                    return (kind, Value::Null, of, None);
                }
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system: &system,
                    head: &head,
                    entries,
                    learned,
                    stop: &stop,
                };
                let user = question.whole() + "\n";
                let work = if kind == 0 {
                    Work::Checks
                } else {
                    Work::Analysis
                };
                let fp = self.fingerprint(work, &format!("{STORIES_VERSION}{system}"), &user);
                let item = format!("stories:{}", &fp[..16]);
                if let Ok(Some(v)) = self.store.cached_result(project, &item, &fp) {
                    tracker.batch_done(1, 0);
                    return (kind, v, 0, None);
                }
                fn gaps<T>(t: Together<T>, list: fn(T) -> Vec<Value>) -> Answer {
                    let all: Vec<Value> = t.answers.into_iter().flat_map(list).collect();
                    (json!({ "gaps": all }), t.failed, t.error)
                }
                type Answer = (Value, usize, Option<anyhow::Error>);
                let call = async {
                    match kind {
                        2 => gaps(question.together::<CategoryGaps>().await, |g| {
                            g.gaps.into_iter().map(|g| json!(g)).collect()
                        }),
                        1 => gaps(question.together::<EpicGaps>().await, |g| {
                            g.gaps.into_iter().map(|g| json!(g)).collect()
                        }),
                        _ => {
                            let r = question
                                .each(false, |n: Naming| {
                                    let named = |g: NamedGap| (g.group.to_string(), g);
                                    n.gaps.into_iter().map(named).collect()
                                })
                                .await;
                            let failed = of - r.found.len();
                            let all: Vec<Value> = r
                                .found
                                .into_iter()
                                .map(|(i, g)| {
                                    let group = question.entries[i].0.parse().unwrap_or(g.group);
                                    json!(NamedGap { group, ..g })
                                })
                                .collect();
                            (json!({ "gaps": all }), failed, r.error)
                        }
                    }
                };
                let (v, failed, why) = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return (kind, Value::Null, of, None),
                };
                if failed == 0 {
                    let _ = self.store.put_cached_result(project, &item, &fp, &v);
                }
                let none = usize::from(failed == of);
                tracker.batch_done(1 - none, none);
                (kind, v, failed, why)
            })
            .buffer_unordered(self.s.ai_concurrency.max(3))
            .collect()
            .await;
        if tracker.cancelled() {
            return Err(crate::analyzer::Cancelled.into());
        }
        let mut named: BTreeMap<usize, NamedGap> = BTreeMap::new();
        let mut epic_gaps: Vec<EpicGap> = Vec::new();
        let mut category_gaps: Vec<CategoryGap> = Vec::new();
        let mut failed = [0; 3];
        let (asked, mut answered, mut why) = (answers.len(), 0, None);
        for (kind, v, n, e) in answers {
            failed[kind as usize] += n;
            why = why.or(e);
            if v.is_null() {
                continue;
            }
            answered += usize::from(n == 0 || v["gaps"].as_array().is_some_and(|g| !g.is_empty()));
            match kind {
                0 => {
                    for g in serde_json::from_value::<Naming>(v).unwrap_or_default().gaps {
                        named.insert(g.group as usize, g);
                    }
                }
                1 => epic_gaps.extend(
                    serde_json::from_value::<EpicGaps>(v)
                        .unwrap_or_default()
                        .gaps,
                ),
                _ => category_gaps.extend(
                    serde_json::from_value::<CategoryGaps>(v)
                        .unwrap_or_default()
                        .gaps,
                ),
            }
        }
        let why = why.map_or_else(String::new, |e| format!("{e:#}"));
        if asked > 0 && answered == 0 && self.store.get_setting(&setting_key(project))?.is_some() {
            return Err(NoAnswers {
                what: "groups, epics and components",
                of: failed.iter().sum(),
                why,
            }
            .into());
        }
        let failed_kinds: Vec<usize> = (0..3).filter(|k| failed[*k] > 0).collect();
        let without = [
            (failed[0], "groups are named after their first item"),
            (failed[1], "epics were not compared with their stories"),
            (
                failed[2],
                "components were not checked for missing categories",
            ),
        ];
        let without: Vec<String> = without
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect();
        if !without.is_empty() {
            notes.push(format!(
                "Without an answer of the AI: {}. Search again to complete the list.",
                without.join("; ")
            ));
            if !why.is_empty() {
                notes.push(format!("Reason: {why}"));
            }
        }

        let today = crate::dates::today().to_string();
        let mut gaps: Vec<Value> = Vec::new();
        let mut covered_by_ai = 0;
        for (g, members) in groups.iter().enumerate() {
            let ng = named.remove(&(g + 1)).unwrap_or_default();
            let covered_key = jira_key(&ng.covered_by);
            if !covered_key.is_empty() && story_keys.contains(covered_key.as_str()) {
                covered_by_ai += 1;
                continue;
            }
            let items: Vec<&Issue> = members.iter().map(|m| evidence[*m]).collect();
            let keys: Vec<String> = items.iter().map(|i| i.key.clone()).collect();
            let kinds: BTreeSet<&str> = items.iter().map(|i| kind_of(i, &ncr_keys)).collect();
            let title = if ng.title.trim().is_empty() {
                shorten(&items[0].summary, 80)
            } else {
                shorten(&ng.title, 100)
            };
            let epic = jira_key(&ng.epic);
            let mut near: Vec<Value> = Vec::new();
            let mut seen = BTreeSet::new();
            for m in members {
                for (s, sim) in &nearest[*m] {
                    if *sim > 0.0 && seen.insert(*s) {
                        near.push(json!({"key": stories[*s].key, "summary": stories[*s].summary}));
                    }
                }
            }
            near.truncate(3);
            let confidence = match ng.confidence.trim().to_lowercase().as_str() {
                c @ ("high" | "medium" | "low") => c.to_string(),
                _ if items.len() >= 2 => "medium".into(),
                _ => "low".into(),
            };
            gaps.push(json!({
                "id": gap_id(&keys, ""),
                "source": if kinds.len() > 1 { "mixed" } else { kinds.iter().next().copied().unwrap_or("test") },
                "title": title,
                "behaviour": clip(&ng.behaviour, 400),
                "why": clip(&ng.why, 300),
                "confidence": confidence,
                "epic": if epic_keys.contains(epic.as_str()) { json!(epic) } else { Value::Null },
                "evidence": items.iter().map(|i| json!({
                    "key": i.key, "type": i.issue_type, "kind": kind_of(i, &ncr_keys),
                    "summary": i.summary, "status": i.status, "done": i.done,
                })).collect::<Vec<_>>(),
                "components": items.iter().flat_map(|i| i.components.clone()).collect::<BTreeSet<_>>(),
                "near": near,
                "status": "open",
                "found_at": today,
                "parts": ng.parts.iter().map(|p| shorten(p, 100)).filter(|p| !p.is_empty()).take(MAX_SPLIT).collect::<Vec<_>>(),
            }));
        }
        // epic gaps: only with a quote that is really in the epic, and not already a story
        let squash = |t: &str| {
            t.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        };
        let epic_gaps: Vec<(EpicGap, &Issue)> = epic_gaps
            .into_iter()
            .filter_map(|g| {
                let e = described
                    .iter()
                    .find(|e| e.key.eq_ignore_ascii_case(&jira_key(&g.epic)))?;
                let quote = squash(&g.quote);
                (!quote.is_empty()
                    && !g.title.trim().is_empty()
                    && squash(&e.description).contains(&quote))
                .then_some((g, *e))
            })
            .collect();
        if !epic_gaps.is_empty() {
            let mut t: Vec<String> = epic_gaps
                .iter()
                .map(|(g, _)| format!("{}\n{}", g.title, g.behaviour))
                .collect();
            t.extend(stories.iter().map(|s| issue_text(s)));
            let v = self.vectors(&t).await;
            // the AI already compared it with the epic's stories: only a near copy elsewhere counts
            let (_, _, dup) = limits(self, v.embedded());
            let k = epic_gaps.len();
            for (n, (g, e)) in epic_gaps.iter().enumerate() {
                if (0..stories.len()).any(|s| v.sim(n, k + s) >= dup) {
                    covered_by_ai += 1;
                    continue;
                }
                gaps.push(json!({
                    "id": gap_id(std::slice::from_ref(&e.key), &squash(&g.quote)),
                    "source": "epic",
                    "title": shorten(&g.title, 100),
                    "behaviour": clip(&g.behaviour, 400),
                    "why": format!("The epic mentions it; none of its {} stories covers it.", children(e).len()),
                    "quote": clip(&g.quote, 400),
                    "confidence": "medium",
                    "epic": e.key,
                    "evidence": [{"key": e.key, "type": e.issue_type, "kind": "epic", "summary": e.summary, "status": e.status, "done": e.done}],
                    "components": e.components,
                    "near": [],
                    "status": "open",
                    "found_at": today,
                }));
            }
        }

        // checklist gaps: a known category of a checked component, evidence only from its items,
        // and not when a story already says nearly the same
        let category_gaps: Vec<(CategoryGap, String, Vec<&Issue>)> = category_gaps
            .into_iter()
            .filter_map(|mut g| {
                let cat = g.category.trim().to_lowercase();
                let cat = CATEGORIES.iter().find(|c| **c == cat)?.to_string();
                let comp = g.component.trim();
                let comp = if comp == "(whole project)" { "" } else { comp };
                let (c, _) = comps.iter().find(|(c, _)| c.eq_ignore_ascii_case(comp))?;
                if g.title.trim().is_empty() {
                    return None;
                }
                let items = about(c);
                let ev: Vec<&Issue> = items
                    .into_iter()
                    .filter(|i| {
                        g.evidence
                            .iter()
                            .any(|k| jira_key(k).eq_ignore_ascii_case(&i.key))
                    })
                    .collect();
                g.component = c.clone();
                Some((g, cat, ev))
            })
            .collect();
        let mut seen_cat: HashSet<(String, String)> = HashSet::new();
        if !category_gaps.is_empty() {
            let mut t: Vec<String> = category_gaps
                .iter()
                .map(|(g, _, _)| format!("{}\n{}", g.title, g.behaviour))
                .collect();
            t.extend(stories.iter().map(|s| issue_text(s)));
            let v = self.vectors(&t).await;
            let (_, _, dup) = limits(self, v.embedded());
            let k = category_gaps.len();
            for (n, (g, cat, ev)) in category_gaps.iter().enumerate() {
                if !seen_cat.insert((g.component.clone(), cat.clone())) {
                    continue;
                }
                if (0..stories.len()).any(|s| v.sim(n, k + s) >= dup) {
                    covered_by_ai += 1;
                    continue;
                }
                let st = comps
                    .iter()
                    .find(|(c, _)| *c == g.component)
                    .map(|(_, s)| s.clone())
                    .unwrap_or_default();
                gaps.push(json!({
                    "id": gap_id(&[format!("{}|{project}", g.component)], cat),
                    "source": "category",
                    "category": cat,
                    "component": g.component,
                    "title": shorten(&g.title, 100),
                    "behaviour": clip(&g.behaviour, 400),
                    "why": clip(&g.why, 300),
                    "confidence": match ev.len() { 0 => "low", 1 => "medium", _ => "high" },
                    "epic": null,
                    "evidence": ev.iter().map(|i| json!({
                        "key": i.key, "type": i.issue_type, "kind": kind_of(i, &ncr_keys),
                        "summary": i.summary, "status": i.status, "done": i.done,
                    })).collect::<Vec<_>>(),
                    "components": if g.component.is_empty() { json!([]) } else { json!([g.component]) },
                    "near": st.iter().take(8).map(|s| json!({"key": s.key, "summary": s.summary})).collect::<Vec<_>>(),
                    "status": "open",
                    "found_at": today,
                }));
            }
        }

        // keep what the user did with earlier gaps
        let key = setting_key(project);
        let old: Vec<Value> = self
            .store
            .get_setting(&key)?
            .and_then(|v| v["gaps"].as_array().cloned())
            .unwrap_or_default();
        let mut ids: HashSet<String> = HashSet::new();
        let mut out: Vec<Value> = Vec::new();
        for g in gaps {
            let id = g["id"].as_str().unwrap_or_default().to_string();
            match old.iter().find(|o| o["id"] == id.as_str()) {
                Some(o) if o["status"] != "open" => out.push(o.clone()),
                // an open gap keeps the epic it was put under (Epic grouping)
                Some(o)
                    if g["epic"].as_str().unwrap_or("").is_empty()
                        && !o["epic"].as_str().unwrap_or("").is_empty() =>
                {
                    let mut g = g;
                    g["epic"] = o["epic"].clone();
                    out.push(g);
                }
                _ => out.push(g),
            }
            ids.insert(id);
        }
        // gaps from specification documents are not found here: they always stay
        // nor are the stories a gap was split into
        // nor are those of a part the AI did not answer about this time
        out.extend(old.into_iter().filter(|o| {
            (o["status"] != "open"
                || o["source"] == "spec"
                || !o["split_from"].is_null()
                || (failed_kinds.contains(&1) && o["source"] == "epic")
                || (failed_kinds.contains(&2) && o["source"] == "category"))
                && !ids.contains(o["id"].as_str().unwrap_or_default())
        }));
        let rank = |g: &Value| {
            let st = match g["status"].as_str().unwrap_or("") {
                "drafted" => 0,
                "open" => 1,
                "published" => 2,
                _ => 3,
            };
            let conf = match g["confidence"].as_str().unwrap_or("") {
                "high" => 0,
                "medium" => 1,
                _ => 2,
            };
            let n = g["evidence"].as_array().map_or(0, Vec::len);
            (st, conf, std::cmp::Reverse(n))
        };
        out.sort_by_key(rank);
        let result = json!({
            "project": project,
            "found_at": crate::dates::stamp_exact(),
            "with_embeddings": vecs.embedded(),
            "counts": {
                "stories": stories.len(), "tests": tests.len(), "orphan_tests": orphan_tests,
                "reports": reqs.iter().filter(|r| is_bug(r)).count() + ncrs.len(),
                "orphan_reports": orphan_reports, "epics": epics.len(),
                "components": comps.len(),
                "covered": covered + covered_by_ai,
                "open": out.iter().filter(|g| g["status"] == "open").count(),
            },
            "notes": notes,
            "gaps": out,
        });
        self.store.put_setting(&key, &result)?;
        Ok(result)
    }

    /// Change one saved gap (read, change, write without waiting in between).
    fn update_gap(&self, project: &str, id: &str, f: impl FnOnce(&mut Value)) -> Result<Value> {
        let key = setting_key(project);
        let mut v = self
            .store
            .get_setting(&key)?
            .ok_or_else(|| anyhow!("search for missing stories first"))?;
        let g = v["gaps"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|g| g["id"] == id))
            .ok_or_else(|| anyhow!("no gap {id}"))?;
        f(g);
        let out = g.clone();
        let open = v["gaps"]
            .as_array()
            .map_or(0, |a| a.iter().filter(|g| g["status"] == "open").count());
        v["counts"]["open"] = json!(open);
        self.store.put_setting(&key, &v)?;
        Ok(out)
    }

    pub(crate) fn gap(&self, project: &str, id: &str) -> Result<Value> {
        self.missing_stories(project)?
            .and_then(|v| {
                v["gaps"]
                    .as_array()?
                    .iter()
                    .find(|g| g["id"] == id)
                    .cloned()
            })
            .ok_or_else(|| anyhow!("no gap {id}"))
    }

    /// Dismiss a gap, or open it again (drafted again when it has a draft).
    pub fn set_gap_status(&self, project: &str, id: &str, dismiss: bool) -> Result<Value> {
        self.update_gap(project, id, |g| {
            if g["status"] == "published" {
                return;
            }
            g["status"] = json!(if dismiss {
                "dismissed"
            } else if g["draft"].is_object() {
                "drafted"
            } else {
                "open"
            });
        })
    }

    /// Ask the AI how to split a gap that covers several capabilities. Nothing is changed: the
    /// answer is a proposal for [`Self::apply_split`]. Every evidence item is in at least one part.
    pub async fn propose_split(&self, project: &str, id: &str) -> Result<Value> {
        let gap = self.gap(project, id)?;
        if !matches!(gap["status"].as_str(), Some("open" | "drafted")) {
            bail!("only an open or drafted gap can be split");
        }
        let ev: Vec<Value> = gap["evidence"].as_array().cloned().unwrap_or_default();
        if ev.is_empty() {
            bail!("a gap without evidence cannot be split");
        }
        let mut user = format!(
            "Project {project}.\nCANDIDATE STORY: {}\n{}\n",
            gap["title"].as_str().unwrap_or(""),
            gap["behaviour"].as_str().unwrap_or("")
        );
        let hints: Vec<&str> = gap["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(gap["draft"]["split"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .collect();
        if !hints.is_empty() {
            user.push_str(&format!(
                "Suggested before (only a hint, may be too coarse): {}\n",
                hints.join(" · ")
            ));
        }
        user.push_str("ITEMS\n");
        for e in &ev {
            user.push_str(&format!(
                "- {} [{}] {}\n",
                e["key"].as_str().unwrap_or(""),
                e["type"].as_str().unwrap_or(""),
                clip(e["summary"].as_str().unwrap_or(""), 300)
            ));
        }
        let told = self.knowledge(project).text_for(&user);
        let system = format!(
            "{SPLIT_SYSTEM}{told}{}",
            language_rule(&self.s.output_language)
        );
        let s: Split = complete_json_with(self.ai.as_ref(), &system, &user, true).await?;
        // every item in at least one part (it may show several features): unknown keys dropped,
        // items left out go to the part whose text shares the most words with them, and a part
        // without items gets the item closest to it
        let keys: Vec<String> = ev
            .iter()
            .filter_map(|e| e["key"].as_str().map(String::from))
            .collect();
        let mut parts: Vec<SplitPart> = Vec::new();
        let mut used: HashSet<String> = HashSet::new();
        for mut p in s.stories.into_iter().take(MAX_SPLIT) {
            if p.title.trim().is_empty() {
                continue;
            }
            p.title = shorten(&p.title, 100);
            p.behaviour = clip(p.behaviour.trim(), 400);
            p.evidence = p
                .evidence
                .iter()
                .filter_map(|k| {
                    keys.iter()
                        .find(|x| x.eq_ignore_ascii_case(k.trim()))
                        .cloned()
                })
                .collect();
            let mut own: HashSet<String> = HashSet::new();
            p.evidence.retain(|k| own.insert(k.clone()));
            used.extend(p.evidence.iter().cloned());
            parts.push(p);
        }
        if parts.is_empty() {
            bail!("the AI did not propose a split");
        }
        for e in &ev {
            let k = e["key"].as_str().unwrap_or("").to_string();
            if used.contains(&k) {
                continue;
            }
            let w = words(e["summary"].as_str().unwrap_or(""));
            let best = (0..parts.len())
                .max_by_key(|i| {
                    let pw = words(&format!("{} {}", parts[*i].title, parts[*i].behaviour));
                    w.intersection(&pw).count()
                })
                .unwrap_or(0);
            parts[best].evidence.push(k.clone());
            used.insert(k);
        }
        for p in parts.iter_mut().filter(|p| p.evidence.is_empty()) {
            let pw = words(&format!("{} {}", p.title, p.behaviour));
            if let Some(e) = ev.iter().max_by_key(|e| {
                words(e["summary"].as_str().unwrap_or(""))
                    .intersection(&pw)
                    .count()
            }) {
                p.evidence.push(e["key"].as_str().unwrap_or("").to_string());
            }
        }
        parts.retain(|p| !p.evidence.is_empty());
        Ok(
            json!({"gap": id, "group": clip(s.group.trim(), 120), "epic": gap["epic"], "stories": parts}),
        )
    }

    /// Replace a gap by the stories it was split into (as the user confirmed them). The gap stays,
    /// marked split, so it is not found again; [`Self::undo_split`] brings it back.
    pub fn apply_split(&self, project: &str, id: &str, split: &Value) -> Result<Value> {
        let gap = self.gap(project, id)?;
        if !matches!(gap["status"].as_str(), Some("open" | "drafted")) {
            bail!("only an open or drafted gap can be split");
        }
        let parts: Vec<SplitPart> = serde_json::from_value(split["stories"].clone())
            .map_err(|_| anyhow!("give the stories to split into"))?;
        if parts.len() < 2 || parts.len() > MAX_SPLIT {
            bail!("split into 2 to {MAX_SPLIT} stories at a time");
        }
        let ev: Vec<Value> = gap["evidence"].as_array().cloned().unwrap_or_default();
        let mut seen: HashSet<String> = HashSet::new();
        let mut children: Vec<Value> = Vec::new();
        let epic = split["epic"]
            .as_str()
            .map(|e| e.trim().to_uppercase())
            .filter(|e| !e.is_empty())
            .map_or(gap["epic"].clone(), |e| json!(e));
        let group = clip(split["group"].as_str().unwrap_or("").trim(), 120);
        for p in &parts {
            if p.title.trim().is_empty() {
                bail!("every story needs a title");
            }
            let items: Vec<Value> = p
                .evidence
                .iter()
                .filter_map(|k| ev.iter().find(|e| e["key"].as_str() == Some(k.trim())))
                // an item may show several features: it can go to several stories, once each
                .filter(|e| {
                    seen.insert(format!("{}\n{}", p.title, e["key"].as_str().unwrap_or("")))
                })
                .cloned()
                .collect();
            if items.is_empty() {
                bail!("\"{}\" has no evidence", p.title.trim());
            }
            let keys: Vec<String> = items
                .iter()
                .filter_map(|e| e["key"].as_str().map(String::from))
                .collect();
            let mut child = gap.clone();
            for f in ["draft", "parts", "jira_key", "linked", "warnings"] {
                child.as_object_mut().map(|o| o.remove(f));
            }
            child["id"] = json!(gap_id(
                &keys,
                &format!("split:{id}:{}", p.title.trim().to_lowercase())
            ));
            child["title"] = json!(shorten(&p.title, 100));
            child["behaviour"] = json!(clip(p.behaviour.trim(), 400));
            child["evidence"] = json!(items);
            child["status"] = json!("open");
            child["split_from"] = json!(id);
            child["group"] = json!(group);
            child["epic"] = epic.clone();
            child["confidence"] = gap["confidence"].clone();
            // the parent's reason counted all its evidence
            child["why"] = json!("");
            children.push(child);
        }
        let key = setting_key(project);
        let mut v = self
            .store
            .get_setting(&key)?
            .ok_or_else(|| anyhow!("search for missing stories first"))?;
        let gaps = v["gaps"].as_array_mut().expect("gaps is an array");
        let at = gaps
            .iter()
            .position(|g| g["id"] == id)
            .ok_or_else(|| anyhow!("no gap {id}"))?;
        gaps[at]["status"] = json!("split");
        gaps[at]["split_into"] =
            json!(children.iter().map(|c| c["id"].clone()).collect::<Vec<_>>());
        gaps[at]["group"] = json!(group);
        let ids: HashSet<String> = children
            .iter()
            .filter_map(|c| c["id"].as_str().map(String::from))
            .collect();
        gaps.retain(|g| !ids.contains(g["id"].as_str().unwrap_or("")));
        let at = gaps.iter().position(|g| g["id"] == id).unwrap_or(0);
        for (i, c) in children.into_iter().enumerate() {
            gaps.insert(at + 1 + i, c);
        }
        let open = gaps.iter().filter(|g| g["status"] == "open").count();
        v["counts"]["open"] = json!(open);
        self.store.put_setting(&key, &v)?;
        Ok(v)
    }

    /// Set the epic gaps will be created under (from an accepted epic suggestion).
    pub(crate) fn set_gap_epics(&self, project: &str, ids: &[String], epic: &str) -> Result<()> {
        let key = setting_key(project);
        let Some(mut v) = self.store.get_setting(&key)? else {
            return Ok(());
        };
        for g in v["gaps"].as_array_mut().into_iter().flatten() {
            if ids.iter().any(|i| g["id"] == i.as_str()) {
                g["epic"] = json!(epic);
                if g["draft"].is_object() {
                    g["draft"]["epic"] = json!(epic);
                }
            }
        }
        self.store.put_setting(&key, &v)
    }

    /// Put a split gap back together, while none of its stories was drafted or created.
    pub fn undo_split(&self, project: &str, id: &str) -> Result<Value> {
        let key = setting_key(project);
        let mut v = self
            .store
            .get_setting(&key)?
            .ok_or_else(|| anyhow!("search for missing stories first"))?;
        let gaps = v["gaps"].as_array_mut().expect("gaps is an array");
        let parent = gaps
            .iter()
            .find(|g| g["id"] == id)
            .ok_or_else(|| anyhow!("no gap {id}"))?;
        if parent["status"] != "split" {
            bail!("this gap is not split");
        }
        // the stories of this split, and of splits of them
        let mut family: HashSet<String> = HashSet::new();
        let mut todo = vec![id.to_string()];
        while let Some(p) = todo.pop() {
            for g in gaps.iter().filter(|g| g["split_from"] == p.as_str()) {
                let gid = g["id"].as_str().unwrap_or("").to_string();
                if family.insert(gid.clone()) {
                    todo.push(gid);
                }
            }
        }
        let in_family = |g: &Value| family.contains(g["id"].as_str().unwrap_or(""));
        if gaps
            .iter()
            .any(|g| in_family(g) && matches!(g["status"].as_str(), Some("drafted" | "published")))
        {
            bail!("a story of this split is already drafted or created");
        }
        gaps.retain(|g| !in_family(g));
        if let Some(p) = gaps.iter_mut().find(|g| g["id"] == id) {
            p["status"] = json!(if p["draft"].is_object() {
                "drafted"
            } else {
                "open"
            });
            p.as_object_mut().map(|o| o.remove("split_into"));
        }
        let open = gaps.iter().filter(|g| g["status"] == "open").count();
        v["counts"]["open"] = json!(open);
        self.store.put_setting(&key, &v)?;
        Ok(v)
    }

    /// Merge two stories of the same split into one (`id` stays, `other` goes). When only one
    /// story would be left, the split is undone instead.
    pub fn merge_split(&self, project: &str, id: &str, other: &str, title: &str) -> Result<Value> {
        let key = setting_key(project);
        let mut v = self
            .store
            .get_setting(&key)?
            .ok_or_else(|| anyhow!("search for missing stories first"))?;
        let gaps = v["gaps"].as_array_mut().expect("gaps is an array");
        let find = |gid: &str| gaps.iter().find(|g| g["id"] == gid).cloned();
        let a = find(id).ok_or_else(|| anyhow!("no gap {id}"))?;
        let b = find(other).ok_or_else(|| anyhow!("no gap {other}"))?;
        if id == other || a["split_from"].is_null() || a["split_from"] != b["split_from"] {
            bail!("only two stories of the same split can be merged");
        }
        if a["status"] != "open" || b["status"] != "open" {
            bail!("only stories that are not drafted, created or split can be merged");
        }
        let parent = a["split_from"].as_str().unwrap_or("").to_string();
        let siblings = gaps
            .iter()
            .filter(|g| g["split_from"] == parent.as_str())
            .count();
        if siblings <= 2 {
            // one story again: the original, under the name chosen for the merge
            let mut v = self.undo_split(project, &parent)?;
            if !title.trim().is_empty() {
                if let Some(g) = v["gaps"]
                    .as_array_mut()
                    .and_then(|gs| gs.iter_mut().find(|g| g["id"] == parent.as_str()))
                {
                    g["title"] = json!(shorten(title.trim(), 100));
                }
                self.store.put_setting(&key, &v)?;
            }
            return Ok(v);
        }
        let mut evidence = a["evidence"].as_array().cloned().unwrap_or_default();
        for e in b["evidence"].as_array().into_iter().flatten() {
            if !evidence.iter().any(|x| x["key"] == e["key"]) {
                evidence.push(e.clone());
            }
        }
        let title = title.trim();
        let title = if title.is_empty() {
            format!(
                "{} + {}",
                a["title"].as_str().unwrap_or(""),
                b["title"].as_str().unwrap_or("")
            )
        } else {
            title.to_string()
        };
        let behaviour = [&a, &b]
            .iter()
            .filter_map(|g| g["behaviour"].as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        gaps.retain(|g| g["id"] != other);
        if let Some(g) = gaps.iter_mut().find(|g| g["id"] == id) {
            g["title"] = json!(shorten(&title, 100));
            g["behaviour"] = json!(clip(&behaviour, 400));
            g["evidence"] = json!(evidence);
        }
        if let Some(p) = gaps.iter_mut().find(|g| g["id"] == parent.as_str()) {
            if let Some(list) = p["split_into"].as_array_mut() {
                list.retain(|x| x != other);
            }
        }
        let open = gaps.iter().filter(|g| g["status"] == "open").count();
        v["counts"]["open"] = json!(open);
        self.store.put_setting(&key, &v)?;
        Ok(v)
    }

    /// Rule checks of a draft, plus the most similar existing story when it is very close.
    pub(crate) async fn check_draft(
        &self,
        d: &StoryDraft,
        evidence: &[String],
        stories: &[Issue],
    ) -> Vec<String> {
        let mut out = Vec::new();
        if d.summary.trim().is_empty() {
            out.push("The summary is empty.".to_string());
        }
        if d.acceptance_criteria.is_empty() {
            out.push("No acceptance criteria.".to_string());
        }
        if d.acceptance_criteria.len() > 8 {
            out.push(format!(
                "{} acceptance criteria: consider splitting the story.",
                d.acceptance_criteria.len()
            ));
        }
        // a summary that lists features: "lines, curves, rings and measurements"
        let listed = d.summary.matches([',', ';', '/']).count()
            + [" and ", " ve ", " ile ", " & "]
                .iter()
                .map(|w| format!(" {} ", d.summary.to_lowercase()).matches(w).count())
                .sum::<usize>();
        if listed >= 2 {
            out.push(
                "The summary lists several features: consider splitting the story.".to_string(),
            );
        }
        if d.split.len() >= 2 {
            out.push(format!(
                "This covers {} stories: consider splitting it.",
                d.split.len()
            ));
        }
        let english = language_rule(&self.s.output_language).is_empty();
        if !english {
            // English template words left in a draft written in another language
            let text = format!(
                " {} {} ",
                d.user_story,
                d.acceptance_criteria
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            )
            .to_lowercase()
            .replace(|ch: char| !ch.is_alphanumeric(), " ");
            let left: Vec<&str> = [
                "as a", "as an", "i want", "so that", "given", "when", "then",
            ]
            .into_iter()
            .filter(|w| text.contains(&format!(" {w} ")))
            .collect();
            if !left.is_empty() {
                out.push(format!(
                    "English words left in the text: {}.",
                    left.iter()
                        .map(|w| format!("\"{w}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        for (n, c) in d.acceptance_criteria.iter().enumerate() {
            let t = c.text.to_lowercase();
            if english && !t.contains("then") {
                out.push(format!(
                    "Criterion {} has no observable result (Then …).",
                    n + 1
                ));
            }
            let padded = format!(
                " {} ",
                t.replace(
                    |ch: char| !ch.is_alphanumeric() && ch != '-' && ch != '.',
                    " "
                )
            );
            if let Some(w) = VAGUE.iter().find(|w| padded.contains(&format!(" {w} "))) {
                out.push(format!("Criterion {} is vague: \"{w}\".", n + 1));
            }
            if !c
                .evidence
                .iter()
                .any(|k| evidence.iter().any(|e| e.eq_ignore_ascii_case(k.trim())))
            {
                out.push(format!(
                    "Criterion {} is not backed by the evidence.",
                    n + 1
                ));
            }
        }
        if !stories.is_empty() {
            let mut texts = vec![format!(
                "{}\n{}\n{}",
                d.summary,
                d.description,
                d.acceptance_criteria
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            )];
            texts.extend(stories.iter().map(issue_text));
            let v = self.vectors(&texts).await;
            let (_, _, dup) = limits(self, v.embedded());
            if let Some((s, _)) = (0..stories.len())
                .map(|s| (s, v.sim(0, s + 1)))
                .filter(|(_, sim)| *sim >= dup)
                .max_by(|a, b| a.1.total_cmp(&b.1))
            {
                out.push(format!(
                    "Very similar to {} \"{}\": check that it is not already written.",
                    stories[s].key,
                    clip(&stories[s].summary, 80)
                ));
            }
        }
        out
    }

    pub(crate) fn project_stories(reqs: Vec<Issue>) -> Vec<Issue> {
        reqs.into_iter().filter(|r| !is_bug(r)).collect()
    }

    /// Gaps made of requirements name them by their new ids.
    pub(crate) fn gaps_follow(
        &self,
        project: &str,
        doc: &str,
        now: &crate::specdoc::Now,
    ) -> Result<()> {
        if self.missing_stories(project)?.is_none() {
            return Ok(());
        }
        self.store.change_setting(&setting_key(project), |v| {
            let mut v = v.unwrap_or_default();
            let gaps = v["gaps"].as_array_mut().into_iter().flatten();
            for g in gaps.filter(|g| g["spec_doc"] == doc) {
                for e in g["evidence"].as_array_mut().into_iter().flatten() {
                    let new = e["key"].as_str().and_then(|k| now.get(k)?.first());
                    if let Some(id) = new.filter(|_| e["kind"] == "spec") {
                        e["key"] = json!(id);
                    }
                }
            }
            Ok(v)
        })?;
        Ok(())
    }

    /// A gap made of requirements from a specification document (see `specs.rs`). Returns the
    /// existing gap when the same requirements were sent before.
    pub(crate) fn add_spec_gap(
        &self,
        project: &str,
        doc_id: &str,
        doc_name: &str,
        reqs: &[Value],
    ) -> Result<Value> {
        let ids: Vec<String> = reqs
            .iter()
            .map(|r| format!("{doc_id}:{}", r["id"].as_str().unwrap_or("")))
            .collect();
        let id = gap_id(&ids, "spec");
        let key = setting_key(project);
        let mut v = self.store.get_setting(&key)?.unwrap_or_else(
            || json!({"project": project, "found_at": null, "counts": {}, "notes": [], "gaps": []}),
        );
        if !v["gaps"].is_array() {
            v["gaps"] = json!([]);
        }
        if let Some(g) = v["gaps"]
            .as_array()
            .and_then(|a| a.iter().find(|g| g["id"] == id.as_str()))
        {
            return Ok(g.clone());
        }
        let text = |r: &Value| r["text"].as_str().unwrap_or("").to_string();
        let mut partly: Vec<Value> = Vec::new();
        for r in reqs {
            for s in r["stories"].as_array().into_iter().flatten() {
                if !partly.iter().any(|p| p["key"] == s["key"]) {
                    partly.push(json!({"key": s["key"], "summary": s["summary"]}));
                }
            }
        }
        let mut missing: Vec<String> = Vec::new();
        // what the stories leave out of a partly covered requirement (a requirement no story
        // describes is all missing: its text says it)
        for m in reqs
            .iter()
            .filter(|r| r["status"] == "partial")
            .filter_map(|r| r["missing"].as_str())
        {
            let m = m.trim().to_string();
            if !m.is_empty() && !missing.contains(&m) {
                missing.push(m);
            }
        }
        let section = reqs[0]["section"].as_str().unwrap_or("").trim().to_string();
        let section = section
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
            .trim()
            .to_string();
        let title = if reqs.len() > 1 && !section.is_empty() {
            shorten(&section, 100)
        } else {
            shorten(&text(&reqs[0]), 100)
        };
        let kind = match doc_id == PROJECT_NEEDS {
            true => "Need",
            false => "Requirement",
        };
        let gap = json!({
            "id": id,
            "source": "spec",
            "title": title,
            "behaviour": clip(&missing.join(" "), 600),
            "why": "",
            "confidence": "high",
            "epic": null,
            "evidence": reqs.iter().map(|r| json!({
                "key": r["id"], "type": kind, "kind": "spec", "summary": text(r),
                "status": "", "done": false, "doc": doc_name, "section": r["section"],
            })).collect::<Vec<_>>(),
            "components": [],
            "near": partly,
            "status": "open",
            "found_at": crate::dates::today().to_string(),
            "spec_doc": doc_id,
            "spec_name": doc_name,
        });
        let gaps = v["gaps"].as_array_mut().expect("gaps is an array");
        gaps.insert(0, gap.clone());
        let open = gaps.iter().filter(|g| g["status"] == "open").count();
        v["counts"]["open"] = json!(open);
        self.store.put_setting(&key, &v)?;
        Ok(gap)
    }

    /// Draft the story for a gap with the AI, from its evidence. Returns the gap.
    pub async fn draft_missing_story(&self, project: &str, id: &str) -> Result<Value> {
        let gap = self.gap(project, id)?;
        if gap["status"] == "published" {
            bail!("this story is already in Jira");
        }
        let ev: Vec<Value> = gap["evidence"].as_array().cloned().unwrap_or_default();
        let keys: Vec<String> = ev
            .iter()
            .filter_map(|e| e["key"].as_str().map(String::from))
            .collect();
        let jira_keys: Vec<&str> = ev
            .iter()
            .filter(|e| e["kind"] != "spec")
            .filter_map(|e| e["key"].as_str())
            .collect();
        let spec: Vec<&Value> = ev.iter().filter(|e| e["kind"] == "spec").collect();
        let checklist = gap["source"] == "category";
        if keys.is_empty() && !checklist {
            bail!("this gap has no evidence");
        }
        let mut items = if jira_keys.is_empty() {
            vec![]
        } else {
            self.jira
                .search(
                    &format!("key in ({}) ORDER BY key", jira_keys.join(", ")),
                    100,
                )
                .await?
        };
        let tests: Vec<String> = items
            .iter()
            .filter(|i| i.issue_type.eq_ignore_ascii_case(&self.s.test_issue_type))
            .map(|i| i.key.clone())
            .collect();
        if !tests.is_empty() {
            // read when they can be: the descriptions are there anyway
            let mut steps = self.jira.steps_of(&tests).await.unwrap_or_default();
            for i in &mut items {
                i.steps = steps.remove(&i.key).unwrap_or_default();
            }
        }
        let stories = Self::project_stories(self.fetch_all(project).await?.all());
        let epic_key = gap["epic"].as_str().unwrap_or("").to_string();
        let mut user = format!(
            "Project {project}.\nMISSING STORY: {}\n",
            gap["title"].as_str().unwrap_or("")
        );
        let behaviour = gap["behaviour"].as_str().unwrap_or("");
        if !behaviour.is_empty() {
            user.push_str(&format!(
                "{}: {behaviour}\n",
                if spec.is_empty() {
                    "What the evidence shows"
                } else {
                    "Not described by any story yet"
                }
            ));
        }
        if let Some(q) = gap["quote"].as_str().filter(|_| gap["source"] == "epic") {
            user.push_str(&format!("The epic says: \"{q}\"\n"));
        }
        if checklist {
            user.push_str(&format!(
                "CHECKLIST: the stories of component \"{}\" say nothing about {}. Write the story \
                 only from the evidence below; what the evidence does not show goes into open questions.\n",
                gap["component"].as_str().unwrap_or(""),
                gap["category"].as_str().unwrap_or("")
            ));
        }
        let near: Vec<&Value> = gap["near"].as_array().into_iter().flatten().collect();
        if !near.is_empty() && (checklist || !spec.is_empty()) {
            user.push_str(if checklist {
                "\nTHE COMPONENT'S STORIES (do not repeat them)\n"
            } else {
                "\nSTORIES THAT ALREADY DESCRIBE PART OF IT (write only what they leave out)\n"
            });
            for s in &near {
                user.push_str(&format!(
                    "- {} {}\n",
                    s["key"].as_str().unwrap_or(""),
                    s["summary"].as_str().unwrap_or("")
                ));
            }
        }
        user.push_str("\nEVIDENCE\n");
        let asked = gap["spec_doc"] == PROJECT_NEEDS;
        for s in spec.iter().filter(|_| asked) {
            user.push_str(&format!(
                "=== {} [Need of the project \"{}\", which uses this product]\n{}\n",
                s["key"].as_str().unwrap_or(""),
                s["section"].as_str().unwrap_or(""),
                s["summary"].as_str().unwrap_or("")
            ));
        }
        for s in spec.iter().filter(|_| !asked) {
            user.push_str(&format!(
                "=== {} [Requirement in the specification \"{}\"{}]\n{}\n",
                s["key"].as_str().unwrap_or(""),
                s["doc"].as_str().unwrap_or(""),
                match s["section"].as_str() {
                    Some(x) if !x.is_empty() => format!(", section {x}"),
                    _ => String::new(),
                },
                s["summary"].as_str().unwrap_or("")
            ));
        }
        for i in &items {
            user.push_str(&format!(
                "=== {} [{}] {}\n{}\n",
                i.key,
                i.issue_type,
                i.summary,
                fit::text(&i.key, &i.test_text(), fit::ISSUE)
            ));
            if !i.acceptance_criteria.trim().is_empty() {
                user.push_str(&format!(
                    "Acceptance criteria: {}\n",
                    fit::text(&i.key, &i.acceptance_criteria, fit::ISSUE)
                ));
            }
            for (label, text) in &i.details {
                user.push_str(&format!(
                    "{label}: {}\n",
                    fit::text(&i.key, text, fit::FIELD)
                ));
            }
        }
        if !epic_key.is_empty() {
            if let Some(e) = self
                .jira
                .search(&format!("key in ({epic_key})"), 1)
                .await
                .ok()
                .and_then(|v| v.into_iter().next())
            {
                user.push_str(&format!(
                    "\nEPIC {} {}\n{}\nStories already under it:\n",
                    e.key,
                    e.summary,
                    fit::text(&e.key, &e.description, fit::ISSUE)
                ));
                for s in stories.iter().filter(|s| s.parent == e.key).take(30) {
                    user.push_str(&format!("- {} {}\n", s.key, clip(&s.summary, 120)));
                }
            }
        }
        // the project's house style: the stories with the most acceptance criteria
        let mut examples: Vec<&Issue> = stories
            .iter()
            .filter(|s| !s.acceptance_criteria.trim().is_empty())
            .collect();
        examples.sort_by_key(|s| std::cmp::Reverse(s.acceptance_criteria.len().min(1500)));
        if !examples.is_empty() {
            user.push_str("\nHOW STORIES ARE WRITTEN IN THIS PROJECT\n");
            for s in examples.iter().take(2) {
                user.push_str(&format!(
                    "--- {}\n{}\nAcceptance criteria:\n{}\n",
                    s.summary,
                    clip(&s.description, 500),
                    clip(&s.acceptance_criteria, 600)
                ));
            }
        }
        let told = self.knowledge(project).text_for(&user);
        let system = format!(
            "{STORY_SYSTEM}{told}{}",
            language_rule(&self.s.output_language)
        );
        // every field required: a JSON grammar cannot let the model leave the criteria out
        let ask = |user: String| {
            let system = system.clone();
            async move { complete_json_with::<StoryDraft>(self.ai.as_ref(), &system, &user, true).await }
        };
        let mut d = ask(user.clone()).await?;
        d.acceptance_criteria.retain(|c| !c.text.trim().is_empty());
        if d.acceptance_criteria.is_empty() || d.user_story.trim().is_empty() {
            // an answer without criteria (or with the rest of it in one field): asked once more
            tracing::warn!("story draft for {id} came back incomplete; asking again");
            let again = format!(
                "{user}\n\nYour previous answer was incomplete: every field must be filled, with \
                 2-8 acceptance criteria as objects {{\"text\": …, \"evidence\": […]}}. Use double \
                 quotes for every JSON string."
            );
            if let Ok(mut e) = ask(again).await {
                e.acceptance_criteria.retain(|c| !c.text.trim().is_empty());
                if !e.acceptance_criteria.is_empty() {
                    d = e;
                }
            }
        }
        d.summary = clip(d.summary.trim(), 255);
        let checks = self.check_draft(&d, &keys, &stories).await;
        // what was said about an earlier draft is not about this one
        self.store
            .delete_feedback(project, &format!("story:{id}"))?;
        self.update_gap(project, id, |g| {
            g["draft"] = json!({
                "summary": d.summary, "user_story": d.user_story, "description": d.description,
                "criteria": d.acceptance_criteria, "questions": d.open_questions, "split": d.split,
                "checks": checks, "drafted_at": crate::dates::stamp_exact(),
            });
            g["status"] = json!("drafted");
        })
    }

    /// Save the user's edits to a draft and check it again.
    pub async fn edit_missing_story(
        &self,
        project: &str,
        id: &str,
        d: StoryDraft,
    ) -> Result<Value> {
        let gap = self.gap(project, id)?;
        if gap["status"] == "published" {
            bail!("this story is already in Jira");
        }
        if d.summary.trim().is_empty() || d.summary.chars().count() > 255 {
            bail!("the summary must have 1-255 characters");
        }
        if d.acceptance_criteria.len() > 30
            || d.acceptance_criteria
                .iter()
                .any(|c| c.text.chars().count() > 2000)
            || d.description.chars().count() > 10000
            || d.user_story.chars().count() > 2000
            || d.open_questions.len() > 30
        {
            bail!("the draft is too long");
        }
        let keys: Vec<String> = gap["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["key"].as_str().map(String::from))
            .collect();
        let stories = match self.fetch_all(project).await {
            Ok(f) => Self::project_stories(f.all()),
            Err(_) => vec![],
        };
        let mut d = d;
        d.acceptance_criteria.retain(|c| !c.text.trim().is_empty());
        d.open_questions.retain(|q| !q.trim().is_empty());
        let checks = self.check_draft(&d, &keys, &stories).await;
        self.update_gap(project, id, |g| {
            let at = g["draft"]["drafted_at"].clone();
            g["draft"] = json!({
                "summary": d.summary.trim(), "user_story": d.user_story, "description": d.description,
                "criteria": d.acceptance_criteria, "questions": d.open_questions, "split": d.split,
                "checks": checks, "drafted_at": at, "edited_at": crate::dates::stamp_exact(),
            });
            g["status"] = json!("drafted");
        })
    }

    /// The issue type new stories get: the first requirement type that is not a bug.
    pub(crate) async fn story_type(&self, project: &str) -> String {
        let known = self.jira.issue_types(project).await.unwrap_or_default();
        let wanted: Vec<String> = self
            .s
            .requirement_types
            .iter()
            .filter(|t| !matches!(t.to_lowercase().as_str(), "bug" | "defect"))
            .cloned()
            .collect();
        match_types(&wanted, &known)
            .into_iter()
            .next()
            .or_else(|| wanted.first().cloned())
            .unwrap_or_else(|| "Story".into())
    }

    /// Create a story from its draft: the acceptance criteria in their field when there is one,
    /// under its epic (empty: none). `foot`: where the story comes from. Returns its key and
    /// what did not work after it was created. The caller holds the project's write guard.
    pub(crate) async fn create_story(
        &self,
        project: &str,
        ty: &str,
        d: &StoryDraft,
        foot: &str,
        label: &str,
        epic: &str,
    ) -> Result<(String, Vec<String>)> {
        let ac_field = self.s.acceptance_criteria_field.trim().to_string();
        let ac_text = d
            .acceptance_criteria
            .iter()
            .map(|c| format!("# {}", c.text.trim()))
            .collect::<Vec<_>>()
            .join("\n");
        let desc: Vec<String> = [&d.user_story, &d.description]
            .into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let mut tail: Vec<String> = Vec::new();
        if !d.open_questions.is_empty() {
            let q = d.open_questions.iter().map(|q| format!("* {}", q.trim()));
            tail.push(format!(
                "h3. Open questions\n{}",
                q.collect::<Vec<_>>().join("\n")
            ));
        }
        tail.push(foot.to_string());
        let ac = vec![format!("h3. Acceptance criteria\n{ac_text}")];
        let full = [desc.clone(), ac, tail.clone()].concat().join("\n\n");
        let without_ac = [desc, tail].concat().join("\n\n");
        let text = if ac_field.is_empty() {
            &full
        } else {
            &without_ac
        };
        let mut new = NewIssue {
            project: project.into(),
            issue_type: ty.into(),
            summary: d.summary.clone(),
            description: text.clone(),
            labels: vec![label.to_string()],
            ..Default::default()
        };
        if !ac_field.is_empty() {
            new.texts.push((ac_field.clone(), ac_text));
        }
        let made = self.jira.create(&new).await?;
        let key = made.key;
        let mut warnings: Vec<String> = Vec::new();
        for n in made.not_set {
            if n.name != ac_field {
                warnings.push(n.to_string());
                continue;
            }
            warnings.push(format!(
                "Acceptance criteria field not written ({}); they are in the description.",
                n.why
            ));
            if let Err(e) = self.jira.set_description(&key, &full).await {
                warnings.push(format!("Description not updated: {e:#}"));
            }
        }
        if !epic.is_empty() {
            if let Err(e) = self.jira.set_epic(&key, epic).await {
                warnings.push(format!("Not put under epic {epic}: {e:#}"));
            }
        }
        Ok((key, warnings))
    }

    /// Create the reviewed story in Jira, under its epic, linked to its evidence.
    pub async fn publish_missing_story(&self, project: &str, id: &str) -> Result<Value> {
        let _writing = self.store.begin_write(project, "creating a story")?;
        let gap = self.gap(project, id)?;
        if gap["status"] == "published" {
            bail!(
                "this story is already in Jira ({})",
                gap["jira_key"].as_str().unwrap_or("")
            );
        }
        let d: StoryDraft = {
            let x = &gap["draft"];
            if !x.is_object() {
                bail!("create a draft of the story first");
            }
            StoryDraft {
                summary: x["summary"].as_str().unwrap_or("").to_string(),
                user_story: x["user_story"].as_str().unwrap_or("").to_string(),
                description: x["description"].as_str().unwrap_or("").to_string(),
                acceptance_criteria: serde_json::from_value(x["criteria"].clone())
                    .unwrap_or_default(),
                open_questions: serde_json::from_value(x["questions"].clone()).unwrap_or_default(),
                split: vec![],
            }
        };
        if d.summary.trim().is_empty() {
            bail!("the story needs a summary");
        }
        let all_ev: Vec<Value> = gap["evidence"].as_array().cloned().unwrap_or_default();
        let evidence: Vec<(String, String)> = all_ev
            .iter()
            .filter(|e| e["kind"] != "spec")
            .filter_map(|e| {
                Some((
                    e["key"].as_str()?.to_string(),
                    e["kind"].as_str().unwrap_or("test").to_string(),
                ))
            })
            .collect();
        let spec_lines: Vec<String> = all_ev
            .iter()
            .filter(|e| e["kind"] == "spec")
            .map(|e| {
                format!(
                    "* {}{}: {}",
                    e["key"].as_str().unwrap_or(""),
                    match e["section"].as_str() {
                        Some(s) if !s.is_empty() => format!(" ({s})"),
                        _ => String::new(),
                    },
                    clip(e["summary"].as_str().unwrap_or(""), 400)
                )
            })
            .collect();
        let epic = gap["epic"].as_str().unwrap_or("").to_string();
        let mut ev_text: Vec<String> = Vec::new();
        if !spec_lines.is_empty() {
            let lines = spec_lines.join("\n");
            ev_text.push(match gap["spec_doc"] == PROJECT_NEEDS {
                true => format!("Projects that use this product need this:\n{lines}"),
                false => format!(
                    "This story comes from the specification \"{}\":\n{lines}",
                    gap["spec_name"].as_str().unwrap_or(""),
                ),
            });
        }
        if !evidence.is_empty() {
            ev_text.push(format!(
                "This story documents behaviour shown by: {}.",
                evidence
                    .iter()
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if gap["source"] == "category" {
            ev_text.push(format!(
                "Found by the checklist: no story of component {} covered {}.",
                gap["component"].as_str().unwrap_or(""),
                gap["category"].as_str().unwrap_or("")
            ));
        }
        let foot = format!(
            "h3. Evidence\n{}\n_Drafted with Jira Test Assistant from this evidence and reviewed before it was created._",
            ev_text.join("\n")
        );
        let ty = self.story_type(project).await;
        if self.s.dry_run {
            tracing::info!("[dry-run] would create {ty} \"{}\" in {project}", d.summary);
            return Ok(
                json!({"dry_run": true, "type": ty, "summary": d.summary, "epic": epic,
                             "links": evidence.iter().filter(|(_, k)| k != "epic").map(|(k, _)| k).collect::<Vec<_>>()}),
            );
        }
        let (key, mut warnings) = self
            .create_story(project, &ty, &d, &foot, "documented-behaviour", &epic)
            .await?;
        let mut linked: Vec<String> = Vec::new();
        let rules = &self.s.link_rules;
        let keys = evidence.iter().map(|(k, _)| k.clone()).collect();
        let kinds = crate::linkrules::types_of(self.jira.as_ref(), rules, &keys).await;
        for (k, kind) in &evidence {
            if kind == "epic" {
                continue;
            }
            let (cases, otherwise) = if kind == "test" {
                (&["covers", "other"][..], self.s.test_link_type.as_str())
            } else {
                (&["other"][..], "Relates")
            };
            let of = kinds.get(k).map(String::as_str).unwrap_or_default();
            let (jira, new) = (self.jira.as_ref(), (key.as_str(), ty.as_str()));
            match crate::linkrules::connect(jira, rules, cases, (k, of), new, otherwise).await {
                Ok(()) => linked.push(k.clone()),
                Err(e) => warnings.push(format!("{k} not linked: {e:#}")),
            }
        }
        self.spec_story_created(project, &gap, &key, &d.summary);
        self.update_gap(project, id, |g| {
            g["status"] = json!("published");
            g["jira_key"] = json!(key);
            g["published_at"] = json!(crate::dates::stamp_exact());
            g["warnings"] = json!(warnings);
            g["linked"] = json!(linked);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn story_draft_schema_needs_every_field_and_a_criterion() {
        let mut s = crate::ai::json_schema_for::<StoryDraft>();
        crate::ai::require_all(&mut s);
        assert_eq!(s["properties"]["acceptance_criteria"]["minItems"], 1);
        let req: Vec<&str> = s["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x.as_str())
            .collect();
        for k in [
            "summary",
            "user_story",
            "description",
            "acceptance_criteria",
            "open_questions",
            "split",
        ] {
            assert!(req.contains(&k), "{k} required");
        }
        assert_eq!(
            s["properties"]["acceptance_criteria"]["items"]["required"],
            json!(["evidence", "text"])
        );
    }

    #[test]
    fn saved_draft_with_mixed_quotes_is_repaired() {
        let mut d = json!({
            "summary": "RYB hattını kaldırma",
            "user_story": "Harita kullanıcısı olarak, RYB hattını kaldırabilmek istiyorum.','description':'Kullanıcı hattı kaldırabiliyor.','acceptance_criteria':[{ 'text': 'Diyelim ki bir hat var, o zaman hat kaldırılır.', 'evidence': ['CXX-488']}],'open_questions':['Geri alınabilir mi?'],'split':[]}",
            "description": "", "criteria": [], "questions": [], "split": [],
            "checks": ["No acceptance criteria.", "Something else."],
        });
        repair_draft(&mut d);
        assert_eq!(
            d["user_story"],
            "Harita kullanıcısı olarak, RYB hattını kaldırabilmek istiyorum."
        );
        assert_eq!(d["description"], "Kullanıcı hattı kaldırabiliyor.");
        assert_eq!(d["criteria"][0]["evidence"], json!(["CXX-488"]));
        assert_eq!(d["questions"], json!(["Geri alınabilir mi?"]));
        assert_eq!(d["checks"], json!(["Something else."]));
        // a good draft is left as it is
        let good = json!({"summary": "S", "user_story": "As a user, I can't, can I?", "description": "", "criteria": [{"text": "x"}]});
        let mut g = good.clone();
        repair_draft(&mut g);
        assert_eq!(g, good);
    }

    #[test]
    fn words_and_ids() {
        let w = words("The wishlist keeps saved products after logout!");
        assert!(w.contains("wishlist") && w.contains("logout") && !w.contains("the"));
        let a = gap_id(&["B-2".into(), "A-1".into()], "");
        assert_eq!(a, gap_id(&["A-1".into(), "B-2".into()], ""));
        assert_ne!(a, gap_id(&["A-1".into()], ""));
        assert!(a.starts_with('g') && a.len() == 13);
    }
}
