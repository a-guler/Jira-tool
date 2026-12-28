//! Pipeline: fetch -> project brief -> coverage map -> gap analysis -> report + drafts.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use anyhow::Result;
use serde_json::{json, Value};

use crate::ai::{complete_json, Ai, BadAnswer, Declined, Entries, Learned, Light, Tier, TooBig};
use crate::ai_work::Work;
use crate::config::Settings;
use crate::diagnostics::{READ, RESULT};
use crate::embed::{cosine, embed_cached, issue_text, Embedder};
use crate::fit;
use crate::jira::JiraApi;
use crate::limits::estimate_tokens;
use crate::models::{Category, CriterionCheck, GapAnalysis, Issue, ProjectBrief, StoryGap};
use crate::progress::{count, Stage, Tracker};
use crate::repository::obsolete;
use crate::store::Store;

pub const BRIEF_SYSTEM: &str = "You are a senior QA architect. You read a Jira project's backlog and write a \
concise brief that another QA engineer can use to understand the product: what it does, its main modules, \
the user roles involved, and the riskiest areas that deserve the most testing.
When non-conformance reports (NCRs) are given, they show how the product is really used and where it \
failed: use them to sharpen key_risks, and list in known_problems the recurring problem themes they show \
(at most 8, each as \"Area: problem\", most frequent or severe first). Without NCRs leave known_problems empty.";

pub const GAP_SYSTEM: &str = "You are a senior QA engineer reviewing test coverage for Jira requirements.
For each requirement you get its description, acceptance criteria and the existing linked test cases.
1. `criteria`: one entry for each acceptance criterion (C1, C2 …), in their order, with an empty `text`.
   `verdict` is \"covered\" when the steps and expected results of the existing tests check all of it, \"partial\"
   when they check only a part or only a title points to it, otherwise \"missing\". `tests`: the keys of those tests.
   A requirement without numbered criteria: the behaviours it states (at most 10), each in one sentence in `text`.
2. Judge how well the existing tests cover the requirement as a whole (coverage_score 0-100; 0 if no tests).
3. List the missing scenarios concretely: unverified acceptance criteria, negative paths, boundary values,
   permissions/roles, error handling, data validation, integration points, regressions for bugs.
4. Write suggested_tests ONLY for missing scenarios; never duplicate an existing test.
   Each test: clear title (<= 120 chars), preconditions, 3-10 concrete steps each with an expected result
   and in `data` the exact values to use in that step (empty when it needs none),
   type (functional|negative|edge|security|performance|regression), priority (Highest|High|Medium|Low).
   Set `covers` to the requirement key and `criteria` to the numbers of the criteria it checks. At most 5 suggested tests per requirement, most valuable first.
Return one entry in `stories` for every requirement you were given.
Do not invent behaviour that contradicts the requirement; when something is ambiguous, test the stated
requirement and mention the ambiguity in `scenario`.";

/// Whether the output language setting asks for Turkish.
pub fn is_turkish(lang: &str) -> bool {
    ["turkish", "türkçe", "turkce", "tr", "tr-tr"].contains(&lang.trim().to_lowercase().as_str())
}

/// The instruction that makes the AI write in `lang` (empty or English: none, so English results
/// stay cached). Fixed values (type, priority, keys) stay as specified so Jira accepts them.
pub fn language_rule(lang: &str) -> String {
    let l = lang.trim();
    if l.is_empty() || ["english", "en", "en-us", "en-gb"].contains(&l.to_lowercase().as_str()) {
        return String::new();
    }
    let turkish = is_turkish(l);
    format!(
        "\n\nLANGUAGE: write every human-readable text (titles, scenarios, preconditions, steps, \
         expected results, missing scenarios, summaries, reasons) in {l}. Keep JSON keys, Jira issue \
         keys, names of Jira components/priorities/labels, and the fixed values given for fields \
         such as `type`, `priority`, `field` and `category` exactly as specified. The sentence \
         patterns shown in English above (such as \"As a …, I want …, so that …\" and \
         Given / When / Then) are only the shape: write them in {l} too, with no English words left.{}",
        if turkish {
            " In Turkish: a user story is \"<rol> olarak, <amaç> istiyorum; böylece <fayda>.\" and \
             a criterion is \"Diyelim ki <durum>, <eylem> olduğunda, o zaman <sonuç>.\""
        } else {
            ""
        }
    )
}

#[cfg(test)]
mod language_tests {
    use super::language_rule;

    #[test]
    fn templates_are_written_in_the_language() {
        assert!(language_rule("English").is_empty());
        let tr = language_rule("Türkçe");
        assert!(tr.contains("olarak") && tr.contains("böylece") && tr.contains("o zaman"));
        assert!(!language_rule("German").contains("olarak"));
        assert!(language_rule("German").contains("no English words"));
    }
}

/// Raise when prompts or the result format change, so earlier cached results are not re-used.
const CACHE_VERSION: &str = "2";

pub use crate::progress::Cancelled;

/// A story the AI still has to analyse.
#[derive(Clone)]
struct Todo {
    key: String,
    prompt: String,
    /// Fingerprint of the input, for the result cache.
    fp: String,
    tier: Tier,
    /// The prompt does not hold all of the story or its tests.
    cut: bool,
}

/// The AI answered for none of the stories: there is nothing new to report.
#[derive(Debug)]
pub struct NothingAnalysed {
    pub stories: usize,
    pub why: String,
}
impl std::fmt::Display for NothingAnalysed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the AI could not analyse any of the {} stories, so the last report is kept. {}",
            self.stories, self.why
        )
    }
}
impl std::error::Error for NothingAnalysed {}

/// The run stopped at its token budget.
#[derive(Debug)]
pub struct BudgetReached(pub u64);
impl std::fmt::Display for BudgetReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "token budget of {} reached. Finished stories are saved: run the analysis again to continue, \
             or raise the budget in Settings",
            self.0
        )
    }
}
impl std::error::Error for BudgetReached {}

/// Tokens kept free for each story's answer when sizing batches, if no answer limit is set.
const ANSWER_TOKENS_PER_STORY: u64 = 1000;
/// Typical answer size per story, for the up-front estimate.
const TYPICAL_ANSWER_TOKENS: u64 = 600;

/// Cut `text` to about `tokens` tokens.
fn clip_tokens(text: &str, tokens: u64) -> String {
    if estimate_tokens(text) <= tokens {
        return text.to_string();
    }
    format!(
        "{} …[cut to fit the model's context window]",
        crate::limits::start_of(text, tokens)
    )
}

pub(crate) async fn wait_cancelled(t: &Tracker) {
    while !t.cancelled() {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// Stable 128-bit hash (two FNV-1a 64 passes), hex. Stable across Rust versions, unlike
/// `DefaultHasher`, so cached results survive app updates.
pub fn fingerprint(parts: &[&str]) -> String {
    let mut a: u64 = 0xcbf29ce484222325;
    let mut b: u64 = 0x84222325cbf29ce4;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0xff)) {
            a = (a ^ byte as u64).wrapping_mul(0x100000001b3);
            b = (b ^ byte as u64).wrapping_mul(0x0100_0193_0000_01b3);
        }
    }
    format!("{a:016x}{b:016x}")
}

/// At most `max` characters, cut at a word and ended with "…": for titles people read.
pub(crate) fn shorten(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > max / 2 => &cut[..i],
        _ => cut.as_str(),
    };
    format!("{}…", cut.trim_end_matches([',', ';', ':', ' ']))
}

pub(crate) fn clip(text: &str, n: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= n {
        t.to_string()
    } else {
        format!("{} …[truncated]", t.chars().take(n).collect::<String>())
    }
}

#[derive(Clone)]
pub struct Analyzer {
    pub s: Settings,
    pub jira: Arc<dyn JiraApi>,
    pub ai: Arc<dyn Ai>,
    pub store: Arc<Store>,
    /// Optional embedding model: unlinked-test matching, duplicate detection, better context.
    pub embedder: Option<Arc<dyn Embedder>>,
}

/// Unlinked tests that look like they cover a story: story key -> (test, similarity).
pub type PossibleTests = BTreeMap<String, Vec<(Issue, f32)>>;

/// What the AI is shown with each story besides the story itself (all keyed by story key).
#[derive(Default)]
pub struct StoryContext<'a> {
    /// Linked tests.
    pub cov: BTreeMap<String, Vec<Issue>>,
    /// Unlinked tests found by similarity.
    pub possible: PossibleTests,
    /// Related non-conformance reports.
    pub related: BTreeMap<String, Vec<&'a Issue>>,
    /// The story's text changed since it was first analysed.
    pub changes: BTreeMap<String, crate::store::StoryChange>,
    /// What was written about the story in its comments.
    pub comments: BTreeMap<String, Vec<String>>,
    /// What the team told about the project (glossary, rules, answers).
    pub knowledge: crate::knowledge::Knowledge,
}

impl StoryContext<'_> {
    /// The keys of the tests the AI sees with a story: linked, and possibly about it.
    pub(crate) fn shown_tests(&self, key: &str) -> Vec<&str> {
        let linked = self.cov.get(key).into_iter().flatten().map(|t| &t.key);
        let maybe = self.possible.get(key).into_iter().flatten();
        linked
            .chain(maybe.map(|(t, _)| &t.key))
            .map(String::as_str)
            .collect()
    }
}

/// Requirement key -> tests linked to it (links may be stored on either side). Tests labelled as
/// no longer used cover nothing.
pub fn coverage_map(reqs: &[Issue], tests: &[Issue]) -> BTreeMap<String, Vec<Issue>> {
    let mut cov: BTreeMap<String, Vec<Issue>> =
        reqs.iter().map(|r| (r.key.clone(), vec![])).collect();
    let mut add = |req: &str, t: &Issue| {
        if let Some(v) = cov.get_mut(req) {
            if !v.iter().any(|x| x.key == t.key) {
                v.push(t.clone());
            }
        }
    };
    let in_use = || tests.iter().filter(|t| !obsolete(&t.labels));
    for r in reqs {
        for l in &r.links {
            if let Some(t) = in_use().find(|t| t.key == l.key) {
                add(&r.key, t);
            }
        }
    }
    for t in in_use() {
        for l in &t.links {
            add(&l.key, t);
        }
    }
    cov
}

/// At most this many stories (and bugs) and test cases are read from a project.
pub const MAX_REQUIREMENTS: usize = 2000;
pub const MAX_TESTS: usize = 5000;
/// At most this many stories are read to compare with (see [`Analyzer::fetch_all`]).
pub const MAX_OTHERS: usize = 5000;

/// The stories and tests of a project.
pub struct Fetched {
    /// The stories to work on.
    pub reqs: Vec<Issue>,
    /// Those the extra JQL filter leaves out: finished stories, unless it was changed.
    pub others: Vec<Issue>,
    pub tests: Vec<Issue>,
    /// What was not read, for the reader.
    pub notes: Vec<String>,
}

impl Fetched {
    /// Every story, those to work on first.
    pub fn all(&self) -> Vec<Issue> {
        self.reqs.iter().chain(&self.others).cloned().collect()
    }
}

/// Warnings when a project has more stories or tests than are read.
pub fn limit_warnings(reqs: usize, tests: usize) -> Vec<String> {
    let mut w = Vec::new();
    if reqs >= MAX_REQUIREMENTS {
        w.push(format!(
            "Only the first {MAX_REQUIREMENTS} stories were read: add an Extra JQL filter in Settings → Stories and coverage (e.g. a component or fix version) to analyse part of the project."
        ));
    }
    if tests >= MAX_TESTS {
        w.push(format!(
            "Only the first {MAX_TESTS} test cases were read: stories whose tests were not read can look untested, and suggested tests may already exist."
        ));
    }
    w
}

impl Analyzer {
    /// The stories to work on (those the extra JQL filter leaves) and the tests.
    pub async fn fetch(&self, project: &str) -> Result<(Vec<Issue>, Vec<Issue>)> {
        let (reqs_jql, _, tests_jql) = self.fetch_jql(project).await;
        // stories and tests at the same time
        let (reqs, tests) = tokio::join!(
            self.jira.search(&reqs_jql, MAX_REQUIREMENTS),
            self.jira.search(&tests_jql, MAX_TESTS),
        );
        let (reqs, mut tests) = (reqs?, tests?);
        self.add_linked_tests(&reqs, &mut tests).await;
        tracing::info!(
            "{project}: {} requirements, {} tests",
            reqs.len(),
            tests.len()
        );
        Ok((reqs, tests))
    }

    /// Add the tests linked with these stories that are not among those of the project: tests of
    /// other Jira projects, and those beyond the limit. Their stories would look untested. Tests
    /// that are no longer used are left out.
    pub async fn add_linked_tests(&self, stories: &[Issue], tests: &mut Vec<Issue>) {
        use futures::stream::{self, StreamExt};
        let is_test = |t: &str| t.eq_ignore_ascii_case(self.s.test_issue_type.trim());
        let have: HashSet<&str> = tests.iter().map(|t| t.key.as_str()).collect();
        let links = stories.iter().flat_map(|s| &s.links);
        let more: std::collections::BTreeSet<&str> = links
            .filter(|l| is_test(&l.issue_type) && !have.contains(l.key.as_str()))
            .map(|l| l.key.as_str())
            .collect();
        let more: Vec<&str> = more.into_iter().take(MAX_TESTS).collect();
        let read = more.chunks(100).map(|some| async move {
            let jql = format!("key in ({})", some.join(", "));
            self.jira.search(&jql, some.len()).await
        });
        // a few at a time, in their order
        let read: Vec<_> = read.collect();
        let mut found = stream::iter(read).buffered(3);
        let mut new = Vec::new();
        while let Some(r) = found.next().await {
            match r {
                Ok(l) => new.extend(l.into_iter().filter(|t| is_test(&t.issue_type))),
                Err(e) => tracing::warn!("linked tests of other projects not read: {e:#}"),
            }
        }
        drop(found);
        new.retain(|t| !tests.iter().any(|x| x.key == t.key));
        tests.extend(new);
        tests.retain(|t| !obsolete(&t.labels));
    }

    /// [`Analyzer::fetch`], and the stories the filter leaves out. Finished stories are not
    /// analysed, but their tests have a story and their behaviour is described: whatever looks
    /// for what is missing has to know them.
    pub async fn fetch_all(&self, project: &str) -> Result<Fetched> {
        let (reqs_jql, all_jql, _) = self.fetch_jql(project).await;
        let others = async {
            match all_jql == reqs_jql {
                true => Ok(vec![]),
                false => self.all_stories(project).await,
            }
        };
        let (fetched, others) = tokio::join!(self.fetch(project), others);
        let ((reqs, mut tests), mut others) = (fetched?, others?);
        self.add_linked_tests(&others, &mut tests).await;
        let mut notes = limit_warnings(reqs.len(), tests.len());
        if others.len() >= MAX_OTHERS {
            notes.push(format!(
                "Only the newest {MAX_OTHERS} stories were compared: a test of an older story can look as if it had none."
            ));
        }
        let have: HashSet<&str> = reqs.iter().map(|r| r.key.as_str()).collect();
        others.retain(|o| !have.contains(o.key.as_str()));
        Ok(Fetched {
            reqs,
            others,
            tests,
            notes,
        })
    }

    /// Every story of a project; the newest ones when there are too many.
    pub async fn all_stories(&self, project: &str) -> Result<Vec<Issue>> {
        let (_, all, _) = self.fetch_jql(project).await;
        self.jira.search(&format!("{all} DESC"), MAX_OTHERS).await
    }

    /// The searches for the stories to work on, for every story, and for the tests.
    async fn fetch_jql(&self, project: &str) -> (String, String, String) {
        let types = crate::types::jql_list(&self.requirement_types_for(project).await);
        let of = format!("project = \"{project}\" AND issuetype");
        let stories = format!("{of} in ({types})");
        let all = format!("{stories} ORDER BY key");
        let extra = self.s.extra_jql.trim();
        let reqs = if extra.is_empty() {
            all.clone()
        } else {
            // in brackets: a filter with OR stays in the project
            format!("{stories} AND ({extra}) ORDER BY key")
        };
        let tests = format!("{of} = \"{}\" ORDER BY key", self.s.test_issue_type);
        (reqs, all, tests)
    }

    pub async fn project_brief(
        &self,
        project: &str,
        reqs: &[Issue],
        ncrs: &[Issue],
    ) -> Result<ProjectBrief> {
        let lines: Vec<String> = reqs
            .iter()
            .take(300)
            .map(|i| {
                let comps = if i.components.is_empty() {
                    String::new()
                } else {
                    format!(" {{{}}}", i.components.join(", "))
                };
                format!("- {} [{}] {}{}", i.key, i.issue_type, i.summary, comps)
            })
            .collect();
        let mut user = format!("Project {project}. Backlog items:\n{}", lines.join("\n"));
        if !ncrs.is_empty() {
            user.push_str(&format!(
                "\n\nNon-conformance reports, newest first ({} in total):\n{}",
                ncrs.len(),
                crate::ncr::brief_lines(ncrs).join("\n")
            ));
        }
        let system = format!("{BRIEF_SYSTEM}{}", language_rule(&self.s.output_language));
        let fp = self.fingerprint_of(self.model(Tier::Light), &system, &user);
        if let Some(b) = self
            .store
            .cached_result(project, "__brief__", &fp)?
            .and_then(|v| serde_json::from_value::<ProjectBrief>(v).ok())
        {
            return Ok(b);
        }
        let b: ProjectBrief = complete_json(&Light(self.ai.as_ref()), &system, &user).await?;
        self.store
            .put_cached_result(project, "__brief__", &fp, &serde_json::to_value(&b)?)?;
        Ok(b)
    }

    /// The house-style part of the gap instructions: the team's rules and up to 3 example tests.
    /// Empty when neither is set, so earlier cached results stay valid.
    pub async fn house_style(&self) -> String {
        let guide = self.s.style_guide.trim();
        let keys: Vec<&str> = self
            .s
            .style_example_tests
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .take(3)
            .collect();
        let mut examples = Vec::new();
        if !keys.is_empty() {
            match self
                .jira
                .search(&format!("key in ({})", keys.join(", ")), keys.len())
                .await
            {
                Ok(found) => {
                    for k in &keys {
                        if let Some(t) = found.iter().find(|t| t.key.eq_ignore_ascii_case(k)) {
                            examples.push(format!(
                                "--- {}: {}\n{}",
                                t.key,
                                t.summary,
                                clip(&t.description, 1500)
                            ));
                        }
                    }
                }
                Err(e) => tracing::warn!("style example tests not read: {e:#}"),
            }
        }
        if guide.is_empty() && examples.is_empty() {
            return String::new();
        }
        let mut out =
            "\n\nHOUSE STYLE: write suggested tests the way this team writes them.".to_string();
        if !guide.is_empty() {
            out.push_str(&format!("\nTeam rules:\n{guide}"));
        }
        if !examples.is_empty() {
            out.push_str(&format!(
                "\nExamples of good tests from this team. Copy their wording, level of detail, \
                 title pattern and step format, never their content:\n{}",
                examples.join("\n")
            ));
        }
        out
    }

    /// The steps of the tests, put into them: Xray keeps them outside the description. `first`:
    /// the tests that matter most, when not all can be read. Says what was not read.
    pub async fn read_steps(&self, tests: &mut [Issue], first: &HashSet<String>) -> Option<String> {
        let mut keys: Vec<String> = tests.iter().map(|t| t.key.clone()).collect();
        keys.sort_by_key(|k| !first.contains(k));
        if keys.is_empty() {
            return None;
        }
        let mut found = match self.jira.steps_of(&keys).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("steps of the tests not read: {e:#}");
                return Some(format!(
                    "The steps of the tests were not read, so the AI sees only their titles and descriptions: {}",
                    crate::trouble::text(&e)
                ));
            }
        };
        if found.is_empty() {
            return None;
        }
        let mut missing = 0;
        for t in tests {
            match found.remove(&t.key) {
                Some(s) => t.steps = s,
                None => missing += 1,
            }
        }
        (missing > 0).then(|| {
            format!("The steps of {missing} tests were not read; the AI sees only their titles and descriptions.")
        })
    }

    /// The text the AI gets for one story: the story, its tests and possibly related tests.
    /// Also whether something of them was left out.
    pub(crate) fn story_prompt(&self, r: &Issue, ctx: &StoryContext) -> (String, bool) {
        let mut cut = false;
        let mut clip = |t: &str, most: usize| {
            cut |= t.trim().chars().count() > most;
            clip(&crate::addressed::plain(t), most)
        };
        let (cov, possible) = (&ctx.cov, &ctx.possible);
        let criteria = crate::criteria::of(r);
        let ncrs = ctx
            .related
            .get(&r.key)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut p = vec![format!(
            "\n=== {} [{}] {}\nPriority: {} | Components: {}\nDescription:\n{}",
            r.key,
            r.issue_type,
            r.summary,
            r.priority,
            r.components.join(", "),
            clip(&criteria.rest, fit::STORY)
        )];
        if !criteria.list.is_empty() {
            p.push(format!(
                "Acceptance criteria:\n{}",
                clip(&crate::criteria::numbered(&criteria.list), fit::CRITERIA)
            ));
        }
        let existing = cov.get(&r.key).map(Vec::as_slice).unwrap_or_default();
        let maybe = possible.get(&r.key).map(Vec::as_slice).unwrap_or_default();
        let texts: Vec<String> = existing
            .iter()
            .chain(maybe.iter().map(|m| &m.0))
            .map(Issue::test_text)
            .collect();
        let most = fit::share(texts.iter().map(|t| t.chars().count()));
        let (theirs, others) = texts.split_at(existing.len());
        let mut test_text = |t: &str| clip(t, most).replace('\n', "\n    ");
        p.push(format!("Existing tests ({}):", existing.len()));
        for (t, text) in existing.iter().zip(theirs) {
            p.push(format!(
                "  - {}: {}\n    {}",
                t.key,
                t.summary,
                test_text(text)
            ));
        }
        if !maybe.is_empty() {
            p.push(format!(
                "Possibly related tests NOT linked to this requirement ({}), found by similarity. \
                 Count them as coverage only if they really test this requirement:",
                maybe.len()
            ));
            for ((t, sim), text) in maybe.iter().zip(others) {
                p.push(format!(
                    "  - {}: {} (similarity {:.2})\n    {}",
                    t.key,
                    t.summary,
                    sim,
                    test_text(text)
                ));
            }
        }
        for section in [
            crate::ncr::story_section(ncrs),
            crate::stale::story_section(ctx.changes.get(&r.key)),
            crate::story_comments::story_section(
                ctx.comments
                    .get(&r.key)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
            ),
            ctx.knowledge.story_text(
                &r.key,
                &format!("{} {} {}", r.summary, r.description, r.acceptance_criteria),
            ),
        ] {
            if !section.is_empty() {
                p.push(section);
            }
        }
        (p.join("\n"), cut)
    }

    /// Identifies the AI input for a cached result: the same story text, tests, model and
    /// instructions give the same fingerprint.
    pub(crate) fn fingerprint(&self, work: Work, system: &str, input: &str) -> String {
        self.fingerprint_of(self.s.model_for(Tier::Main, work), system, input)
    }

    fn fingerprint_of(&self, model: &str, system: &str, input: &str) -> String {
        fingerprint(&[CACHE_VERSION, model, &self.s.ai_base_url, system, input])
    }

    /// The model that analyses stories (the light model falls back to the main one).
    pub fn model(&self, tier: Tier) -> &str {
        self.s.model_for(tier, Work::Analysis)
    }

    /// Short stories go to the light model when one is set and a size limit is given.
    fn tier_for(&self, prompt: &str) -> Tier {
        if !self.s.ai_light_model.is_empty()
            && self.s.ai_light_story_tokens > 0
            && estimate_tokens(prompt) < self.s.ai_light_story_tokens
        {
            Tier::Light
        } else {
            Tier::Main
        }
    }

    /// The instructions of the story analysis, and what comes before the stories.
    pub(crate) async fn story_question(
        &self,
        brief: &ProjectBrief,
        ctx: &StoryContext<'_>,
    ) -> (String, String) {
        let mut context = format!(
            "PROJECT BRIEF\n{}\nModules: {}\nRoles: {}\nKey risks: {}\n",
            brief.summary,
            brief.modules.join(", "),
            brief.user_roles.join(", "),
            brief.key_risks.join(", ")
        );
        if !brief.known_problems.is_empty() {
            context.push_str(&format!(
                "Known problems (from non-conformance reports): {}\n",
                brief.known_problems.join("; ")
            ));
        }
        let system = format!(
            "{GAP_SYSTEM}{}{}{}",
            self.house_style().await,
            ctx.knowledge.system_text(),
            language_rule(&self.s.output_language)
        );
        (system, format!("{context}\n\nREQUIREMENTS TO REVIEW"))
    }

    /// Ask the AI about each story, `ai_batch_size` stories per request and `ai_concurrency`
    /// requests at a time. Stories whose input is unchanged since an earlier run re-use that
    /// result. Each result is saved as soon as its batch returns, so a cancelled or crashed run
    /// continues where it stopped.
    pub async fn gap_analysis(
        &self,
        project: &str,
        brief: &ProjectBrief,
        reqs: &[Issue],
        ctx: &StoryContext<'_>,
        tracker: &Tracker,
    ) -> Result<Vec<StoryGap>> {
        use futures::stream::{self, StreamExt};

        let (gap_system, head) = self.story_question(brief, ctx).await;
        let (gap_system, head) = (gap_system.as_str(), head.as_str());
        let mut out = Vec::new();
        // Room per request when the context window is known: the instructions and project brief,
        // the stories, and space for the answer must all fit (10% kept free for estimate errors).
        let window = self.s.ai_context_tokens * 9 / 10;
        let fixed = estimate_tokens(gap_system) + estimate_tokens(head) + 100;
        let answer_room = |n: u64| {
            self.s
                .ai_max_tokens
                .map(u64::from)
                .unwrap_or(ANSWER_TOKENS_PER_STORY * n)
        };
        let max_story = window.saturating_sub(fixed + answer_room(1)).max(500);

        // The stories the AI has to look at
        let mut todo: Vec<Todo> = Vec::new();
        for r in reqs {
            let (mut prompt, mut cut) = self.story_prompt(r, ctx);
            if window > 0 {
                let fits = clip_tokens(&prompt, max_story);
                cut |= fits != prompt;
                prompt = fits;
            }
            let tier = self.tier_for(&prompt);
            let fp = self.fingerprint_of(self.model(tier), gap_system, &prompt);
            match self
                .store
                .cached_result(project, &r.key, &fp)?
                .and_then(|v| serde_json::from_value::<StoryGap>(v).ok())
            {
                Some(g) => out.push(g),
                None => todo.push(Todo {
                    key: r.key.clone(),
                    prompt,
                    fp,
                    tier,
                    cut,
                }),
            }
        }
        tracker.reused(out.len());
        if !out.is_empty() {
            tracing::info!(
                "{project}: {} stories unchanged since the last run, re-used",
                out.len()
            );
        }
        tracker.stage(Stage::Analyse);

        // Up to `ai_batch_size` stories per request, fewer when they would not fit the window;
        // each request goes to one model, so light and main stories are batched apart.
        tracker.light_stories(todo.iter().filter(|t| t.tier == Tier::Light).count());
        todo.sort_by_key(|t| t.tier == Tier::Main);
        let mut batches: Vec<Vec<Todo>> = Vec::new();
        let mut cur: Vec<Todo> = Vec::new();
        let mut cur_tokens = 0;
        for item in todo {
            let t = estimate_tokens(&item.prompt);
            let n = cur.len() as u64 + 1;
            let too_big = match window {
                0 => cur_tokens + t > fit::ENTRIES,
                _ => fixed + cur_tokens + t + answer_room(n) > window,
            };
            let other_model = cur.first().is_some_and(|c| c.tier != item.tier);
            if !cur.is_empty() && (cur.len() >= self.s.ai_batch_size || too_big || other_model) {
                batches.push(std::mem::take(&mut cur));
                cur_tokens = 0;
            }
            cur_tokens += t;
            cur.push(item);
        }
        if !cur.is_empty() {
            batches.push(cur);
        }
        tracker.set_estimate(
            batches
                .iter()
                .map(|b| {
                    fixed
                        + b.iter().map(|i| estimate_tokens(&i.prompt)).sum::<u64>()
                        + TYPICAL_ANSWER_TOKENS * b.len() as u64
                })
                .sum(),
        );
        let n_batches = batches.len();
        let learned = &Learned::default();
        let results: Vec<Vec<StoryGap>> = stream::iter(batches.into_iter().enumerate())
            .map(|(n, batch)| async move {
                let stop = || tracker.cancelled() || tracker.over_budget();
                if stop() {
                    return vec![];
                }
                let light = Light(self.ai.as_ref());
                let ai: &dyn Ai = if batch[0].tier == Tier::Light {
                    &light
                } else {
                    self.ai.as_ref()
                };
                tracing::info!(
                    "gap analysis batch {}/{n_batches} ({} stories)",
                    n + 1,
                    batch.len()
                );
                let question = Entries {
                    ai,
                    system: gap_system,
                    head,
                    entries: batch
                        .iter()
                        .map(|t| (t.key.clone(), t.prompt.clone()))
                        .collect(),
                    learned,
                    stop: &stop,
                };
                let call = question.each(false, |g: GapAnalysis| {
                    let named = |sg: StoryGap| (sg.key.clone(), sg);
                    g.stories.into_iter().map(named).collect()
                });
                let mut answers = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return vec![],
                };
                // over the budget in the middle: the run ends, finished stories are saved
                let ended = answers.error.is_none() && stop();
                let why = match &answers.error {
                    Some(e) => format!("(analysis failed: {e:#})"),
                    None => "(not analysed: model skipped this requirement)".into(),
                };
                let mut got = Vec::new();
                for (i, t) in batch.iter().enumerate() {
                    got.push(match answers.found.remove(&i) {
                        Some(sg) => {
                            let mut sg = sg.of(&t.key);
                            if let Some(r) = reqs.iter().find(|r| r.key == t.key) {
                                let shown = ctx.shown_tests(&r.key);
                                crate::criteria::judge(
                                    &mut sg,
                                    &crate::criteria::of(r).list,
                                    &shown,
                                );
                            }
                            sg.cut = t.cut || answers.cut.contains(&i);
                            self.keep_story(project, t, &sg);
                            sg
                        }
                        None if ended => continue,
                        None => StoryGap {
                            missing_scenarios: vec![why.clone()],
                            failed: true,
                            ..StoryGap::empty(&t.key)
                        },
                    });
                }
                let failed = got.iter().filter(|g| g.failed).count();
                tracker.batch_done(got.len() - failed, failed);
                got
            })
            .buffer_unordered(self.s.ai_concurrency.max(1))
            .collect()
            .await;
        if tracker.cancelled() {
            anyhow::bail!(Cancelled);
        }
        if tracker.over_budget() {
            anyhow::bail!(BudgetReached(self.s.ai_token_budget));
        }
        let mut new: Vec<StoryGap> = results.into_iter().flatten().collect();
        if out.is_empty() && !new.is_empty() && new.iter().all(|g| g.failed) {
            anyhow::bail!(NothingAnalysed {
                stories: new.len(),
                why: new[0].missing_scenarios.join(" "),
            });
        }
        // a story the AI failed on keeps the result of the earlier analysis, if it has one
        for g in new.iter_mut().filter(|g| g.failed) {
            if let Some(last) = self
                .store
                .last_result(project, &g.key)?
                .and_then(|v| serde_json::from_value::<StoryGap>(v).ok())
            {
                *g = StoryGap {
                    earlier: true,
                    ..last
                };
            }
        }
        out.extend(new);
        // Same order as the stories, whatever order the batches finished in.
        let order: BTreeMap<&str, usize> = reqs
            .iter()
            .enumerate()
            .map(|(i, r)| (r.key.as_str(), i))
            .collect();
        out.sort_by_key(|g| order.get(g.key.as_str()).copied().unwrap_or(usize::MAX));
        Ok(out)
    }

    /// Save the AI's answer about a story, so an unchanged story is not asked about again.
    fn keep_story(&self, project: &str, t: &Todo, sg: &StoryGap) {
        let saved = serde_json::to_value(sg)
            .map_err(anyhow::Error::from)
            .and_then(|v| self.store.put_cached_result(project, &t.key, &t.fp, &v));
        if let Err(e) = saved {
            tracing::warn!("could not cache the result for {}: {e:#}", t.key);
        }
    }

    /// (match, duplicate) similarity thresholds. The demo bag-of-words embedder scores lower
    /// than real embedding models, so demo mode uses its own values.
    pub fn sim_thresholds(&self) -> (f32, f32) {
        if self.s.demo_mode {
            (0.5, 0.6)
        } else {
            (self.s.emb_match_threshold, self.s.emb_dup_threshold)
        }
    }

    /// Embed stories and tests; for each story, the unlinked tests most similar to it.
    /// Returns the matches and the test vectors (reused for duplicate detection).
    pub async fn find_unlinked(
        &self,
        e: &dyn Embedder,
        reqs: &[Issue],
        tests: &[Issue],
        cov: &BTreeMap<String, Vec<Issue>>,
    ) -> Result<(PossibleTests, Vec<Vec<f32>>)> {
        let req_texts: Vec<String> = reqs.iter().map(issue_text).collect();
        let test_texts: Vec<String> = tests.iter().map(issue_text).collect();
        let rv = embed_cached(e, &self.store, &req_texts).await?;
        let tv = embed_cached(e, &self.store, &test_texts).await?;
        let mut out = PossibleTests::new();
        for (r, rvec) in reqs.iter().zip(&rv) {
            let linked: HashSet<&str> = cov
                .get(&r.key)
                .map(|v| v.iter().map(|t| t.key.as_str()).collect())
                .unwrap_or_default();
            let mut m: Vec<(Issue, f32)> = tests
                .iter()
                .zip(&tv)
                .filter(|(t, _)| !linked.contains(t.key.as_str()))
                .map(|(t, v)| (t.clone(), cosine(rvec, v)))
                .filter(|(_, sim)| *sim >= self.sim_thresholds().0)
                .collect();
            m.sort_by(|a, b| b.1.total_cmp(&a.1));
            m.truncate(3);
            if !m.is_empty() {
                out.insert(r.key.clone(), m);
            }
        }
        Ok((out, tv))
    }

    /// Run the full pipeline, store the report and new drafts, and return the report.
    /// Analyse a project (re-using unchanged results from earlier runs).
    pub async fn run(&self, project: &str) -> Result<Value> {
        self.run_tracked(project, &Tracker::new(project), false)
            .await
    }

    /// Analyse a project and report progress to `tracker`. `fresh` ignores earlier results.
    pub async fn run_tracked(
        &self,
        project: &str,
        tracker: &Tracker,
        fresh: bool,
    ) -> Result<Value> {
        if fresh {
            self.store.outdate_results(project)?;
        }
        tracker.uses_embeddings(self.embedder.is_some());
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::Fetch);
        // stories, tests and NCRs at the same time
        let read = async {
            Ok(tokio::join!(
                self.fetch(project),
                self.fetch_ncrs_with_note(project)
            ))
        };
        let (fetched, ncrs) = crate::progress::or_cancelled(read).await?;
        let (reqs, mut tests) = fetched?;
        let mut warnings: Vec<String> = limit_warnings(reqs.len(), tests.len());
        let ncrs = match ncrs {
            Ok((n, note)) => {
                warnings.extend(note);
                n
            }
            Err(err) => {
                tracing::warn!("NCRs not read: {err:#}");
                warnings.push(format!("Non-conformance reports not read: {err:#}"));
                vec![]
            }
        };
        // NCR types analysed as requirements are not also used as related knowledge
        let ncrs: Vec<Issue> = ncrs
            .into_iter()
            .filter(|n| !reqs.iter().any(|r| r.key == n.key))
            .collect();
        count(READ, "Stories", reqs.len());
        count(READ, "Tests", tests.len());
        count(READ, "NCRs", ncrs.len());
        tracker.set_total(reqs.len());
        tracker.stage(Stage::Brief);
        let brief = if reqs.is_empty() {
            ProjectBrief {
                summary: "No open requirements.".into(),
                ..Default::default()
            }
        } else {
            let ai_brief = match self.project_brief(project, &reqs, &ncrs).await {
                Ok(b) => b,
                // about this one request only: the stories can be analysed without it
                Err(e) if e.is::<Declined>() || e.is::<TooBig>() || e.is::<BadAnswer>() => {
                    tracing::warn!("{project}: no project brief: {e:#}");
                    warnings.push(format!(
                        "The AI wrote no summary of the project, so the stories were analysed without it: {e:#}"
                    ));
                    ProjectBrief::default()
                }
                Err(e) => return Err(e),
            };
            // the fields the user corrected on the Project knowledge page win
            self.effective_brief(project, &ai_brief)
        };
        let related = crate::ncr::relate(&reqs, &ncrs);
        let related_keys: BTreeMap<String, Vec<String>> = related
            .iter()
            .map(|(k, v)| (k.clone(), v.iter().map(|n| n.key.clone()).collect()))
            .collect();
        let linked: HashSet<String> = coverage_map(&reqs, &tests)
            .into_values()
            .flatten()
            .map(|t| t.key)
            .collect();
        if self.embedder.is_some() {
            // any test may be about a story
            warnings.extend(self.read_steps(&mut tests, &linked).await);
        } else {
            let (mut some, rest): (Vec<Issue>, Vec<Issue>) =
                tests.into_iter().partition(|t| linked.contains(&t.key));
            warnings.extend(self.read_steps(&mut some, &linked).await);
            some.extend(rest);
            tests = some;
        }
        let cov = coverage_map(&reqs, &tests);
        let with_test = cov.values().filter(|t| !t.is_empty()).count();
        count(READ, "Stories with a linked test", with_test);
        let (possible, test_vecs) = match &self.embedder {
            Some(e) if !reqs.is_empty() => {
                tracker.stage(Stage::Embed);
                match self.find_unlinked(e.as_ref(), &reqs, &tests, &cov).await {
                    Ok(x) => x,
                    Err(err) => {
                        tracing::warn!("embedding step skipped: {err:#}");
                        warnings.push(format!("Embedding model not used: {err:#}"));
                        (PossibleTests::new(), vec![])
                    }
                }
            }
            _ => (PossibleTests::new(), vec![]),
        };
        let mut changes = BTreeMap::new();
        for r in &reqs {
            let body = crate::stale::story_body(r);
            if let Some(c) = self.store.story_seen(project, &r.key, &body, &r.updated)? {
                changes.insert(r.key.clone(), c);
            }
        }
        let comments = match self.story_comments(project, &reqs).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("{project}: comments not read: {e:#}");
                warnings.push(format!(
                    "The comments on the stories were not read: {}",
                    crate::trouble::text(&e)
                ));
                BTreeMap::new()
            }
        };
        let ctx = StoryContext {
            cov,
            possible,
            related,
            changes,
            comments,
            knowledge: self.knowledge(project),
        };
        let stale = crate::stale::stale_tests(
            &reqs,
            &ctx.changes,
            &ctx.cov,
            &self.store.test_reviews(project)?,
        );
        let mut gaps = self
            .gap_analysis(project, &brief, &reqs, &ctx, tracker)
            .await?;
        let (cov, possible, related) = (&ctx.cov, &ctx.possible, &ctx.related);
        tracker.stage(Stage::Drafts);
        let (kept, none) = (
            gaps.iter().filter(|g| g.earlier).count(),
            gaps.iter().filter(|g| g.failed).count(),
        );
        if kept > 0 {
            warnings.push(format!(
                "The AI failed on {kept} stor{} in this run; the report shows {} earlier result. Analyze the project again to update {}.",
                if kept == 1 { "y" } else { "ies" },
                if kept == 1 { "its" } else { "their" },
                if kept == 1 { "it" } else { "them" },
            ));
        }
        if none > 0 {
            warnings.push(format!(
                "The AI failed on {none} stor{} without an earlier result (\"Not analysed\"). Analyze the project again to add {}.",
                if none == 1 { "y" } else { "ies" },
                if none == 1 { "it" } else { "them" },
            ));
        }
        let cut: Vec<String> = gaps
            .iter()
            .filter(|g| g.cut)
            .map(|g| g.key.clone())
            .collect();
        warnings.extend(Some(fit::told(&cut)).filter(|w| !w.is_empty()));
        // also of stories that were analysed earlier: a person should look at them
        let speaks = |t: &str| crate::addressed::words(t).is_some();
        let mut addressed: BTreeSet<String> = BTreeSet::new();
        for r in &reqs {
            let comments = ctx.comments.get(&r.key).into_iter().flatten();
            let texts = [&r.summary, &r.description, &r.acceptance_criteria];
            if texts.into_iter().chain(comments).any(|t| speaks(t)) {
                addressed.insert(r.key.clone());
            }
        }
        let of_tests = tests.iter().filter(|t| speaks(&t.test_text()));
        addressed.extend(of_tests.map(|t| t.key.clone()));
        warnings.extend(Some(crate::addressed::told(&addressed)).filter(|w| !w.is_empty()));
        let of_backup = tracker.tokens().backup_requests;
        if of_backup > 0 {
            warnings.push(format!(
                "The backup model {} answered {of_backup} request{} of this analysis, because the usual model was not available.",
                self.s.ai_backup_model,
                if of_backup == 1 { "" } else { "s" },
            ));
        }
        let reused = tracker.snapshot().reused;

        // Save drafts, skipping exact and (with embeddings) near-duplicates of existing tests,
        // of drafts from earlier runs, and of each other.
        let existing: HashSet<String> = tests
            .iter()
            .map(|t| t.summary.trim().to_lowercase())
            .collect();
        let mut candidates: Vec<crate::models::SuggestedTest> = Vec::new();
        for g in &mut gaps {
            for t in &mut g.suggested_tests {
                t.covers = g.key.clone();
                if !existing.contains(&t.title.trim().to_lowercase()) {
                    candidates.push(t.clone());
                }
            }
        }
        let mut skipped: Vec<Value> = Vec::new();
        let mut keep = vec![true; candidates.len()];
        if let (Some(e), false) = (
            &self.embedder,
            candidates.is_empty() || test_vecs.len() != tests.len(),
        ) {
            let mut earlier = self.store.list_drafts(project, None)?;
            earlier.retain(|d| self.store.may_tell(&d.test));
            let draft_text =
                |t: &crate::models::SuggestedTest| format!("{}\n{}", t.title, t.scenario);
            let texts: Vec<String> = candidates.iter().map(draft_text).collect();
            let earlier_texts: Vec<String> = earlier.iter().map(|d| draft_text(&d.test)).collect();
            match (
                embed_cached(e.as_ref(), &self.store, &texts).await,
                embed_cached(e.as_ref(), &self.store, &earlier_texts).await,
            ) {
                (Ok(cv), Ok(ev)) => {
                    for i in 0..candidates.len() {
                        let mut best: Option<(String, f32)> = None;
                        let mut consider = |name: String, sim: f32| {
                            if sim >= self.sim_thresholds().1
                                && best.as_ref().is_none_or(|b| sim > b.1)
                            {
                                best = Some((name, sim));
                            }
                        };
                        for (t, v) in tests.iter().zip(&test_vecs) {
                            consider(format!("{}: {}", t.key, t.summary), cosine(&cv[i], v));
                        }
                        for (d, v) in earlier.iter().zip(&ev) {
                            // a draft identical to an earlier one is handled by the database
                            if d.test.title != candidates[i].title {
                                consider(format!("draft: {}", d.test.title), cosine(&cv[i], v));
                            }
                        }
                        for j in 0..i {
                            if keep[j] {
                                consider(
                                    format!("draft: {}", candidates[j].title),
                                    cosine(&cv[i], &cv[j]),
                                );
                            }
                        }
                        if let Some((name, sim)) = best {
                            keep[i] = false;
                            skipped.push(json!({
                                "title": candidates[i].title, "covers": candidates[i].covers,
                                "similar_to": name, "similarity": ((sim as f64) * 100.0).round() / 100.0,
                                "test": candidates[i],
                            }));
                        }
                    }
                }
                (Err(err), _) | (_, Err(err)) => {
                    warnings.push(format!("Duplicate check skipped: {err:#}"));
                }
            }
        }
        let mut new_drafts = 0;
        for (t, k) in candidates.iter().zip(&keep) {
            if !*k {
                continue;
            }
            if let Some(id) = self.store.add_draft(project, t)? {
                new_drafts += 1;
                if self.s.auto_publish {
                    // approved without a review; creating it in Jira still asks
                    self.store
                        .set_status(id, "approved", None, Some("approved automatically"))?;
                }
            }
        }
        let skipped_titles: HashSet<String> = skipped
            .iter()
            .filter_map(|s| s["title"].as_str().map(String::from))
            .collect();
        let covered = cov.values().filter(|v| !v.is_empty()).count();
        let pct = if reqs.is_empty() {
            100.0
        } else {
            (1000.0 * covered as f64 / reqs.len() as f64).round() / 10.0
        };
        let scored: Vec<&StoryGap> = gaps.iter().filter(|g| !g.failed).collect();
        let avg = (!scored.is_empty()).then(|| {
            (10.0 * scored.iter().map(|g| g.coverage_score as f64).sum::<f64>()
                / scored.len() as f64)
                .round()
                / 10.0
        });

        let find = |k: &str| reqs.iter().find(|r| r.key == k);
        let mut rows: Vec<(Category, Value)> = gaps
            .iter()
            .map(|g| {
                let linked: Vec<String> = cov
                    .get(&g.key)
                    .map(|v| v.iter().map(|t| t.key.clone()).collect())
                    .unwrap_or_default();
                let maybe = possible.get(&g.key).map(Vec::as_slice).unwrap_or_default();
                let cat = Category::classify(
                    linked.len(),
                    maybe.len(),
                    g.coverage_score,
                    g.failed,
                    self.s.coverage_weak_below,
                    self.s.coverage_good_from,
                );
                let row = json!({
                    "key": g.key,
                    "summary": find(&g.key).map(|r| r.summary.as_str()).unwrap_or_default(),
                    "type": find(&g.key).map(|r| r.issue_type.as_str()).unwrap_or_default(),
                    "fix_versions": find(&g.key).map(|r| r.fix_versions.clone()).unwrap_or_default(),
                    "category": cat,
                    "linked_tests": linked,
                    "linked_test_info": cov.get(&g.key).map(|v| v.iter().map(|t| json!({
                        "key": t.key, "summary": t.summary, "status": t.status,
                        "description": t.description.chars().take(400).collect::<String>(),
                    })).collect::<Vec<_>>()).unwrap_or_default(),
                    "coverage_score": g.coverage_score,
                    "criteria": g.criteria,
                    // the story has no criteria: these are the behaviours its text states
                    "criteria_from_text": !g.criteria.is_empty()
                        && find(&g.key).is_some_and(|r| crate::criteria::of(r).list.is_empty()),
                    "earlier_result": g.earlier,
                    "missing_scenarios": g.missing_scenarios,
                    "possible_tests": maybe.iter().map(|(t, sim)| json!({
                        "key": t.key, "summary": t.summary, "similarity": ((*sim as f64) * 100.0).round() / 100.0,
                    })).collect::<Vec<_>>(),
                    "related_ncrs": related.get(&g.key).map(|v| v.iter().map(|n| json!({
                        "key": n.key, "summary": n.summary, "status": n.status, "open": !n.done,
                    })).collect::<Vec<_>>()).unwrap_or_default(),
                    "tests_to_review": stale.iter().filter(|s| s["story"] == g.key.as_str())
                        .map(|s| s["test"].clone()).collect::<Vec<_>>(),
                    "suggested_count": g.suggested_tests.iter().filter(|t| !skipped_titles.contains(&t.title)).count(),
                    "suggested_titles": g.suggested_tests.iter().map(|t| t.title.clone())
                        .filter(|t| !skipped_titles.contains(t)).collect::<Vec<_>>(),
                });
                (cat, row)
            })
            .collect();
        // Most urgent first: category order, then lowest score
        rows.sort_by_key(|(c, r)| {
            let order = Category::ALL.iter().position(|x| x == c).unwrap_or(9);
            (order, r["coverage_score"].as_u64().unwrap_or(0))
        });
        for c in Category::ALL {
            count(
                RESULT,
                c.label(),
                rows.iter().filter(|(rc, _)| *rc == c).count(),
            );
        }
        count(RESULT, "New test drafts", new_drafts);
        count(RESULT, "Drafts left out as duplicates", skipped.len());
        let previous = self.store.latest_report(project)?;
        let row_values: Vec<Value> = rows.iter().map(|(_, r)| r.clone()).collect();
        let changes = changes_since(previous.as_ref(), &row_values);
        let categories: serde_json::Map<String, Value> = Category::ALL
            .iter()
            .map(|c| {
                let n = rows.iter().filter(|(rc, _)| rc == c).count();
                (
                    c.as_str().to_string(),
                    json!({"label": c.label(), "count": n}),
                )
            })
            .collect();

        let (stories, stories_covered) = crate::since::stories(&row_values, &self.s.ncr_types);
        let report = json!({
            "project": project,
            "generated_at": crate::dates::stamp(),
            "brief": brief,
            "thresholds": {"weak_below": self.s.coverage_weak_below, "good_from": self.s.coverage_good_from},
            "totals": {
                "requirements": reqs.len(), "tests": tests.len(), "covered": covered,
                "stories": stories, "stories_covered": stories_covered,
                "uncovered": reqs.len() - covered, "coverage_pct": pct, "avg_coverage_score": avg,
                "new_drafts": new_drafts,
                "possibly_covered": possible.len(),
                "tests_to_review": stale.len(),
                "duplicates_skipped": skipped.len(),
                "reused_from_last_run": reused,
                "tokens": tracker.tokens(),
                "light_model_stories": tracker.snapshot().light_stories,
            },
            "embedding_model": self.embedder.as_ref().map(|e| e.model().to_string()),
            "models": {
                "main": self.model(Tier::Main),
                "light": (!self.s.ai_light_model.is_empty()).then(|| self.s.ai_light_model.clone()),
                "light_story_tokens": self.s.ai_light_story_tokens,
            },
            "thresholds_similarity": {"match": self.sim_thresholds().0, "duplicate": self.sim_thresholds().1},
            "skipped_duplicates": skipped,
            "warnings": warnings,
            "categories": categories,
            "changes": changes,
            "stale_tests": stale,
            "ncr": (!ncrs.is_empty()).then(|| crate::ncr::insights(&ncrs, &tests, &related_keys, &brief.known_problems)),
            "requirements": row_values,
        });
        self.store.save_report(project, &report)?;
        // Questions for the team about what the AI had to guess: the most urgent stories first.
        // Not needed for the report, so a failure only leaves the earlier questions.
        if !reqs.is_empty() && !tracker.cancelled() {
            tracker.stage(Stage::Questions);
            let order: Vec<&str> = row_values
                .iter()
                .filter_map(|r| r["key"].as_str())
                .collect();
            let mut asked: Vec<Issue> = reqs.clone();
            asked.sort_by_key(|r| order.iter().position(|k| *k == r.key).unwrap_or(usize::MAX));
            if let Err(e) = self.ask_questions(project, &brief, &asked, &ncrs).await {
                tracing::warn!("questions not asked: {e:#}");
            }
            // and rules from the test drafts rejected since the last time
            self.learn_if_due(project).await;
        }
        // the report counts every token of the run, the questions and lessons included,
        // so it shows the same total as the progress card
        let mut report = report;
        let tokens = serde_json::to_value(tracker.tokens())?;
        // how long each step took, to see where the time goes
        let mut steps = tracker.steps();
        steps.iter_mut().for_each(|s| s.done = true);
        let timings = json!({"elapsed_s": tracker.elapsed_s(), "steps": steps});
        self.store.set_report_run(project, &tokens, &timings)?;
        report["totals"]["tokens"] = tokens;
        report["totals"]["timings"] = timings;
        Ok(report)
    }
}

/// How urgent a group is: lower = more urgent (the order of `Category::ALL`).
fn urgency(cat: &str) -> Option<usize> {
    let c = Category::parse(cat)?;
    (c != Category::NotAnalysed).then(|| Category::ALL.iter().position(|x| *x == c))?
}

/// What changed since the previous report: new and removed stories, and stories whose group or
/// score got worse or better (a score change of 10 points or more counts within a group).
/// Null when there is no previous report.
pub fn changes_since(previous: Option<&Value>, rows: &[Value]) -> Value {
    let Some(prev) = previous else {
        return Value::Null;
    };
    let old: BTreeMap<&str, &Value> = prev["requirements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["key"].as_str()?, r)))
        .collect();
    let brief = |r: &Value| json!({"key": r["key"], "summary": r["summary"], "category": r["category"], "coverage_score": r["coverage_score"]});
    let (mut new, mut worse, mut better) = (vec![], vec![], vec![]);
    let mut seen = HashSet::new();
    for r in rows {
        let Some(key) = r["key"].as_str() else {
            continue;
        };
        seen.insert(key);
        let Some(o) = old.get(key) else {
            new.push(brief(r));
            continue;
        };
        let (Some(u_old), Some(u_new)) = (
            urgency(o["category"].as_str().unwrap_or_default()),
            urgency(r["category"].as_str().unwrap_or_default()),
        ) else {
            continue;
        };
        let s_old = o["coverage_score"].as_i64().unwrap_or(0);
        let s_new = r["coverage_score"].as_i64().unwrap_or(0);
        let mut c = brief(r);
        c["from_category"] = o["category"].clone();
        c["from_score"] = json!(s_old);
        if u_new < u_old || (u_new == u_old && s_new <= s_old - 10) {
            worse.push(c);
        } else if u_new > u_old || (u_new == u_old && s_new >= s_old + 10) {
            better.push(c);
        }
    }
    let removed: Vec<Value> = old
        .iter()
        .filter(|(k, _)| !seen.contains(*k))
        .map(|(_, r)| json!({"key": r["key"], "summary": r["summary"]}))
        .collect();
    json!({
        "since": prev["generated_at"],
        "coverage_pct_before": prev["totals"]["coverage_pct"],
        "avg_score_before": prev["totals"]["avg_coverage_score"],
        "new": new, "removed": removed, "worse": worse, "better": better,
    })
}

/// Render a stored report as Markdown (for Confluence, email, PR descriptions ...).
pub fn report_to_markdown(rep: &Value) -> String {
    let t = &rep["totals"];
    let s = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => "–".into(),
        o => o.to_string(),
    };
    let mut out = vec![
        format!("# Test coverage report — {}", s(&rep["project"])),
        format!("_Generated {}_", s(&rep["generated_at"])),
        String::new(),
        "## Project brief".into(),
        s(&rep["brief"]["summary"]),
        String::new(),
    ];
    if let Some(r) = rep["brief"]["key_risks"]
        .as_array()
        .filter(|r| !r.is_empty())
    {
        out.push(format!(
            "**Key risks:** {}",
            r.iter().map(s).collect::<Vec<_>>().join("; ")
        ));
        out.push(String::new());
    }
    if let Some(k) = rep["brief"]["known_problems"]
        .as_array()
        .filter(|k| !k.is_empty())
    {
        out.push(format!(
            "**Known problems (from NCRs):** {}",
            k.iter().map(s).collect::<Vec<_>>().join("; ")
        ));
        out.push(String::new());
    }
    out.push("## Summary".into());
    out.push("| Requirements | Tests | Covered | Uncovered | Coverage | Avg. quality score | New drafts |".into());
    out.push("|---|---|---|---|---|---|---|".into());
    out.push(format!(
        "| {} | {} | {} | {} | {}% | {} | {} |",
        s(&t["requirements"]),
        s(&t["tests"]),
        s(&t["covered"]),
        s(&t["uncovered"]),
        s(&t["coverage_pct"]),
        s(&t["avg_coverage_score"]),
        s(&t["new_drafts"])
    ));
    out.push(String::new());
    let cats: Vec<String> = Category::ALL
        .iter()
        .filter_map(|c| {
            let n = rep["categories"][c.as_str()]["count"].as_u64()?;
            (n > 0).then(|| format!("{}: **{n}**", c.label()))
        })
        .collect();
    if !cats.is_empty() {
        out.push(cats.join(" · "));
        out.push(String::new());
    }
    let ch = &rep["changes"];
    if ch.is_object() {
        out.push(format!(
            "## Since the analysis before ({})",
            s(&ch["since"])
        ));
        let mut any = false;
        for (k, title) in [
            ("worse", "Got worse"),
            ("new", "New stories"),
            ("better", "Improved"),
            ("removed", "Removed or closed"),
        ] {
            let items = ch[k].as_array().map(Vec::as_slice).unwrap_or_default();
            if items.is_empty() {
                continue;
            }
            any = true;
            out.push(format!("**{title} ({})**", items.len()));
            for i in items {
                let group = match (i["from_category"].as_str(), i["category"].as_str()) {
                    (Some(f), Some(c)) if f != c => format!(
                        " ({} → {})",
                        Category::parse(f).map_or(f, |x| x.label()),
                        Category::parse(c).map_or(c, |x| x.label())
                    ),
                    (Some(_), Some(_)) => format!(
                        " (score {} → {})",
                        s(&i["from_score"]),
                        s(&i["coverage_score"])
                    ),
                    _ => String::new(),
                };
                out.push(format!("- {} — {}{group}", s(&i["key"]), s(&i["summary"])));
            }
            out.push(String::new());
        }
        if !any {
            out.push("No changes.".into());
            out.push(String::new());
        }
    }
    let stale = rep["stale_tests"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !stale.is_empty() {
        out.push(format!("## Tests that may need updating ({})", stale.len()));
        out.push("Their story changed after the test was last edited.".into());
        out.push(String::new());
        for st in stale {
            out.push(format!(
                "- **{}** {} — story {} changed {}",
                s(&st["test"]),
                s(&st["test_summary"]),
                s(&st["story"]),
                s(&st["changed_at"])
            ));
            for (k, sign) in [("removed", "−"), ("added", "+")] {
                for l in st[k].as_array().into_iter().flatten() {
                    out.push(format!("  - {sign} {}", s(l)));
                }
            }
        }
        out.push(String::new());
    }
    let n = &rep["ncr"];
    if n.is_object() {
        out.push(format!(
            "## Non-conformance reports ({} in total, {} open)",
            s(&n["total"]),
            s(&n["open"])
        ));
        out.push("| Component | NCRs | Open | By severity |".into());
        out.push("|---|---|---|---|".into());
        for c in n["by_component"].as_array().into_iter().flatten() {
            let sev: Vec<String> = c["severity"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| format!("{} {v}", if k == "unset" { "no severity" } else { k }))
                .collect();
            out.push(format!(
                "| {} | {} | {} | {} |",
                s(&c["component"]),
                s(&c["total"]),
                s(&c["open"]),
                sev.join(", ")
            ));
        }
        out.push(String::new());
        let without = n["without_test"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if !without.is_empty() {
            out.push(format!(
                "**No test linked ({})** — a regression test would catch these again:",
                s(&n["without_test_count"])
            ));
            for i in without {
                let stories: Vec<String> = i["stories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(s)
                    .collect();
                out.push(format!(
                    "- {} — {} ({}{}){}",
                    s(&i["key"]),
                    s(&i["summary"]),
                    s(&i["status"]),
                    i["severity"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .map(|v| format!(", {v}"))
                        .unwrap_or_default(),
                    if stories.is_empty() {
                        String::new()
                    } else {
                        format!(" → related to {}", stories.join(", "))
                    }
                ));
            }
            out.push(String::new());
        }
    }
    for cat in Category::ALL {
        let rows: Vec<&Value> = rep["requirements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["category"] == cat.as_str())
            .collect();
        if rows.is_empty() {
            continue;
        }
        out.push(format!("## {} ({})", cat.label(), rows.len()));
        out.push(String::new());
        for r in rows {
            let linked: Vec<String> = r["linked_tests"]
                .as_array()
                .into_iter()
                .flatten()
                .map(s)
                .collect();
            out.push(format!(
                "### {} — {}  (score {}/100)",
                s(&r["key"]),
                s(&r["summary"]),
                s(&r["coverage_score"])
            ));
            out.push(format!(
                "Linked tests: {}  ",
                if linked.is_empty() {
                    "**none**".into()
                } else {
                    linked.join(", ")
                }
            ));
            let maybe: Vec<String> = r["possible_tests"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    format!(
                        "{} {} (similarity {})",
                        s(&t["key"]),
                        s(&t["summary"]),
                        s(&t["similarity"])
                    )
                })
                .collect();
            if !maybe.is_empty() {
                out.push("**Tests not linked:**".into());
                out.extend(maybe.iter().map(|m| format!("- {m}")));
            }
            let ncrs: Vec<String> = r["related_ncrs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| {
                    format!(
                        "{} {} ({})",
                        s(&n["key"]),
                        s(&n["summary"]),
                        s(&n["status"])
                    )
                })
                .collect();
            if !ncrs.is_empty() {
                out.push("**Related non-conformance reports:**".into());
                out.extend(ncrs.iter().map(|m| format!("- {m}")));
            }
            let criteria: Vec<CriterionCheck> =
                serde_json::from_value(r["criteria"].clone()).unwrap_or_default();
            if !criteria.is_empty() {
                let covered = criteria.iter().filter(|c| c.verdict == "covered").count();
                let what = match r["criteria_from_text"] == true {
                    true => "Behaviours stated in the text",
                    false => "Acceptance criteria",
                };
                out.push(format!(
                    "**{what} ({covered} of {} covered):**",
                    criteria.len()
                ));
                out.extend(criteria.iter().map(|c| {
                    let tests = match c.tests.is_empty() {
                        true => String::new(),
                        false => format!(" — {}", c.tests.join(", ")),
                    };
                    let text = c.text.replace('\n', "; ");
                    format!("- {}: {text}{tests}", c.label())
                }));
            }
            let missing: Vec<String> = r["missing_scenarios"]
                .as_array()
                .into_iter()
                .flatten()
                .map(s)
                .collect();
            if !missing.is_empty() {
                out.push("**Missing:**".into());
                out.extend(missing.iter().map(|m| format!("- {m}")));
            }
            let titles: Vec<String> = r["suggested_titles"]
                .as_array()
                .into_iter()
                .flatten()
                .map(s)
                .collect();
            if !titles.is_empty() {
                out.push("**Test cases that could be added (drafts ready for review):**".into());
                out.extend(titles.iter().map(|t| format!("- [ ] {t}")));
            }
            out.push(String::new());
        }
    }
    if let Some(d) = rep["skipped_duplicates"]
        .as_array()
        .filter(|d| !d.is_empty())
    {
        out.push(format!(
            "## Suggestions skipped as duplicates ({})",
            d.len()
        ));
        for x in d {
            out.push(format!(
                "- {} — similar to {} ({})",
                s(&x["title"]),
                s(&x["similar_to"]),
                s(&x["similarity"])
            ));
        }
        out.push(String::new());
    }
    out.join("\n")
}
