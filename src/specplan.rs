//! From a specification to Jira, the way a test engineer does it. The requirements no story
//! describes yet are grouped into draft stories; each story gets draft tests that check its
//! criteria; end-to-end tests follow a user through several stories; the stories are put under
//! epics and the tests into test sets. Everything stays in a plan per document until it is
//! approved, and is then created in Jira in an order in which every link has a target.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use futures::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{is_named, Entries, Learned, NoAnswers};
use crate::ai_work::Work;
use crate::analyzer::{clip, language_rule, wait_cancelled, Analyzer, BudgetReached, Cancelled};
use crate::models::{Issue, SuggestedTest, TestStep};
use crate::progress::{Stage, Tracker};
use crate::specdoc::same_text;
use crate::steps::{of_spec, state_now, Results, SpecCounts, Way};
use crate::store::Draft;
use crate::stories::{Criterion, StoryDraft};

/// Raise when the prompts change, so earlier answers are not used again.
const PLAN_VERSION: &str = "specplan-1";
const REQS_PER_CALL: usize = 40;
const WRITE_PER_CALL: usize = 3;
const TESTS_PER_CALL: usize = 2;
const JOURNEY_STORIES: usize = 25;
/// The label of stories written from a specification.
/// Requirements one story can be drafted from, picked on the page.
const MOST_PICKED: usize = 20;
const STORY_LABEL: &str = "from-specification";
/// Give up creating after this many failures in a row: Jira is down or refuses everything.
const FAILURES_IN_A_ROW: usize = 3;

pub const PLAN_SYSTEM: &str = "You are a senior test engineer turning a specification into user \
stories. You get requirements that no story describes yet, or only partly, in the order of the \
document. Group them into user stories.
- A story is one capability a user can use on its own. Its normal behaviour, its limits and its \
  error cases belong together in one story. Do not join unrelated requirements only because they \
  are in the same section.
- Put every requirement into exactly one story and leave none out. Usually a story has 1-6 requirements.
- A quality requirement (performance, security, logging) goes with the capability it limits; one \
  that applies to the whole system is a story of its own.
- title: the capability in a few words (max 80 characters).
- requirements: the IDs of its requirements, exactly as given.
- epic: the key of an existing epic when the story clearly belongs to it; otherwise the short name \
  of a new epic (max 50 characters) for its area. Use the same name for all stories of an area, \
  about one epic for 3-8 stories.";

pub const WRITE_SYSTEM: &str = "You are a requirements engineer writing user stories from the \
requirements of a specification. For every story you are given, write:
- story: its number, as given (S1, S2, …).
- summary: short, in the style of the project's stories (max 100 characters).
- user_story: \"As a <role>, I want <goal>, so that <benefit>.\"
- description: 1-4 sentences of context. No implementation.
- acceptance_criteria: 2-8 criteria in Given/When/Then form, each testable, unambiguous and with \
  an observable result. Together they cover every requirement of the story, with its limits and \
  error cases. requirements: the IDs of the requirements each criterion comes from.
- open_questions: what the specification leaves open and a tester must know, such as a missing \
  limit, message or role (may be empty).
Use only what the requirements say. Do not invent features, numbers, roles, messages or time-outs: \
what is missing is an open question.";

pub const TESTS_SYSTEM: &str = "You are a senior test engineer designing test cases from user \
stories. For every story you are given, design the tests its acceptance criteria need:
- Every criterion you are given is checked by at least one test. criteria: the numbers of the \
  criteria a test checks.
- Choose a test design technique for each criterion and name it in technique: equivalence \
  partitioning (valid and invalid classes), boundary value analysis (on, just below and just above \
  every limit), decision table (combinations of conditions), state transition (allowed and refused \
  changes of state), use case (the main flow), error guessing.
- Write positive and negative tests. Usually 2-8 tests per story, no two that check the same thing.
- title: what is checked, specific (max 120 characters). type: functional, negative, edge, \
  security, performance or regression. priority: Highest, High, Medium or Low, by the damage a \
  failure would do.
- preconditions: the state and data needed before step 1. steps: 2-10 concrete steps, each with \
  one action, its test data (exact values) and an expected result a tester can observe.
- smoke: true for the one test per story that shows its main function works at all.
Do not invent behaviour. Where the story leaves something open, test what it states.";

pub const JOURNEY_SYSTEM: &str = "You are a senior test engineer designing end-to-end tests. You \
get the user stories of a system. An end-to-end test follows one user through several stories to \
reach a real goal, across the borders between the features, and checks that data carries over from \
one to the next.
- Every test uses at least 2 of the stories. stories: their names exactly as given (S1, SHOP-12), \
  in the order the user goes through them.
- Start with the most important business flows. Then add flows with an alternative or a failure in \
  the middle that the user recovers from.
- Together the tests should pass through as many of the stories as make sense in a flow. Do not \
  force unrelated stories into one. At most 8 tests.
- title: the journey (max 120 characters). goal: what the user wants to reach, in one sentence.
- priority: Highest, High, Medium or Low. preconditions: users, data and state needed at the start.
- steps: 4-15 concrete steps, each with one action, its test data and an observable expected \
  result. Check at each border between stories that the data of the step before is still right.
Use only behaviour the stories describe.";

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct StoryPlan {
    pub stories: Vec<StoryIdea>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct StoryIdea {
    pub title: String,
    pub requirements: Vec<String>,
    #[serde(default)]
    pub epic: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct StoryTexts {
    pub stories: Vec<StoryText>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct StoryText {
    pub story: String,
    pub summary: String,
    #[serde(default)]
    pub user_story: String,
    #[serde(default)]
    pub description: String,
    #[schemars(length(min = 1))]
    pub acceptance_criteria: Vec<TracedCriterion>,
    #[serde(default)]
    pub open_questions: Vec<String>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct TracedCriterion {
    pub text: String,
    #[serde(default)]
    pub requirements: Vec<String>,
}

/// A step with its test data: [`TestStep`] does not ask the AI for data.
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct DesignedStep {
    pub action: String,
    /// The exact values to use; empty when the step needs none
    #[serde(default)]
    pub data: String,
    pub expected: String,
}

/// The steps of a test, without empty ones.
pub(crate) fn steps_of(steps: Vec<DesignedStep>) -> Vec<TestStep> {
    let steps = steps.into_iter().map(|s| TestStep {
        action: s.action.trim().to_string(),
        expected: or(&s.expected, "-"),
        data: s.data.trim().to_string(),
    });
    steps.filter(|s| !s.action.is_empty()).collect()
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct TestDesign {
    pub stories: Vec<StoryTests>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct StoryTests {
    pub story: String,
    pub tests: Vec<DesignedTest>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct DesignedTest {
    pub title: String,
    #[serde(default)]
    pub criteria: Vec<String>,
    #[serde(default)]
    #[schemars(extend("enum" = ["equivalence partitioning", "boundary value analysis", "decision table", "state transition", "use case", "error guessing"]))]
    pub technique: String,
    #[serde(default, rename = "type")]
    #[schemars(extend("enum" = ["functional", "negative", "edge", "security", "performance", "regression"]))]
    pub test_type: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["Highest", "High", "Medium", "Low"]))]
    pub priority: String,
    #[serde(default)]
    pub preconditions: String,
    pub steps: Vec<DesignedStep>,
    #[serde(default)]
    pub smoke: bool,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Journeys {
    pub journeys: Vec<Journey>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Journey {
    pub title: String,
    pub stories: Vec<String>,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["Highest", "High", "Medium", "Low"]))]
    pub priority: String,
    #[serde(default)]
    pub preconditions: String,
    pub steps: Vec<DesignedStep>,
}

/// What is planned for one document.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    pub epics: Vec<PlanEpic>,
    pub stories: Vec<PlanStory>,
    pub tests: Vec<PlanTest>,
    pub sets: Vec<PlanSet>,
    /// Stories already in Jira that tests of the plan refer to: key → summary
    pub known: BTreeMap<String, String>,
    /// When each step last ran, and what to tell about it
    pub steps: BTreeMap<String, StepRun>,
    /// The last number used in an id
    pub last: u32,
}

/// The stories and tests of all plans as rows of the Excel file.
#[derive(Default)]
pub(crate) struct PlanRows {
    pub stories: Vec<Vec<crate::traceability::Cell>>,
    pub tests: Vec<Vec<crate::traceability::Cell>>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StepRun {
    pub at: String,
    pub notes: Vec<String>,
}

/// An epic for stories of the plan: one of Jira (`existing`), or a new one.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanEpic {
    pub id: String,
    pub name: String,
    pub key: String,
    pub existing: bool,
}

/// Where an item is: written ("draft"), "approved", "rejected", or in Jira ("created"). A story
/// that is grouped but not written yet is "planned".
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanStory {
    pub id: String,
    pub title: String,
    pub reqs: Vec<String>,
    /// The requirements as they were when the story was written, to notice later changes
    pub from: BTreeMap<String, String>,
    pub epic: String,
    pub summary: String,
    pub user_story: String,
    pub description: String,
    pub criteria: Vec<PlanCriterion>,
    pub questions: Vec<String>,
    pub checks: Vec<String>,
    pub status: String,
    pub edited: bool,
    pub jira_key: String,
    pub warnings: Vec<String>,
    pub error: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanCriterion {
    /// Stays the same when the text is edited, so tests keep pointing to it
    pub id: String,
    pub text: String,
    pub reqs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanTest {
    pub id: String,
    /// "story" or "e2e"
    pub kind: String,
    /// Stories it checks: ids of the plan, or Jira keys
    pub stories: Vec<String>,
    #[serde(default)]
    pub criteria: Vec<String>,
    #[serde(default)]
    pub reqs: Vec<String>,
    /// Its requirements as they were when it was written
    #[serde(default)]
    pub from: BTreeMap<String, String>,
    #[serde(default)]
    pub technique: String,
    /// The AI would take it into the smoke test
    #[serde(default)]
    pub smoke: bool,
    /// Put into the smoke test, or taken out of it, by the user
    #[serde(default)]
    pub smoke_by_hand: Option<bool>,
    /// What the user wants to reach (end-to-end)
    #[serde(default)]
    pub goal: String,
    pub test: SuggestedTest,
    pub status: String,
    #[serde(default)]
    pub edited: bool,
    /// A test in Jira that looks the same
    #[serde(default)]
    pub similar: Option<Similar>,
    /// Its row in the table of test drafts, once it was sent to Jira
    #[serde(default)]
    pub draft: Option<i64>,
    #[serde(default)]
    pub jira_key: String,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub error: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Similar {
    pub key: String,
    pub summary: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanSet {
    pub id: String,
    /// "feature", "smoke", "e2e" or "regression"
    pub kind: String,
    pub name: String,
    pub tests: Vec<String>,
    /// Whether it is created in Jira
    pub on: bool,
    pub edited: bool,
    pub key: String,
    /// Its tests that are in the Jira set already
    pub added: Vec<String>,
    pub error: String,
}

/// The setting with the time the AI took per request in the last run.
const PACE: &str = "specplan_pace";
/// The steps that can run, in order.
pub const STEPS: [&str; 5] = ["check", "stories", "tests", "e2e", "groups"];

/// Whether an item counts: written and not rejected.
pub(crate) fn live(status: &str) -> bool {
    matches!(status, "draft" | "approved" | "created")
}

impl Plan {
    /// The Jira keys of stories that were created from requirement `id`.
    pub(crate) fn made_from(&self, id: &str) -> Vec<String> {
        let its = self
            .stories
            .iter()
            .filter(|s| s.reqs.iter().any(|r| r == id));
        let keys = its.map(|s| s.jira_key.clone());
        keys.filter(|k| !k.is_empty()).collect()
    }

    /// Requirements have other ids now: one before → what it is now.
    pub(crate) fn follow(&mut self, now: &crate::specdoc::Now) {
        let list = |ids: &mut Vec<String>| {
            let mut out: Vec<String> = vec![];
            for id in std::mem::take(ids) {
                let new = now.get(&id).cloned().unwrap_or_else(|| vec![id]);
                for n in new {
                    if !out.contains(&n) {
                        out.push(n);
                    }
                }
            }
            *ids = out;
        };
        let texts = |from: &mut BTreeMap<String, String>| {
            for (id, text) in std::mem::take(from) {
                let new = now
                    .get(&id)
                    .map_or(id, |n| n.first().cloned().unwrap_or_default());
                from.entry(new).or_insert(text);
            }
            from.remove("");
        };
        for s in &mut self.stories {
            list(&mut s.reqs);
            texts(&mut s.from);
            s.criteria.iter_mut().for_each(|c| list(&mut c.reqs));
        }
        for t in &mut self.tests {
            list(&mut t.reqs);
            // tests of a story in Jira: its criteria are the requirements
            list(&mut t.criteria);
            texts(&mut t.from);
        }
    }

    /// The requirements of a story whose text is another one now, or that are gone. A story in
    /// Jira that still describes the new text, by itself or with another one, is up to date.
    fn outdated(&self, s: &PlanStory, reqs: &BTreeMap<&str, &Value>) -> Vec<String> {
        let fits = |id: &str, r: &Value| {
            let by_check = r["status"] == "covered" && keys(&r["stories"]).contains(&s.jira_key);
            let again = |o: &&PlanStory| {
                let same = |t: &String| same_text(t, field(r, "text"));
                o.id != s.id && live(&o.status) && o.from.get(id).is_some_and(same)
            };
            s.status == "created" && (by_check || self.stories.iter().any(|o| again(&o)))
        };
        let changed = s
            .from
            .iter()
            .filter(|(id, text)| match reqs.get(id.as_str()) {
                Some(r) => !same_text(text, field(r, "text")) && !fits(id, r),
                None => true,
            });
        changed.map(|(id, _)| id.clone()).collect()
    }

    /// The same for a test.
    fn outdated_test(&self, t: &PlanTest, reqs: &BTreeMap<&str, &Value>) -> Vec<String> {
        let story = |id: &String| t.stories.iter().find_map(|s| self.story(s)?.from.get(id));
        let changed = t.reqs.iter().filter(|id| {
            let text = t.from.get(*id).or_else(|| story(id));
            match (reqs.get(id.as_str()), text) {
                (Some(r), Some(text)) => !same_text(text, field(r, "text")),
                (None, _) => true,
                _ => false,
            }
        });
        changed.cloned().collect()
    }

    /// The tests of the smoke test: for each story the most important positive one, and what the
    /// user put in or took out.
    fn smoke_tests(&self) -> HashSet<String> {
        let its = self
            .tests
            .iter()
            .filter(|t| t.kind == "story" && self.wanted(t));
        let its: Vec<&PlanTest> = its.collect();
        let mut best: HashMap<&str, &PlanTest> = HashMap::new();
        let rank = |t: &PlanTest| (t.test.test_type == "negative", !t.smoke, rank(t));
        for t in &its {
            let story = t.stories.first().map_or("", |s| s.as_str());
            let b = best.entry(story).or_insert(t);
            if rank(t) < rank(b) {
                *b = t;
            }
        }
        let best: HashSet<&str> = best.values().map(|t| t.id.as_str()).collect();
        let on = its
            .iter()
            .filter(|t| t.smoke_by_hand.unwrap_or(best.contains(t.id.as_str())));
        on.map(|t| t.id.clone()).collect()
    }

    fn id(&mut self, letter: char) -> String {
        self.last += 1;
        format!("{letter}{}", self.last)
    }
    pub(crate) fn story(&self, id: &str) -> Option<&PlanStory> {
        self.stories.iter().find(|s| s.id == id)
    }
    fn test(&self, id: &str) -> Option<&PlanTest> {
        self.tests.iter().find(|t| t.id == id)
    }
    /// The Jira key behind a story of the plan or a key; None: not in Jira yet.
    fn key_of(&self, story: &str) -> Option<String> {
        match self.story(story) {
            Some(s) => (!s.jira_key.is_empty()).then(|| s.jira_key.clone()),
            None => story.contains('-').then(|| story.to_string()),
        }
    }
    /// Whether a test can still be made: its story (for end-to-end: two of them) is not rejected.
    pub(crate) fn wanted(&self, t: &PlanTest) -> bool {
        let there = |s: &&String| self.story(s).map_or(s.contains('-'), |x| live(&x.status));
        let n = t.stories.iter().filter(there).count();
        live(&t.status) && n >= if t.kind == "e2e" { 2 } else { 1 }
    }
    /// The epic with this key or name; a new one when there is none.
    fn epic_for(&mut self, said: &str, existing: &[Issue]) -> String {
        let said = said.trim();
        if said.is_empty() {
            return String::new();
        }
        let low = said.to_lowercase();
        let in_jira = existing
            .iter()
            .find(|e| is_named(&e.key, said) || e.summary.trim().to_lowercase() == low);
        let (name, key) = match in_jira {
            Some(e) => (e.summary.trim().to_string(), e.key.clone()),
            None => (clip(said, 80), String::new()),
        };
        let same = self.epics.iter().find(|e| {
            (!key.is_empty() && e.key == key) || e.name.to_lowercase() == name.to_lowercase()
        });
        if let Some(e) = same {
            return e.id.clone();
        }
        let id = self.id('e');
        self.epics.push(PlanEpic {
            id: id.clone(),
            name,
            existing: !key.is_empty(),
            key,
        });
        id
    }
    /// The stories and tests made from requirement `id`, for the Excel file.
    pub(crate) fn of_requirement(&self, id: &str) -> String {
        let of = |reqs: &[String]| reqs.iter().any(|r| r == id);
        let named = |key: &str, name: &str| {
            if key.is_empty() {
                name.to_string()
            } else {
                format!("{key} {name}")
            }
        };
        let stories = self
            .stories
            .iter()
            .filter(|s| live(&s.status) && of(&s.reqs));
        let tests = self.tests.iter().filter(|t| self.wanted(t) && of(&t.reqs));
        let mut out: Vec<String> = stories.map(|s| named(&s.jira_key, &s.summary)).collect();
        out.extend(tests.map(|t| named(&t.jira_key, &t.test.title)));
        out.join("\n")
    }
    /// The stories and tests as rows of the Excel file, without what was rejected.
    pub(crate) fn rows(&self, doc: &str, out: &mut PlanRows) {
        use crate::traceability::{text, Cell};
        let status = |s: &str| match s {
            "approved" => "Approved",
            "created" => "In Jira",
            _ => "To review",
        };
        let key = |k: &str| {
            if k.is_empty() {
                text("")
            } else {
                Cell::Key(k.to_string())
            }
        };
        for s in self.stories.iter().filter(|s| live(&s.status)) {
            let epic = self.epics.iter().find(|e| e.id == s.epic);
            let criteria = s.criteria.iter().enumerate();
            let criteria = criteria.map(|(i, c)| format!("{}. {}", i + 1, c.text));
            out.stories.push(vec![
                text(doc),
                text(status(&s.status)),
                key(&s.jira_key),
                text(epic.map(|e| e.name.as_str()).unwrap_or_default()),
                text(&s.summary),
                text(&s.user_story),
                text(s.reqs.join(", ")),
                text(criteria.collect::<Vec<_>>().join("\n")),
                text(s.questions.join("\n")),
            ]);
        }
        for t in self.tests.iter().filter(|t| self.wanted(t)) {
            let stories = t.stories.iter().map(|id| match self.story(id) {
                Some(s) if s.jira_key.is_empty() => s.summary.clone(),
                Some(s) => s.jira_key.clone(),
                None => id.clone(),
            });
            let steps = t.test.steps.iter().enumerate().map(|(i, s)| {
                let data = if s.data.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", s.data)
                };
                format!("{}. {}{data} → {}", i + 1, s.action, s.expected)
            });
            let sets = self.sets.iter().filter(|x| x.on && x.tests.contains(&t.id));
            out.tests.push(vec![
                text(doc),
                text(status(&t.status)),
                key(&t.jira_key),
                text(if t.kind == "e2e" {
                    "End-to-end"
                } else {
                    "Story"
                }),
                text(&t.test.title),
                text(stories.collect::<Vec<_>>().join(", ")),
                text(t.reqs.join(", ")),
                text(&t.test.test_type),
                text(&t.technique),
                text(&t.test.priority),
                text(if t.smoke { "Yes" } else { "" }),
                text(&t.test.preconditions),
                text(steps.collect::<Vec<_>>().join("\n")),
                text(sets.map(|x| x.name.as_str()).collect::<Vec<_>>().join(", ")),
            ]);
        }
    }
    /// Drop epics no story uses any more (those in Jira too: they are only named here).
    fn tidy(&mut self) {
        let used: HashSet<String> = self.stories.iter().map(|s| s.epic.clone()).collect();
        self.epics.retain(|e| used.contains(&e.id));
        let known: HashSet<String> = self.tests.iter().flat_map(|t| t.stories.clone()).collect();
        self.known.retain(|k, _| known.contains(k));
    }
}

/// 0 is the most important.
fn rank(t: &PlanTest) -> u8 {
    match t.test.priority.to_lowercase().as_str() {
        "highest" => 0,
        "high" => 1,
        "medium" => 2,
        _ => 3,
    }
}

/// What requirements say now, to notice later changes.
fn texts_of(ids: &[String], reqs: &BTreeMap<&str, &Value>) -> BTreeMap<String, String> {
    let text = |id: &String| {
        Some((
            id.clone(),
            field(reqs.get(id.as_str())?, "text").to_string(),
        ))
    };
    ids.iter().filter_map(text).collect()
}

fn plan_key(project: &str, doc: &str) -> String {
    format!("specplan:{project}:{doc}")
}

/// The requirements an answer means by `said`: "3.1.4", "Requirement 3.1.4", "REQ-040 (approval)",
/// and several in one text: "3.1.4, REQ-040", "3.1.1 - 3.1.4".
fn requirements_named<'a>(ids: &[&'a str], said: &str) -> Vec<&'a str> {
    let place = |t: &str| ids.iter().position(|id| id.eq_ignore_ascii_case(t.trim()));
    if let Some(i) = place(said) {
        return vec![ids[i]];
    }
    // from one to another, in the order of the document
    for dash in ["–", "—", "..", " to ", " - ", "-"] {
        for (i, _) in said.match_indices(dash) {
            let ends = (place(&said[..i]), place(&said[i + dash.len()..]));
            if let (Some(from), Some(to)) = ends {
                return ids.get(from..=to).unwrap_or_default().to_vec();
            }
        }
    }
    let s = said.to_uppercase();
    let mut found: Vec<(usize, &str)> = vec![];
    for id in ids {
        let up = id.to_uppercase();
        let whole = |(i, m): &(usize, &str)| {
            let mut next = s[i + m.len()..].chars();
            let more = match next.next() {
                Some(c) if c.is_alphanumeric() => true,
                // "3.1.4" in "3.1.4.2"; a full stop ends a sentence
                Some('.' | '-' | '_') => next.next().is_some_and(char::is_alphanumeric),
                _ => false,
            };
            let before = s[..*i].chars().last();
            !more && !before.is_some_and(|c| c.is_alphanumeric() || ".-_".contains(c))
        };
        if let Some((i, _)) = s.match_indices(&up).find(whole) {
            found.push((i, id));
        }
    }
    found.sort();
    found.into_iter().map(|f| f.1).collect()
}

/// The numbers in "2", "AC2", "1, 3"; of a sentence such as "2: locked after 5 attempts" the first.
pub(crate) fn numbers(said: &str) -> Vec<usize> {
    let all: Vec<usize> = said
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect();
    let words = said.split(|c: char| !c.is_alphabetic());
    let words = words.filter(|w| !w.is_empty()).count();
    if words > all.len().max(1) {
        return all.into_iter().take(1).collect();
    }
    all
}

/// The stories of a question an answer means by `said`, in the order it names them.
fn stories_named<'a>(names: &[&'a str], said: &str) -> Vec<&'a str> {
    let up = said.to_uppercase();
    let mut found: Vec<(usize, &str)> = names
        .iter()
        .filter(|n| is_named(n, said))
        .map(|n| (up.find(&n.to_uppercase()).unwrap_or(0), *n))
        .collect();
    found.sort();
    found.into_iter().map(|f| f.1).collect()
}

pub(crate) fn or(text: &str, default: &str) -> String {
    match text.trim() {
        "" => default.into(),
        t => t.into(),
    }
}

fn field<'a>(r: &'a Value, f: &str) -> &'a str {
    r[f].as_str().unwrap_or("")
}

/// The requirements of a document that count: not ignored, and really requirements.
fn counted(doc: &Value) -> impl Iterator<Item = &Value> {
    let all = doc["requirements"].as_array().into_iter().flatten();
    all.filter(|r| r["ignored"] != true && r["status"] != "not_requirement")
}

fn keys(v: &Value) -> Vec<String> {
    let all = v.as_array().into_iter().flatten();
    all.filter_map(|x| x.as_str().or(x["key"].as_str()))
        .map(String::from)
        .collect()
}

/// A request about several entries, as every step makes them.
pub(crate) struct Question<'a> {
    pub project: &'a str,
    pub system: &'a str,
    pub head: &'a str,
    /// Ask again even when the same question was answered before
    pub fresh: bool,
    pub learned: &'a Learned,
    pub tracker: &'a Tracker,
}

/// A story to write tests for: of the plan, or one in Jira that has no test yet.
struct Subject {
    id: String,
    title: String,
    text: String,
    /// id, text and requirements of each criterion
    criteria: Vec<PlanCriterion>,
}

impl Analyzer {
    pub fn spec_plan(&self, project: &str, doc: &str) -> Result<Plan> {
        let v = self.store.get_setting(&plan_key(project, doc))?;
        Ok(match v {
            Some(v) => serde_json::from_value(v)?,
            None => Plan::default(),
        })
    }

    /// Change the plan from what it is now, in one step: a change of the user is never lost to a
    /// running job.
    pub(crate) fn change_plan<R>(
        &self,
        project: &str,
        doc: &str,
        f: impl FnOnce(&mut Plan) -> Result<R>,
    ) -> Result<R> {
        let mut out = None;
        self.store.change_setting(&plan_key(project, doc), |old| {
            let mut p: Plan = match old {
                Some(v) => serde_json::from_value(v)?,
                None => Plan::default(),
            };
            out = Some(f(&mut p)?);
            p.tidy();
            Ok(json!(p))
        })?;
        out.ok_or_else(|| anyhow!("the plan was not saved"))
    }

    pub(crate) fn spec_doc(&self, project: &str, doc: &str) -> Result<Value> {
        let docs = self.spec_docs(project)?;
        let d = docs.into_iter().find(|d| d["id"] == doc);
        d.ok_or_else(|| anyhow!("no document {doc}"))
    }

    fn step_done(&self, project: &str, doc: &str, step: &str, notes: Vec<String>) -> Result<()> {
        self.change_plan(project, doc, |p| {
            let at = crate::dates::stamp_exact();
            p.steps.insert(step.into(), StepRun { at, notes });
            Ok(())
        })
    }

    /// Cancelled, or over the token budget: what is saved stays.
    pub(crate) fn go_on(&self, t: &Tracker) -> Result<()> {
        if t.cancelled() {
            return Err(Cancelled.into());
        }
        if t.over_budget() {
            bail!(BudgetReached(self.s.ai_token_budget));
        }
        Ok(())
    }

    /// Run steps of the process for a document (see [`STEPS`]). `only`: write these stories, or
    /// the tests of these stories, again. Returns the note to show.
    pub async fn run_spec_plan(
        &self,
        project: &str,
        doc: &str,
        steps: &[String],
        only: &[String],
        tracker: &Tracker,
    ) -> Result<String> {
        let found = self.spec_doc(project, doc)?;
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        let mut said: Vec<String> = vec![];
        let wants = |s: &str| steps.iter().any(|x| x == s);
        // which requirements need a story is only known after the check
        let unchecked = counted(&found).any(|r| r["status"] == "unchecked");
        let check = wants("stories") && only.is_empty() && unchecked;
        for step in STEPS
            .iter()
            .filter(|s| wants(s) || (check && **s == "check"))
        {
            said.extend(match *step {
                "check" => {
                    let d = self
                        .check_spec(project, doc, !wants("check"), tracker)
                        .await?;
                    keys(&d["check_notes"])
                }
                "stories" => self.plan_stories(project, doc, only, tracker).await?,
                "tests" => self.plan_tests(project, doc, only, tracker).await?,
                "e2e" => self.plan_journeys(project, doc, tracker).await?,
                _ => {
                    tracker.stage(Stage::Group);
                    self.plan_groups(project, doc)?
                }
            });
            self.go_on(tracker)?;
        }
        self.remember_pace(tracker);
        let p = self.spec_plan(project, doc)?;
        let count = |kind: &str| {
            let its = p.tests.iter().filter(|t| t.kind == kind);
            its.filter(|t| p.wanted(t)).count()
        };
        let stories = p.stories.iter().filter(|s| live(&s.status)).count();
        let mut note = format!(
            "{}, {} and {} in the plan.",
            several(stories, "story", "stories"),
            several(count("story"), "test", "tests"),
            several(count("e2e"), "end-to-end test", "end-to-end tests")
        );
        for s in said {
            note.push_str(&format!("\n{s}"));
        }
        Ok(note)
    }

    /// Ask about entries, a few per request, and save each answer as it comes (`keep`). Returns
    /// how many entries have no answer, and why.
    pub(crate) async fn ask_entries<T, V>(
        &self,
        q: &Question<'_>,
        entries: Vec<(String, String)>,
        per_call: usize,
        split: fn(T) -> Vec<(String, V)>,
        keep: impl Fn(usize, V) -> Result<()>,
    ) -> Result<(usize, Option<anyhow::Error>)>
    where
        T: DeserializeOwned + JsonSchema,
        V: Serialize + DeserializeOwned,
    {
        let calls: Vec<(usize, Vec<(String, String)>)> = entries
            .chunks(per_call)
            .enumerate()
            .map(|(i, c)| (i * per_call, c.to_vec()))
            .collect();
        q.tracker.set_total(calls.len());
        let mut answers = stream::iter(calls)
            .map(|(from, entries)| async move {
                let n = entries.len();
                let stop = || q.tracker.cancelled() || q.tracker.over_budget();
                let mut found: BTreeMap<usize, V> = BTreeMap::new();
                if stop() {
                    return (from, n, found, None);
                }
                let ask = Entries {
                    ai: self.ai.as_ref(),
                    system: q.system,
                    head: q.head,
                    entries,
                    learned: q.learned,
                    stop: &stop,
                };
                let input = ask.whole();
                let fp = self.fingerprint(
                    Work::of(&T::schema_name()),
                    &format!("{PLAN_VERSION}{}", q.system),
                    &input,
                );
                let item = format!("specplan:{}", &fp[..16]);
                let saved = (!q.fresh)
                    .then(|| {
                        self.store
                            .cached_result(q.project, &item, &fp)
                            .ok()
                            .flatten()
                    })
                    .flatten();
                if let Some(v) = saved.and_then(|v| serde_json::from_value(v).ok()) {
                    q.tracker.batch_done(1, 0);
                    return (from, n, v, None);
                }
                let r = tokio::select! {
                    r = ask.each(false, split) => r,
                    _ = wait_cancelled(q.tracker) => return (from, n, found, None),
                };
                found.extend(r.found);
                if found.len() == n {
                    let _ = self
                        .store
                        .put_cached_result(q.project, &item, &fp, &json!(found));
                }
                let none = usize::from(found.is_empty());
                q.tracker.batch_done(1 - none, none);
                (from, n, found, r.error)
            })
            .buffer_unordered(self.s.ai_concurrency.max(1));
        let (mut missing, mut why) = (0, None);
        while let Some((from, n, found, e)) = answers.next().await {
            missing += n - found.len();
            why = why.or(e);
            for (i, v) in found {
                keep(from + i, v)?;
            }
        }
        Ok((missing, why))
    }

    /// Step 2: group the requirements no story describes into stories, and write each story.
    async fn plan_stories(
        &self,
        project: &str,
        doc_id: &str,
        only: &[String],
        tracker: &Tracker,
    ) -> Result<Vec<String>> {
        let doc = self.spec_doc(project, doc_id)?;
        let mut notes = vec![];
        let reqs = requirement_map(&doc);
        if only.is_empty() {
            notes = self.group_requirements(project, &doc, tracker).await?;
            self.go_on(tracker)?;
        } else {
            // requirements that are gone are not written about again
            self.change_plan(project, doc_id, |p| {
                for s in p.stories.iter_mut().filter(|s| only.contains(&s.id)) {
                    if s.status != "created" && s.reqs.iter().any(|r| reqs.contains_key(r.as_str()))
                    {
                        s.reqs.retain(|r| reqs.contains_key(r.as_str()));
                    }
                }
                Ok(())
            })?;
        }
        tracker.stage(Stage::PlanStories);
        let plan = self.spec_plan(project, doc_id)?;
        let write: Vec<&PlanStory> = plan
            .stories
            .iter()
            .filter(|s| match only.is_empty() {
                true => s.status == "planned",
                false => only.contains(&s.id) && s.status != "created",
            })
            .collect();
        if write.is_empty() {
            self.step_done(project, doc_id, "stories", notes.clone())?;
            return Ok(notes);
        }
        let stories = Self::project_stories(self.fetch_all(project).await?.all());
        let examples: Vec<String> = stories
            .iter()
            .filter(|s| !s.acceptance_criteria.trim().is_empty() || s.description.len() > 80)
            .take(3)
            .map(|s| format!("- {}\n{}", s.summary, clip(&s.description, 500)))
            .collect();
        let mut head = format!(
            "Project {project}. Specification: {}\n",
            field(&doc, "name")
        );
        if !examples.is_empty() {
            head.push_str(&format!(
                "\nEXAMPLES OF THE PROJECT'S STORIES (for the style only)\n{}\n",
                examples.join("\n")
            ));
        }
        head.push_str("\nSTORIES TO WRITE\n");
        let entry = |(i, s): (usize, &&PlanStory)| {
            let name = format!("S{}", i + 1);
            let mut t = format!("=== {name}: {}\nRequirements:", s.title);
            for id in &s.reqs {
                if let Some(r) = reqs.get(id.as_str()) {
                    t.push_str(&requirement_lines(r));
                }
            }
            (name, t)
        };
        let entries: Vec<(String, String)> = write.iter().enumerate().map(entry).collect();
        let mut system = format!("{WRITE_SYSTEM}{}", language_rule(&self.s.output_language));
        let told: String = entries.iter().map(|e| e.1.as_str()).collect();
        system.push_str(&self.knowledge(project).text_for(&told));
        let q = Question {
            project,
            system: &system,
            head: &head,
            fresh: !only.is_empty(),
            learned: &Learned::default(),
            tracker,
        };
        let split = |r: StoryTexts| {
            let named = |s: StoryText| (s.story.clone(), s);
            r.stories.into_iter().map(named).collect::<Vec<_>>()
        };
        let keep = |i: usize, t: StoryText| -> Result<()> {
            self.change_plan(project, doc_id, |p| {
                write_story(p, &write[i].id, t, &reqs, !only.is_empty());
                Ok(())
            })
        };
        let n = entries.len();
        let (missing, why) = self
            .ask_entries(&q, entries, WRITE_PER_CALL, split, keep)
            .await?;
        self.go_on(tracker)?;
        if missing == n {
            return Err(no_answers("stories", n, why));
        }
        notes.extend(left_out(
            missing,
            "story was not written",
            "stories were not written",
            why,
        ));
        // what a reviewer should look at
        let written: HashSet<&str> = write.iter().map(|s| s.id.as_str()).collect();
        let now = self.spec_plan(project, doc_id)?;
        let mut checks: HashMap<String, Vec<String>> = HashMap::new();
        for s in now
            .stories
            .iter()
            .filter(|s| written.contains(s.id.as_str()))
        {
            if s.status == "draft" {
                let found = self.check_draft(&story_draft(s), &s.reqs, &stories).await;
                checks.insert(s.id.clone(), found);
            }
        }
        self.change_plan(project, doc_id, |p| {
            for s in &mut p.stories {
                if let Some(c) = checks.remove(&s.id) {
                    s.checks = c;
                }
            }
            Ok(())
        })?;
        self.step_done(project, doc_id, "stories", notes.clone())?;
        Ok(notes)
    }

    /// Which requirements belong in one story. Requirements that are in a story of the plan
    /// already, also a rejected one, stay there.
    async fn group_requirements(
        &self,
        project: &str,
        doc: &Value,
        tracker: &Tracker,
    ) -> Result<Vec<String>> {
        let doc_id = field(doc, "id");
        let plan = self.spec_plan(project, doc_id)?;
        let texts = requirement_map(doc);
        let mut planned: HashSet<&str> = HashSet::new();
        for s in &plan.stories {
            // what a story in Jira was made from but says something else now: the difference is new
            let old = match s.status.as_str() {
                "created" => plan.outdated(s, &texts),
                _ => vec![],
            };
            let stay = s.reqs.iter().filter(|r| !old.contains(r));
            planned.extend(stay.map(String::as_str));
        }
        let mut elsewhere = 0;
        let open: Vec<&Value> = counted(doc)
            .filter(|r| r["status"] != "covered" && !planned.contains(field(r, "id")))
            .filter(|r| {
                // one that was drafted under Missing stories is not written twice
                let there = r["gap"].as_str().and_then(|g| self.gap(project, g).ok());
                let drafted = there.is_some_and(|g| g["status"] == "drafted");
                elsewhere += usize::from(drafted);
                !drafted
            })
            .collect();
        let mut notes = vec![];
        if elsewhere > 0 {
            notes.push(if elsewhere == 1 {
                "1 requirement already has a draft among the missing stories, so it is not planned again.".into()
            } else {
                format!("{elsewhere} requirements already have a draft among the missing stories, so they are not planned again.")
            });
        }
        if open.is_empty() {
            return Ok(notes);
        }
        tracker.stage(Stage::PlanGroup);
        let epics = self.epics_of(project).await;
        let mut head = format!("Project {project}. Specification: {}\n", field(doc, "name"));
        if !epics.is_empty() {
            head.push_str("\nEXISTING EPICS\n");
            for e in epics.iter().take(60) {
                head.push_str(&format!("- {} {}\n", e.key, clip(&e.summary, 100)));
            }
        }
        let system = format!("{PLAN_SYSTEM}{}", language_rule(&self.s.output_language));
        let calls: Vec<Vec<&Value>> = open.chunks(REQS_PER_CALL).map(<[_]>::to_vec).collect();
        tracker.set_total(calls.len());
        let (learned, stop) = (Learned::default(), || {
            tracker.cancelled() || tracker.over_budget()
        });
        let (mut why, mut placed) = (None, HashSet::<String>::new());
        for call in calls {
            let mut answered = false;
            // what an answer leaves out is asked for again, as long as that brings something
            let mut before = usize::MAX;
            for _ in 0..5 {
                let left: Vec<&Value> = call
                    .iter()
                    .filter(|r| !placed.contains(field(r, "id")))
                    .copied()
                    .collect();
                if left.is_empty() || left.len() == before || stop() {
                    break;
                }
                before = left.len();
                let so_far = self.spec_plan(project, doc_id)?;
                let mut head = head.clone();
                let open = so_far.stories.iter().filter(|s| s.status == "planned");
                let open: Vec<String> = open.map(|s| format!("- {}", s.title)).collect();
                if !open.is_empty() {
                    head.push_str(&format!(
                        "\nSTORIES PLANNED SO FAR (for a requirement that belongs to one of them, \
                         repeat its title exactly)\n{}\n",
                        open.join("\n")
                    ));
                }
                head.push_str("\nREQUIREMENTS");
                let ask = Entries {
                    ai: self.ai.as_ref(),
                    system: &system,
                    head: &head,
                    entries: left.iter().map(|r| requirement_entry(r)).collect(),
                    learned: &learned,
                    stop: &stop,
                };
                let input = ask.whole();
                let fp = self.fingerprint(Work::Drafts, &format!("{PLAN_VERSION}{system}"), &input);
                let item = format!("specplan:{}", &fp[..16]);
                let saved = self.store.cached_result(project, &item, &fp).ok().flatten();
                let ideas: Vec<StoryIdea> = match saved.and_then(|v| serde_json::from_value(v).ok())
                {
                    Some(v) => v,
                    None => {
                        let r = tokio::select! {
                            r = ask.together::<StoryPlan>() => r,
                            _ = wait_cancelled(tracker) => return Err(Cancelled.into()),
                        };
                        let ideas: Vec<StoryIdea> =
                            r.answers.into_iter().flat_map(|a| a.stories).collect();
                        if r.failed == 0 {
                            let _ =
                                self.store
                                    .put_cached_result(project, &item, &fp, &json!(ideas));
                        }
                        why = why.or(r.error);
                        ideas
                    }
                };
                answered |= !ideas.is_empty();
                let ids: Vec<&str> = left.iter().map(|r| field(r, "id")).collect();
                self.change_plan(project, doc_id, |p| {
                    for idea in ideas {
                        add_story(p, &idea, &ids, &epics, &mut placed);
                    }
                    Ok(())
                })?;
            }
            // what the AI answered about but still leaves out is a story of its own
            let left = call.iter().filter(|r| !placed.contains(field(r, "id")));
            let own: Vec<StoryIdea> = left
                .filter(|_| answered && why.is_none() && !stop())
                .map(|r| StoryIdea {
                    title: field(r, "text").trim_end_matches(['.', ';', ':']).into(),
                    requirements: vec![field(r, "id").into()],
                    epic: String::new(),
                })
                .collect();
            let ids: Vec<&str> = call.iter().map(|r| field(r, "id")).collect();
            self.change_plan(project, doc_id, |p| {
                for idea in &own {
                    add_story(p, idea, &ids, &epics, &mut placed);
                }
                Ok(())
            })?;
            tracker.batch_done(usize::from(answered), usize::from(!answered));
        }
        self.go_on(tracker)?;
        if placed.is_empty() {
            return Err(no_answers("requirements", open.len(), why));
        }
        let missing = open.len() - placed.len();
        notes.extend(left_out(
            missing,
            "requirement was not put into a story",
            "requirements were not put into a story",
            why,
        ));
        Ok(notes)
    }

    /// The stories tests are written for: those of the plan, and those in Jira that describe a
    /// requirement of the document but have no test.
    async fn subjects(&self, doc: &Value, plan: &Plan) -> Result<Vec<Subject>> {
        let mut out: Vec<Subject> = plan
            .stories
            .iter()
            .filter(|s| live(&s.status) && !s.criteria.is_empty())
            .map(|s| Subject {
                id: s.id.clone(),
                title: s.summary.clone(),
                text: format!("{}\n{}", s.user_story, s.description),
                criteria: s.criteria.clone(),
            })
            .collect();
        let made: HashSet<&str> = plan.stories.iter().map(|s| s.jira_key.as_str()).collect();
        let mut untested: BTreeMap<String, Vec<PlanCriterion>> = BTreeMap::new();
        for r in counted(doc) {
            if r["status"] == "covered" && keys(&r["tests"]).is_empty() {
                let id = field(r, "id").to_string();
                for k in keys(&r["stories"]).iter().take(1) {
                    if !made.contains(k.as_str()) {
                        untested.entry(k.clone()).or_default().push(PlanCriterion {
                            id: id.clone(),
                            text: field(r, "text").to_string(),
                            reqs: vec![id.clone()],
                        });
                    }
                }
            }
        }
        if untested.is_empty() {
            return Ok(out);
        }
        let list = untested.keys().cloned().collect::<Vec<_>>();
        let jql = format!("key in ({}) ORDER BY key", list.join(", "));
        for i in self.jira.search(&jql, list.len()).await? {
            if let Some(criteria) = untested.remove(&i.key) {
                out.push(Subject {
                    text: clip(
                        &format!("{}\n{}", i.description, i.acceptance_criteria),
                        2500,
                    ),
                    id: i.key,
                    title: i.summary,
                    criteria,
                });
            }
        }
        Ok(out)
    }

    /// Step 3: tests for every criterion that has none. What a first answer leaves unchecked is
    /// asked for once more.
    async fn plan_tests(
        &self,
        project: &str,
        doc_id: &str,
        only: &[String],
        tracker: &Tracker,
    ) -> Result<Vec<String>> {
        tracker.stage(Stage::PlanTests);
        let doc = self.spec_doc(project, doc_id)?;
        let plan = self.spec_plan(project, doc_id)?;
        let reqs = requirement_map(&doc);
        if !only.is_empty() {
            // written again: the ones the user has not touched go, and those about an old text
            self.change_plan(project, doc_id, |p| {
                let old = |t: &PlanTest| !p.outdated_test(t, &reqs).is_empty();
                let old: HashSet<String> = p
                    .tests
                    .iter()
                    .filter(|t| old(t))
                    .map(|t| t.id.clone())
                    .collect();
                p.tests.retain(|t| {
                    t.kind == "e2e"
                        || t.status == "created"
                        || !t.stories.iter().any(|s| only.contains(s))
                        || (!old.contains(&t.id) && (t.edited || t.status != "draft"))
                });
                Ok(())
            })?;
        }
        let mut subjects = self.subjects(&doc, &plan).await?;
        subjects.retain(|s| only.is_empty() || only.contains(&s.id));
        let names: BTreeMap<String, String> = subjects
            .iter()
            .filter(|s| s.id.contains('-'))
            .map(|s| (s.id.clone(), s.title.clone()))
            .collect();
        let mut system = format!(
            "{TESTS_SYSTEM}{}{}",
            self.house_style().await,
            language_rule(&self.s.output_language)
        );
        let told: String = subjects.iter().map(|s| s.title.as_str()).collect();
        system.push_str(&self.knowledge(project).text_for(&told));
        let head = format!(
            "Project {project}. Specification: {}\n\nSTORIES",
            field(&doc, "name")
        );
        let learned = Learned::default();
        let (mut asked, mut missing, mut why) = (0, 0, None);
        for round in 0..2 {
            let now = self.spec_plan(project, doc_id)?;
            let open: Vec<(&Subject, Vec<usize>)> = subjects
                .iter()
                .map(|s| (s, unchecked(&now, s)))
                .filter(|(_, o)| !o.is_empty())
                .collect();
            // the second round only completes stories that got tests in the first
            let has_tests = |s: &Subject| now.tests.iter().any(|t| t.stories.contains(&s.id));
            let open: Vec<_> = open
                .into_iter()
                .filter(|(s, _)| round == 0 || has_tests(s))
                .collect();
            if open.is_empty() {
                break;
            }
            let entry = |(i, (s, open)): (usize, &(&Subject, Vec<usize>))| {
                let name = format!("S{}", i + 1);
                let mut t = format!("=== {name}: {}\n{}\nAcceptance criteria:", s.title, s.text);
                for (n, c) in s.criteria.iter().enumerate() {
                    t.push_str(&format!("\n{}. {}", n + 1, c.text));
                }
                let has: Vec<&str> = now
                    .tests
                    .iter()
                    .filter(|t| t.kind == "story" && t.stories.contains(&s.id))
                    .map(|t| t.test.title.as_str())
                    .collect();
                if !has.is_empty() {
                    t.push_str(&format!("\nIt has these tests:\n- {}", has.join("\n- ")));
                }
                if open.len() < s.criteria.len() {
                    let n: Vec<String> = open.iter().map(|n| (n + 1).to_string()).collect();
                    t.push_str(&format!(
                        "\nWrite only tests for criteria {}.",
                        n.join(", ")
                    ));
                }
                (name, t)
            };
            let entries: Vec<(String, String)> = open.iter().enumerate().map(entry).collect();
            let q = Question {
                project,
                system: &system,
                head: &head,
                fresh: !only.is_empty(),
                learned: &learned,
                tracker,
            };
            let split = |r: TestDesign| {
                let with = r.stories.into_iter().filter(|s| !s.tests.is_empty());
                with.map(|s| (s.story, s.tests)).collect::<Vec<_>>()
            };
            let keep = |i: usize, tests: Vec<DesignedTest>| -> Result<()> {
                self.change_plan(project, doc_id, |p| {
                    let (s, _) = open[i];
                    if let Some(n) = names.get(&s.id) {
                        p.known.insert(s.id.clone(), n.clone());
                    }
                    for t in tests {
                        add_story_test(p, s, t, &reqs);
                    }
                    Ok(())
                })
            };
            let n = entries.len();
            let (m, e) = self
                .ask_entries(&q, entries, TESTS_PER_CALL, split, keep)
                .await?;
            self.go_on(tracker)?;
            if round == 0 {
                (asked, missing, why) = (n, m, e);
            }
        }
        if asked > 0 && missing == asked {
            return Err(no_answers("stories", asked, why));
        }
        let mut notes: Vec<String> =
            left_out(missing, "story has no tests", "stories have no tests", why);
        if let Err(e) = self.mark_similar(project, doc_id).await {
            tracing::warn!("the planned tests were not compared with Jira's: {e:#}");
            notes.push(format!("Not compared with the tests in Jira: {e:#}"));
        }
        self.step_done(project, doc_id, "tests", notes.clone())?;
        Ok(notes)
    }

    /// Point out planned tests that look like a test Jira already has.
    async fn mark_similar(&self, project: &str, doc_id: &str) -> Result<()> {
        let plan = self.spec_plan(project, doc_id)?;
        let mine: Vec<&PlanTest> = plan.tests.iter().filter(|t| t.status == "draft").collect();
        let tests = self.fetch_all(project).await?.tests;
        if mine.is_empty() || tests.is_empty() {
            return Ok(());
        }
        let mut texts: Vec<String> = mine
            .iter()
            .map(|t| format!("{}\n{}", t.test.title, t.test.scenario))
            .collect();
        texts.extend(tests.iter().map(|t| format!("{}\n", t.summary)));
        let v = self.vectors(&texts).await;
        let at = if v.embedded() {
            self.sim_thresholds().1
        } else {
            0.75
        };
        let mut found: HashMap<String, Similar> = HashMap::new();
        for (i, t) in mine.iter().enumerate() {
            let best = (0..tests.len())
                .map(|j| (j, v.sim(i, mine.len() + j)))
                .filter(|(_, sim)| *sim >= at)
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((j, _)) = best {
                let (key, summary) = (tests[j].key.clone(), tests[j].summary.clone());
                found.insert(t.id.clone(), Similar { key, summary });
            }
        }
        self.change_plan(project, doc_id, |p| {
            for t in p.tests.iter_mut().filter(|t| t.status == "draft") {
                t.similar = found.remove(&t.id);
            }
            Ok(())
        })
    }

    /// Step 4: tests that go through several stories. The ones the user has not touched are
    /// written new each time, as the stories may have changed.
    async fn plan_journeys(
        &self,
        project: &str,
        doc_id: &str,
        tracker: &Tracker,
    ) -> Result<Vec<String>> {
        tracker.stage(Stage::PlanJourneys);
        let doc = self.spec_doc(project, doc_id)?;
        let plan = self.spec_plan(project, doc_id)?;
        // the stories of the plan by epic, and those in Jira the document's requirements are in
        let mut mine: Vec<&PlanStory> = plan.stories.iter().filter(|s| live(&s.status)).collect();
        mine.sort_by_key(|s| plan.epics.iter().position(|e| e.id == s.epic));
        let made: HashSet<&str> = mine.iter().map(|s| s.jira_key.as_str()).collect();
        let theirs: BTreeSet<String> = counted(&doc)
            .flat_map(|r| keys(&r["stories"]))
            .filter(|k| !made.contains(k.as_str()))
            .collect();
        // name in the question, id in the plan, title, text
        let mut stories: Vec<(String, String, String, String)> = vec![];
        for (i, s) in mine.iter().enumerate() {
            let mut text = s.user_story.clone();
            for c in &s.criteria {
                text.push_str(&format!("\n- {}", clip(&c.text, 220)));
            }
            stories.push((format!("S{}", i + 1), s.id.clone(), s.summary.clone(), text));
        }
        if !theirs.is_empty() {
            let list: Vec<String> = theirs.into_iter().collect();
            let jql = format!("key in ({}) ORDER BY key", list.join(", "));
            for i in self.jira.search(&jql, list.len()).await? {
                let text = clip(
                    &format!("{}\n{}", i.description, i.acceptance_criteria),
                    700,
                );
                stories.push((i.key.clone(), i.key, i.summary, text));
            }
        }
        if stories.len() < 2 {
            let notes = vec!["No end-to-end tests: they need at least two stories.".to_string()];
            self.step_done(project, doc_id, "e2e", notes.clone())?;
            return Ok(notes);
        }
        let mut system = format!(
            "{JOURNEY_SYSTEM}{}{}",
            self.house_style().await,
            language_rule(&self.s.output_language)
        );
        let told: String = stories.iter().map(|s| s.2.as_str()).collect();
        system.push_str(&self.knowledge(project).text_for(&told));
        let head = format!(
            "Project {project}. Specification: {}\n\nSTORIES",
            field(&doc, "name")
        );
        let calls: Vec<_> = stories.chunks(JOURNEY_STORIES).collect();
        tracker.set_total(calls.len());
        let stop = || tracker.cancelled() || tracker.over_budget();
        let (learned, mut found, mut failed, mut why) =
            (Learned::default(), Vec::<Journey>::new(), 0, None);
        for call in calls {
            if stop() {
                break;
            }
            let ask = Entries {
                ai: self.ai.as_ref(),
                system: &system,
                head: &head,
                entries: call
                    .iter()
                    .map(|(n, _, title, text)| (n.clone(), format!("=== {n}: {title}\n{text}")))
                    .collect(),
                learned: &learned,
                stop: &stop,
            };
            let input = ask.whole();
            let fp = self.fingerprint(Work::Drafts, &format!("{PLAN_VERSION}{system}"), &input);
            let item = format!("specplan:{}", &fp[..16]);
            let saved = self.store.cached_result(project, &item, &fp).ok().flatten();
            if let Some(v) = saved.and_then(|v| serde_json::from_value::<Vec<Journey>>(v).ok()) {
                found.extend(v);
                tracker.batch_done(1, 0);
                continue;
            }
            let r = tokio::select! {
                r = ask.together::<Journeys>() => r,
                _ = wait_cancelled(tracker) => return Err(Cancelled.into()),
            };
            let new: Vec<Journey> = r.answers.into_iter().flat_map(|a| a.journeys).collect();
            if r.failed == 0 {
                let _ = self
                    .store
                    .put_cached_result(project, &item, &fp, &json!(new));
            }
            failed += r.failed;
            why = why.or(r.error);
            tracker.batch_done(1, 0);
            found.extend(new);
        }
        self.go_on(tracker)?;
        if found.is_empty() && failed > 0 {
            return Err(no_answers("stories", failed, why));
        }
        let mut notes: Vec<String> = left_out(
            failed,
            "story is in no end-to-end test",
            "stories are in no end-to-end test",
            why,
        );
        let added = self.change_plan(project, doc_id, |p| {
            p.tests
                .retain(|t| t.kind != "e2e" || t.edited || t.status != "draft");
            let names: Vec<&str> = stories.iter().map(|s| s.0.as_str()).collect();
            let mut n = 0;
            for j in found {
                let mut ids: Vec<String> = vec![];
                for name in j
                    .stories
                    .iter()
                    .flat_map(|said| stories_named(&names, said))
                {
                    let id = stories.iter().find(|s| s.0 == name).map(|s| s.1.clone());
                    ids.extend(id.filter(|id| !ids.contains(id)));
                }
                let title = clip(j.title.trim(), 200);
                let again = p
                    .tests
                    .iter()
                    .any(|t| t.kind == "e2e" && t.test.title.trim().eq_ignore_ascii_case(&title));
                // through one story only it is not end-to-end
                let steps = steps_of(j.steps);
                if ids.len() < 2 || title.is_empty() || steps.is_empty() || again {
                    continue;
                }
                let mut reqs: Vec<String> = vec![];
                for id in &ids {
                    match p.story(id) {
                        Some(s) => reqs.extend(s.reqs.clone()),
                        None => {
                            let title = stories.iter().find(|s| &s.1 == id).map(|s| s.2.clone());
                            p.known.insert(id.clone(), title.unwrap_or_default());
                            let its = counted(&doc).filter(|r| keys(&r["stories"]).contains(id));
                            reqs.extend(its.map(|r| field(r, "id").to_string()));
                        }
                    }
                }
                reqs.dedup();
                let from = texts_of(&reqs, &requirement_map(&doc));
                let tid = p.id('t');
                p.tests.push(PlanTest {
                    id: tid,
                    kind: "e2e".into(),
                    stories: ids,
                    criteria: vec![],
                    reqs,
                    from,
                    technique: "use case".into(),
                    smoke: false,
                    smoke_by_hand: None,
                    goal: j.goal.trim().to_string(),
                    test: SuggestedTest {
                        title,
                        covers: String::new(),
                        scenario: j.goal.trim().to_string(),
                        criteria: vec![],
                        test_type: "functional".into(),
                        priority: or(&j.priority, "High"),
                        preconditions: j.preconditions.trim().to_string(),
                        steps,
                        labels: vec!["e2e".into()],
                        components: vec![],
                        assignee: None,
                        test_set: None,
                        also_covers: vec![],
                        cases: None,
                        source: None,
                    },
                    status: "draft".into(),
                    edited: false,
                    similar: None,
                    draft: None,
                    jira_key: String::new(),
                    warnings: vec![],
                    error: String::new(),
                });
                n += 1;
            }
            Ok(n)
        })?;
        if added == 0 && notes.is_empty() {
            notes.push("No user journey across several of these stories was found.".into());
        }
        self.step_done(project, doc_id, "e2e", notes.clone())?;
        Ok(notes)
    }

    /// Step 5: test sets by feature, for a smoke test, for the journeys and for regression. Names
    /// the user changed and sets already in Jira stay.
    fn plan_groups(&self, project: &str, doc_id: &str) -> Result<Vec<String>> {
        let doc = self.spec_doc(project, doc_id)?;
        let turkish = crate::analyzer::is_turkish(&self.s.output_language);
        self.change_plan(project, doc_id, |p| {
            regroup(p, &doc, turkish);
            Ok(())
        })?;
        self.step_done(project, doc_id, "groups", vec![])?;
        Ok(vec![])
    }

    /// The plan with what a reviewer needs next to it: how every requirement is covered, what is
    /// missing, and what would be created now.
    pub fn spec_plan_view(&self, project: &str, doc_id: &str) -> Result<Value> {
        let doc = self.spec_doc(project, doc_id)?;
        let p = self.spec_plan(project, doc_id)?;
        let mut v = json!(p);
        let rows = matrix(&doc, &p);
        let reqs = requirement_map(&doc);
        for s in v["stories"].as_array_mut().into_iter().flatten() {
            let st = p.story(field(s, "id")).cloned().unwrap_or_default();
            let tested: HashSet<&String> = p
                .tests
                .iter()
                .filter(|t| t.stories.contains(&st.id) && p.wanted(t))
                .flat_map(|t| &t.criteria)
                .collect();
            let open: Vec<&String> = st
                .criteria
                .iter()
                .map(|c| &c.id)
                .filter(|c| !tested.contains(c))
                .collect();
            s["untested"] = json!(open);
            s["changed"] = json!(p.outdated(&st, &reqs));
        }
        let smoke = p.smoke_tests();
        for t in v["tests"].as_array_mut().into_iter().flatten() {
            let mine = p.tests.iter().find(|x| t["id"] == x.id.as_str());
            t["wanted"] = json!(mine.is_some_and(|x| x.status == "rejected" || p.wanted(x)));
            t["changed"] = json!(mine.map(|x| p.outdated_test(x, &reqs)).unwrap_or_default());
            t["smoke"] = json!(mine.is_some_and(|x| smoke.contains(&x.id)));
        }
        let of_kind = |k: &str| {
            let its = p.tests.iter().filter(|t| t.kind == k);
            by_status(
                its.filter(|t| t.status == "rejected" || p.wanted(t))
                    .map(|t| t.status.as_str())
                    .collect(),
            )
        };
        let count = |f: &dyn Fn(&Value) -> bool| rows.iter().filter(|r| f(r)).count();
        v["counts"] = json!({
            "requirements": rows.len(),
            "unchecked": counted(&doc).filter(|r| r["status"] == "unchecked").count(),
            "with_story": count(&|r| r["stories"].as_array().is_some_and(|a| !a.is_empty())),
            "with_test": count(&|r| r["tests"].as_u64().unwrap_or(0) > 0),
            "with_e2e": count(&|r| r["e2e"].as_u64().unwrap_or(0) > 0),
            "stories": by_status(p.stories.iter().map(|s| s.status.as_str()).collect()),
            "tests": of_kind("story"),
            "e2e": of_kind("e2e"),
            "questions": p.stories.iter().filter(|s| live(&s.status)).map(|s| s.questions.len()).sum::<usize>(),
        });
        v["matrix"] = json!(rows);
        v["ready"] = json!(ready(&p, self.s.max_publish_per_run));
        v["ready_all"] = json!(ready(&p, usize::MAX));
        v["label"] = json!(STORY_LABEL);
        Ok(v)
    }

    /// Where a specification stands ([`crate::steps`]), with what the tests of each requirement
    /// show. `linked`: the tests of each story in Jira, as the last analysis found them.
    pub(crate) fn spec_way(
        &self,
        project: &str,
        doc: &Value,
        linked: &HashMap<String, Vec<String>>,
        results: &Results,
    ) -> Result<(Way, Vec<Value>)> {
        let p = self.spec_plan(project, field(doc, "id"))?;
        let reqs = requirement_map(doc);
        let result = |k: &str| {
            let l = results.last.get(k);
            json!({"key": k, "result": l.map(|l| &l.status), "execution": l.map(|l| &l.execution),
                   "waits": results.open.get(k)})
        };
        let mut c = SpecCounts::default();
        let mut rows = vec![];
        for r in counted(doc) {
            let id = field(r, "id");
            let of = |ids: &[String]| ids.iter().any(|q| q == id);
            let mut stories = keys(&r["stories"]);
            // made from it, also before the next check names them
            let mut made = p.made_from(id);
            made.retain(|k| !stories.contains(k));
            stories.append(&mut made);
            let mine: Vec<&PlanTest> = p
                .tests
                .iter()
                .filter(|t| p.wanted(t) && of(&t.reqs))
                .collect();
            let known = keys(&r["tests"]).into_iter();
            let known = known.chain(
                stories
                    .iter()
                    .filter_map(|s| linked.get(s))
                    .flatten()
                    .cloned(),
            );
            let known = known.chain(mine.iter().map(|t| t.jira_key.clone()));
            let in_jira: BTreeSet<String> = known.filter(|k| !k.is_empty()).collect();
            let mut tests: Vec<Value> = in_jira.iter().map(|k| result(k)).collect();
            let title = |k: &Value| {
                let t = mine.iter().find(|t| k["key"] == t.jira_key.as_str());
                t.map(|t| t.test.title.clone())
            };
            for t in &mut tests {
                t["title"] = json!(title(t));
            }
            tests.extend(
                mine.iter()
                    .filter(|t| t.jira_key.is_empty())
                    .map(|t| json!({"id": t.id, "title": t.test.title, "status": t.status})),
            );
            let planned: Vec<&PlanStory> = p
                .stories
                .iter()
                .filter(|s| of(&s.reqs) && live(&s.status) && s.jira_key.is_empty())
                .collect();
            // the tests of an earlier text say nothing about the text of now
            let old = mine
                .iter()
                .any(|t| p.outdated_test(t, &reqs).iter().any(|q| q == id));
            let checked = matches!(field(r, "status"), "covered" | "partial" | "missing");
            let as_of_now = checked && !old;
            let open = match field(r, "status") {
                "covered" => false,
                "partial" | "missing" => {
                    // one that was written and rejected is a decision; so is one drafted elsewhere
                    let known = p
                        .stories
                        .iter()
                        .any(|s| of(&s.reqs) && s.status == "rejected");
                    planned.is_empty() && r["gap"].is_null() && !known
                }
                _ => {
                    c.requirements += 1;
                    rows.push(requirement_row(r, &stories, &planned, tests, as_of_now));
                    continue;
                }
            };
            c.requirements += 1;
            c.checked += 1;
            c.without_story += usize::from(open);
            let told = !stories.is_empty() || !planned.is_empty();
            c.without_test += usize::from(told && tests.is_empty());
            rows.push(requirement_row(r, &stories, &planned, tests, as_of_now));
        }
        for s in &p.stories {
            c.stories += usize::from(live(&s.status) || s.status == "planned");
            c.stories_open += usize::from(matches!(s.status.as_str(), "draft" | "planned"));
            c.created += usize::from(s.status == "created");
            if live(&s.status) {
                c.outdated += usize::from(!p.outdated(s, &reqs).is_empty());
                c.questions += match s.status.as_str() {
                    "created" => 0,
                    _ => s.questions.len(),
                };
            }
        }
        for t in p.tests.iter().filter(|t| p.wanted(t)) {
            c.tests += 1;
            c.tests_open += usize::from(t.status == "draft");
            c.created += usize::from(t.status == "created");
            c.outdated += usize::from(!p.outdated_test(t, &reqs).is_empty());
        }
        let r = ready(&p, usize::MAX);
        c.ready = r.stories.len() + r.tests.len();
        Ok((of_spec(doc, &c, &rows, results), rows))
    }

    /// Approve, reject or reopen items of the plan. What is in Jira stays as it is.
    pub fn review_spec_plan(
        &self,
        project: &str,
        doc: &str,
        ids: &[String],
        status: &str,
    ) -> Result<()> {
        if !matches!(status, "draft" | "approved" | "rejected") {
            bail!("a review is draft, approved or rejected");
        }
        self.regrouped(project, doc, |p| {
            for s in p.stories.iter_mut().filter(|s| ids.contains(&s.id)) {
                if !matches!(s.status.as_str(), "created" | "planned") {
                    s.status = status.into();
                    s.error.clear();
                }
            }
            for t in p.tests.iter_mut().filter(|t| ids.contains(&t.id)) {
                if t.status != "created" {
                    t.status = status.into();
                    t.error.clear();
                }
            }
            Ok(())
        })
    }

    /// Change one item of the plan: a story, a test, an epic or a test set, by its id.
    pub fn edit_spec_plan(&self, project: &str, doc: &str, id: &str, b: &Value) -> Result<()> {
        if b["fits"] == true {
            return self.still_fits(project, doc, id);
        }
        self.regrouped(project, doc, |p| edit(p, id, b))
    }

    /// Change the plan; the test sets follow when they were made already.
    fn regrouped<R>(
        &self,
        project: &str,
        doc: &str,
        f: impl FnOnce(&mut Plan) -> Result<R>,
    ) -> Result<R> {
        let d = self.spec_doc(project, doc)?;
        let turkish = crate::analyzer::is_turkish(&self.s.output_language);
        self.change_plan(project, doc, |p| {
            let out = f(p)?;
            if p.steps.contains_key("groups") {
                regroup(p, &d, turkish);
            }
            Ok(out)
        })
    }

    /// The user looked at a story or test whose requirement changed: it is right as it is.
    fn still_fits(&self, project: &str, doc: &str, id: &str) -> Result<()> {
        let d = self.spec_doc(project, doc)?;
        let reqs = requirement_map(&d);
        let plan = self.spec_plan(project, doc)?;
        if let Some(s) = plan.story(id).filter(|s| !s.jira_key.is_empty()) {
            // the user's word counts more than a check that found it not described
            let ids = plan.outdated(s, &reqs);
            self.update_spec(project, doc, |d| {
                for r in d["requirements"].as_array_mut().into_iter().flatten() {
                    if r["how"] != "manual" && ids.iter().any(|i| r["id"] == *i) {
                        crate::specs::covered_by(r, &s.jira_key, &s.summary);
                    }
                }
            })?;
        }
        self.change_plan(project, doc, |p| {
            let there = |r: &String| reqs.contains_key(r.as_str());
            if let Some(s) = p.stories.iter_mut().find(|s| s.id == id) {
                s.reqs.retain(there);
                s.from = texts_of(&s.reqs, &reqs);
                return Ok(());
            }
            let t = p.tests.iter_mut().find(|t| t.id == id);
            let t = t.ok_or_else(|| anyhow!("no item {id}"))?;
            t.reqs.retain(there);
            t.from = texts_of(&t.reqs, &reqs);
            Ok(())
        })
    }

    /// Put a story made of picked requirements into the plan, to be written next. Returns its id.
    pub fn plan_picked(&self, project: &str, doc: &str, ids: &[String]) -> Result<String> {
        if ids.is_empty() || ids.len() > MOST_PICKED {
            bail!("pick 1-{MOST_PICKED} requirements");
        }
        let d = self.spec_doc(project, doc)?;
        let reqs = requirement_map(&d);
        if let Some(id) = ids.iter().find(|id| !reqs.contains_key(id.as_str())) {
            bail!("no requirement {id}");
        }
        self.change_plan(project, doc, |p| {
            let has = |s: &&PlanStory| s.reqs.iter().any(|r| ids.contains(r));
            // one that is planned only, or that was rejected, is made again from the picked ones
            for s in &mut p.stories {
                if s.status == "planned" {
                    s.reqs.retain(|r| !ids.contains(r));
                }
            }
            p.stories
                .retain(|s| s.status != "planned" || !s.reqs.is_empty());
            let written = |s: &&PlanStory| matches!(s.status.as_str(), "draft" | "approved");
            if let Some(s) = p.stories.iter().filter(written).find(has) {
                bail!(
                    "the story \"{}\" is already drafted from this requirement",
                    s.summary
                );
            }
            let first = field(reqs[ids[0].as_str()], "text").trim_end_matches(['.', ';', ':']);
            let story = PlanStory {
                id: p.id('s'),
                title: clip(first, 120),
                reqs: ids.to_vec(),
                status: "planned".into(),
                ..Default::default()
            };
            let id = story.id.clone();
            p.stories.push(story);
            Ok(id)
        })
    }

    /// How long the AI took per request, for the next estimate.
    pub(crate) fn remember_pace(&self, tracker: &Tracker) {
        let t = tracker.tokens();
        if t.requests >= 3 && t.ai_ms > 0 {
            let each = json!({"ms": t.ai_ms / t.requests});
            if let Err(e) = self.store.put_setting(PACE, &each) {
                tracing::warn!("the pace of the AI was not saved: {e:#}");
            }
        }
    }

    /// About how many AI requests the steps need, and how long they take: known only after a
    /// first run. How many stories the AI makes of the requirements is not known before.
    pub fn estimate_spec_plan(
        &self,
        project: &str,
        doc_id: &str,
        steps: &[String],
    ) -> Result<Value> {
        let doc = self.spec_doc(project, doc_id)?;
        let p = self.spec_plan(project, doc_id)?;
        let wants = |s: &str| steps.iter().any(|x| x == s);
        let calls = |n: usize, per: usize| n.div_ceil(per);
        let all = counted(&doc).count();
        let unchecked = counted(&doc).filter(|r| r["status"] == "unchecked").count();
        let check = match (wants("check"), wants("stories")) {
            (true, _) => calls(all, crate::specs::REQS_PER_CALL),
            (_, true) => calls(unchecked, crate::specs::REQS_PER_CALL),
            _ => 0,
        };
        let planned: HashSet<&String> = p.stories.iter().flat_map(|s| &s.reqs).collect();
        let open = counted(&doc)
            .filter(|r| r["status"] != "covered" && !planned.contains(&field(r, "id").to_string()));
        let open = open.count();
        let waiting = p.stories.iter().filter(|s| s.status == "planned").count();
        let done = p.stories.iter().filter(|s| live(&s.status)).count();
        // one story for one to four requirements
        let new = |per: usize| {
            if wants("stories") {
                waiting + open.div_ceil(per)
            } else {
                0
            }
        };
        let has_test = |s: &&PlanStory| p.tests.iter().any(|t| t.stories.contains(&s.id));
        let untested = p
            .stories
            .iter()
            .filter(|s| live(&s.status) && !has_test(s))
            .count();
        let total = |per: usize| {
            let mut n = check;
            if wants("stories") {
                n += calls(open, REQS_PER_CALL) + calls(new(per), WRITE_PER_CALL);
            }
            if wants("tests") {
                n += calls(new(per) + untested, TESTS_PER_CALL);
            }
            if wants("e2e") {
                n += calls(new(per) + done, JOURNEY_STORIES);
            }
            n
        };
        let (least, most) = (total(4), total(1));
        let pace = self.store.get_setting(PACE)?.and_then(|v| v["ms"].as_u64());
        let minutes = pace.map(|ms| {
            let at_once = self.s.ai_concurrency.max(1) as u64;
            let one = |n: usize| (n as u64 * ms / at_once).div_ceil(60_000);
            [one(least), one(most)]
        });
        Ok(json!({
            "requirements": all, "open": open, "requests": [least, most], "minutes": minutes,
            "token_budget": self.s.ai_token_budget,
        }))
    }

    /// Take a story (with its tests) or a test out of the plan. Its requirements are open again.
    pub fn drop_from_spec_plan(&self, project: &str, doc: &str, id: &str) -> Result<()> {
        self.regrouped(project, doc, |p| {
            let in_jira = p.story(id).is_some_and(|s| s.status == "created")
                || p.tests.iter().any(|t| t.id == id && t.status == "created");
            if in_jira {
                bail!("this is already in Jira");
            }
            let before = p.stories.len() + p.tests.len();
            p.stories.retain(|s| s.id != id);
            p.tests.retain(|t| {
                let its = t.kind == "story" && t.stories.iter().any(|s| s == id);
                t.id != id && (!its || t.status == "created")
            });
            for t in &mut p.tests {
                t.stories.retain(|s| s != id);
            }
            if p.stories.len() + p.tests.len() == before {
                bail!("no item {id}");
            }
            Ok(())
        })
    }

    /// Start again: only what is in Jira already stays in the plan.
    pub fn clear_spec_plan(&self, project: &str, doc: &str) -> Result<()> {
        self.spec_doc(project, doc)?;
        self.change_plan(project, doc, |p| {
            p.stories.retain(|s| s.status == "created");
            p.tests.retain(|t| t.status == "created");
            p.sets.retain(|s| !s.key.is_empty());
            p.steps.clear();
            Ok(())
        })
    }

    /// Step 6: create what is approved: epics, stories, tests with their links, test sets. Each
    /// thing is written down as soon as it exists, so a run that stops continues where it was.
    /// `all`: also more tests than the limit per run.
    pub async fn create_spec_plan(
        &self,
        project: &str,
        doc_id: &str,
        fix_version: Option<&str>,
        all: bool,
        tracker: &Tracker,
    ) -> Result<String> {
        let doc = self.spec_doc(project, doc_id)?;
        let _writing = self
            .store
            .begin_write(project, "creating stories and tests of a specification")?;
        tracker.stage(Stage::Create);
        let plan = self.spec_plan(project, doc_id)?;
        let most = if all {
            usize::MAX
        } else {
            self.s.max_publish_per_run
        };
        let todo = ready(&plan, most);
        if todo.epics.len() + todo.stories.len() + todo.tests.len() + todo.sets.len() == 0 {
            bail!("nothing is approved yet");
        }
        tracker
            .set_total(todo.epics.len() + todo.stories.len() + todo.tests.len() + todo.sets.len());
        if self.s.dry_run {
            let new = |id: &&String| {
                let set = plan.sets.iter().find(|s| &s.id == *id);
                set.is_some_and(|s| s.key.is_empty())
            };
            let sets = todo.sets.iter().filter(new).count();
            let made = [todo.epics.len(), todo.stories.len(), todo.tests.len(), sets];
            let more = match todo.sets.len() - sets {
                0 => String::new(),
                n => format!(
                    "\n{} would get more tests.",
                    several(n, "test set", "test sets")
                ),
            };
            return Ok(format!(
                "Dry run: would create {}. Nothing was changed in Jira.{more}",
                amounts(made)
            ));
        }
        let mut made = [0usize; 4];
        // test sets of an earlier run that got more tests
        let mut extended = 0;
        let mut failed: Vec<String> = vec![];
        let (mut row, mut waiting) = (0, 0);
        // epics
        let epic_type = match todo.epics.is_empty() {
            true => String::new(),
            false => self.epic_type(project).await,
        };
        for id in &todo.epics {
            self.go_on(tracker)?;
            let Some(e) = plan.epics.iter().find(|e| &e.id == id) else {
                continue;
            };
            let from = format!(
                "Stories from the specification \"{}\".",
                field(&doc, "name")
            );
            match self
                .jira
                .create_epic(project, &epic_type, &e.name, &from)
                .await
            {
                Ok(key) => {
                    made[0] += 1;
                    self.change_plan(project, doc_id, |p| {
                        if let Some(e) = p.epics.iter_mut().find(|e| &e.id == id) {
                            e.key = key;
                        }
                        Ok(())
                    })?;
                    tracker.batch_done(1, 0);
                }
                // its stories are created without it
                Err(e) => {
                    failed.push(format!("Epic: {e:#}"));
                    tracker.batch_done(0, 1);
                }
            }
        }
        // stories
        let ty = self.story_type(project).await;
        for id in &todo.stories {
            self.go_on(tracker)?;
            let p = self.spec_plan(project, doc_id)?;
            let Some(s) = p.story(id) else { continue };
            let under = p.epics.iter().find(|e| e.id == s.epic);
            let epic = under.map(|e| e.key.clone()).unwrap_or_default();
            let foot = story_foot(&doc, s);
            let made_it = self
                .create_story(project, &ty, &story_draft(s), &foot, STORY_LABEL, &epic)
                .await;
            match made_it {
                Ok((key, mut warnings)) => {
                    if let Some(e) = under.filter(|e| e.key.is_empty()) {
                        warnings.push(format!(
                            "Not put under the epic \"{}\": it was not created.",
                            e.name
                        ));
                    }
                    row = 0;
                    made[1] += 1;
                    self.change_plan(project, doc_id, |p| {
                        if let Some(s) = p.stories.iter_mut().find(|s| &s.id == id) {
                            s.status = "created".into();
                            s.jira_key = key.clone();
                            s.warnings = warnings;
                            s.error.clear();
                        }
                        Ok(())
                    })?;
                    self.requirements_covered(project, doc_id, &s.reqs, &key, &s.summary);
                    tracker.batch_done(1, 0);
                }
                Err(e) => {
                    row += 1;
                    let e = clip(&format!("{e:#}"), 500);
                    failed.push(format!("Story: {e}"));
                    self.change_plan(project, doc_id, |p| {
                        if let Some(s) = p.stories.iter_mut().find(|s| &s.id == id) {
                            s.error = e;
                        }
                        Ok(())
                    })?;
                    tracker.batch_done(0, 1);
                    if row >= FAILURES_IN_A_ROW {
                        bail!(
                            "Jira refused {row} stories in a row, so nothing more was created. {}",
                            failed[0]
                        );
                    }
                }
            }
        }
        // tests, a few at a time so the page shows how far it is
        let p = self.spec_plan(project, doc_id)?;
        let new: HashSet<&str> = p.stories.iter().map(|s| s.jira_key.as_str()).collect();
        // the test, and the Jira keys of its stories
        let (mut of_new, mut of_old) = (vec![], vec![]);
        for t in todo.tests.iter().filter_map(|id| p.test(id)) {
            let its = t
                .stories
                .iter()
                .filter(|s| p.story(s).is_none_or(|x| live(&x.status)));
            // a story that could not be created: its tests wait for it
            match its.map(|s| p.key_of(s)).collect::<Option<Vec<String>>>() {
                Some(at) if !at.is_empty() => match new.contains(at[0].as_str()) {
                    true => of_new.push((t, at)),
                    false => of_old.push((t, at)),
                },
                _ => {
                    waiting += 1;
                    tracker.batch_done(0, 1);
                }
            }
        }
        let choice = fix_version.unwrap_or(&self.s.test_fix_version).trim();
        // a story made just now has no fix version to copy
        let for_new = match choice {
            "story" | "story-next" => "",
            v => v,
        };
        for (tests, version) in [(of_new, for_new), (of_old, choice)] {
            for some in tests.chunks(5) {
                self.go_on(tracker)?;
                let mut rows: Vec<(i64, &str)> = vec![];
                for (t, at) in some {
                    let mut test = t.test.clone();
                    test.covers = at[0].clone();
                    test.also_covers = at[1..].to_vec();
                    rows.push((self.approved_draft(project, t.draft, &test)?, t.id.as_str()));
                }
                self.change_plan(project, doc_id, |p| {
                    for t in &mut p.tests {
                        let row = rows.iter().find(|r| r.1 == t.id);
                        t.draft = row.map(|r| r.0).or(t.draft);
                    }
                    Ok(())
                })?;
                // one that was added to Jira from the list of drafts meanwhile
                let mut ids: Vec<i64> = vec![];
                for (row, id) in &rows {
                    match self.store.get_draft(*row)? {
                        Some(d) if d.status == "published" => {
                            self.change_plan(project, doc_id, |p| {
                                for t in p.tests.iter_mut().filter(|t| t.id == *id) {
                                    t.status = "created".into();
                                    t.jira_key = d.jira_key.clone().unwrap_or_default();
                                }
                                Ok(())
                            })?;
                            tracker.batch_done(1, 0);
                        }
                        _ => ids.push(*row),
                    }
                }
                if ids.is_empty() {
                    continue;
                }
                let r = crate::publisher::publish_now(
                    project,
                    &self.s,
                    self.jira.as_ref(),
                    &self.store,
                    Some(&ids),
                    Some(version),
                )
                .await?;
                made[2] += r.created.len();
                tracker.batch_done(r.created.len(), r.failed.len());
                failed.extend(r.failed.iter().map(|f| format!("Test: {}", f.error)));
                self.change_plan(project, doc_id, |p| {
                    for t in &mut p.tests {
                        let is = |d: i64| t.draft == Some(d);
                        if let Some(c) = r.created.iter().find(|c| is(c.draft)) {
                            t.status = "created".into();
                            t.jira_key = c.jira_key.clone().unwrap_or_default();
                            t.warnings = c.warnings.clone();
                            t.error.clear();
                        } else if let Some(f) = r.failed.iter().find(|f| is(f.draft)) {
                            t.error = f.error.clone();
                        }
                    }
                    Ok(())
                })?;
                if r.created.is_empty() && r.failed.len() >= FAILURES_IN_A_ROW {
                    self.tests_known(project, doc_id)?;
                    bail!(
                        "Jira refused {} tests in a row, so nothing more was created. {}",
                        r.failed.len(),
                        r.failed[0].error
                    );
                }
            }
        }
        self.tests_known(project, doc_id)?;
        // test sets, with the tests that are in Jira by now
        for id in &todo.sets {
            self.go_on(tracker)?;
            let p = self.spec_plan(project, doc_id)?;
            let Some(set) = p.sets.iter().find(|s| &s.id == id) else {
                continue;
            };
            let join: Vec<String> = set
                .tests
                .iter()
                .filter_map(|t| p.tests.iter().find(|x| &x.id == t))
                .filter(|t| !t.jira_key.is_empty() && !set.added.contains(&t.jira_key))
                .map(|t| t.jira_key.clone())
                .collect();
            if join.is_empty() {
                tracker.batch_done(1, 0);
                continue;
            }
            let key = match set.key.is_empty() {
                true => {
                    let about =
                        format!("Tests from the specification \"{}\".", field(&doc, "name"));
                    self.create_test_set(project, &set.name, &about, &[]).await
                }
                false => Ok(set.key.clone()),
            };
            // the set is remembered before its tests join it: it is not made twice
            if let Ok(k) = &key {
                self.change_plan(project, doc_id, |p| {
                    if let Some(s) = p.sets.iter_mut().find(|s| &s.id == id) {
                        s.key = k.clone();
                    }
                    Ok(())
                })?;
            }
            let r = match key {
                Ok(k) => self.jira.change_test_set(&k, &join, &[]).await,
                Err(e) => Err(e),
            };
            tracker.batch_done(usize::from(r.is_ok()), usize::from(r.is_err()));
            match (&r, set.key.is_empty()) {
                (Ok(()), true) => made[3] += 1,
                (Ok(()), false) => extended += 1,
                _ => {}
            }
            self.change_plan(project, doc_id, |p| {
                if let Some(s) = p.sets.iter_mut().find(|s| &s.id == id) {
                    match &r {
                        Ok(()) => {
                            s.added.extend(join);
                            s.error.clear();
                        }
                        Err(e) => s.error = clip(&format!("{e:#}"), 500),
                    }
                }
                Ok(())
            })?;
            if let Err(e) = r {
                failed.push(format!("Test set: {e:#}"));
            }
        }
        if made.iter().sum::<usize>() + extended == 0 {
            if let Some(why) = failed.first() {
                bail!("nothing was created in Jira. {why}");
            }
        }
        let mut note = format!("Created in Jira: {}.", amounts(made));
        if extended > 0 {
            let sets = several(extended, "test set", "test sets");
            note.push_str(&format!("\n{sets} got more tests."));
        }
        if !failed.is_empty() {
            note.push_str(&format!(
                "\nNot created: {}. Create again to retry.",
                failed.len()
            ));
            note.push_str(&format!("\nReason: {}", failed[0]));
        }
        if waiting > 0 {
            let waits = several(waiting, "test waits", "tests wait");
            note.push_str(&format!("\n{waits} for a story that was not created."));
        }
        let left = ready(&self.spec_plan(project, doc_id)?, usize::MAX)
            .tests
            .len();
        if left > 0 && failed.is_empty() {
            let more = several(left, "more approved test is", "more approved tests are");
            let them = if left == 1 { "it" } else { "them" };
            note.push_str(&format!("\n{more} pending: create again to add {them}."));
        }
        Ok(note)
    }

    /// The row of a planned test in the table of drafts, approved: the publisher takes it from
    /// there. One that is in Jira already is left as it is.
    fn approved_draft(&self, project: &str, row: Option<i64>, t: &SuggestedTest) -> Result<i64> {
        let same = |d: &Draft| d.test.covers == t.covers && d.test.title == t.title;
        let mut found = row.map(|r| self.store.get_draft(r)).transpose()?.flatten();
        found = found.filter(|d| d.project == project && same(d));
        let id = match found {
            Some(d) if d.status == "published" => return Ok(d.id),
            Some(d) => d.id,
            None => match self.store.add_draft(project, t)? {
                Some(id) => id,
                None => {
                    // the same title for the same story is there already, from an analysis
                    let all = self.store.list_drafts(project, None)?;
                    let d = all.into_iter().find(|d| same(d));
                    let d = d.ok_or_else(|| anyhow!("the test \"{}\" was not saved", t.title))?;
                    if d.status == "published" {
                        return Ok(d.id);
                    }
                    d.id
                }
            },
        };
        self.store.update_test(id, t)?;
        self.store
            .set_status(id, "approved", None, Some("from a specification"))?;
        Ok(id)
    }

    /// Requirements a new story describes: shown at once, before the next check.
    fn requirements_covered(
        &self,
        project: &str,
        doc: &str,
        ids: &[String],
        key: &str,
        summary: &str,
    ) {
        let r = self.update_spec(project, doc, |d| {
            for r in d["requirements"].as_array_mut().into_iter().flatten() {
                if ids.iter().any(|i| r["id"] == i.as_str()) {
                    crate::specs::covered_by(r, key, summary);
                }
            }
        });
        if let Err(e) = r {
            tracing::warn!("specification not updated after creating {key}: {e:#}");
        }
    }

    /// The tests that are in Jira by now, on the requirements they check.
    fn tests_known(&self, project: &str, doc: &str) -> Result<()> {
        let p = self.spec_plan(project, doc)?;
        self.update_spec(project, doc, |d| {
            for r in d["requirements"].as_array_mut().into_iter().flatten() {
                let mut all = keys(&r["tests"]);
                let its = p.tests.iter().filter(|t| !t.jira_key.is_empty());
                for t in its.filter(|t| t.reqs.iter().any(|q| r["id"] == q.as_str())) {
                    if !all.contains(&t.jira_key) {
                        all.push(t.jira_key.clone());
                    }
                }
                if !all.is_empty() {
                    r["tests"] = json!(all);
                }
            }
        })?;
        Ok(())
    }
}

/// "1 test", "2 tests"
fn several(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "1 epic, 5 stories, 18 tests and 6 test sets", without what there is none of.
fn amounts(of: [usize; 4]) -> String {
    let names = [
        ("epic", "epics"),
        ("story", "stories"),
        ("test", "tests"),
        ("test set", "test sets"),
    ];
    let mut out: Vec<String> = of
        .iter()
        .zip(names)
        .filter(|(n, _)| **n > 0)
        .map(|(n, (one, many))| several(*n, one, many))
        .collect();
    match (out.pop(), out.is_empty()) {
        (Some(last), false) => format!("{} and {last}", out.join(", ")),
        (Some(last), true) => last,
        (None, _) => "nothing".into(),
    }
}

/// What creating now would create, by id.
#[derive(Debug, Default, Serialize)]
pub struct Ready {
    pub epics: Vec<String>,
    pub stories: Vec<String>,
    pub tests: Vec<String>,
    pub sets: Vec<String>,
    /// Approved tests over the limit per run
    pub later: usize,
    /// Approved tests whose story is not approved
    pub waiting: usize,
}

pub(crate) fn ready(p: &Plan, most: usize) -> Ready {
    let mut out = Ready::default();
    for s in p.stories.iter().filter(|s| s.status == "approved") {
        out.stories.push(s.id.clone());
        let epic = p.epics.iter().find(|e| e.id == s.epic && e.key.is_empty());
        if let Some(e) = epic.filter(|e| !out.epics.contains(&e.id)) {
            out.epics.push(e.id.clone());
        }
    }
    // every story of a test must be there: a test is linked once, when it is created
    let there = |s: &String| match p.story(s) {
        Some(x) => matches!(x.status.as_str(), "approved" | "created" | "rejected"),
        None => true,
    };
    for t in p
        .tests
        .iter()
        .filter(|t| t.status == "approved" && p.wanted(t))
    {
        if !t.stories.iter().all(there) {
            out.waiting += 1;
        } else if out.tests.len() >= most {
            out.later += 1;
        } else {
            out.tests.push(t.id.clone());
        }
    }
    for s in p.sets.iter().filter(|s| s.on) {
        let new = |id: &String| {
            let t = p.tests.iter().find(|t| &t.id == id);
            t.is_some_and(|t| {
                out.tests.contains(id) || (!t.jira_key.is_empty() && !s.added.contains(&t.jira_key))
            })
        };
        if s.tests.iter().any(new) {
            out.sets.push(s.id.clone());
        }
    }
    out
}

fn requirement_map(doc: &Value) -> BTreeMap<&str, &Value> {
    let all = doc["requirements"].as_array().into_iter().flatten();
    all.map(|r| (field(r, "id"), r)).collect()
}

/// A requirement in the question which story it belongs to, by its id.
fn requirement_entry(r: &Value) -> (String, String) {
    let id = field(r, "id");
    let mut t = format!("=== {id}");
    if !field(r, "section").is_empty() {
        t.push_str(&format!(" (section: {})", field(r, "section")));
    }
    t.push_str(&format!("\n{}", field(r, "text")));
    let parts = keys(&r["stories"]);
    if !parts.is_empty() {
        t.push_str(&format!(
            "\nPartly described by {}. Not described yet: {}",
            parts.join(", "),
            field(r, "missing")
        ));
    }
    (id.to_string(), t)
}

/// Put a story into the plan with those of its requirements (`ids`: the ones asked about) that
/// are in no other; one with a title the plan has already gets them too.
fn add_story(
    p: &mut Plan,
    idea: &StoryIdea,
    ids: &[&str],
    epics: &[Issue],
    placed: &mut HashSet<String>,
) {
    let named = idea.requirements.iter();
    let mut mine: Vec<String> = named
        .flat_map(|said| requirements_named(ids, said))
        .filter(|id| placed.insert(id.to_string()))
        .map(String::from)
        .collect();
    if mine.is_empty() {
        return;
    }
    mine.sort_by_key(|m| ids.iter().position(|i| i == m));
    let title = clip(or(&idea.title, &mine[0]).trim(), 120);
    let same = |s: &&mut PlanStory| {
        s.status == "planned" && s.title.trim().eq_ignore_ascii_case(title.trim())
    };
    if let Some(s) = p.stories.iter_mut().find(same) {
        s.reqs.extend(mine);
        return;
    }
    let (id, epic) = (p.id('s'), p.epic_for(&idea.epic, epics));
    p.stories.push(PlanStory {
        id,
        title,
        reqs: mine,
        epic,
        status: "planned".into(),
        ..Default::default()
    });
}

/// A requirement in a question about a story.
fn requirement_lines(r: &Value) -> String {
    let mut t = format!("\n- {}: {}", field(r, "id"), field(r, "text"));
    let parts = keys(&r["stories"]);
    if !parts.is_empty() && r["status"] == "partial" {
        t.push_str(&format!(
            "\n  {} describes part of it. Write only what is missing: {}",
            parts.join(", "),
            field(r, "missing")
        ));
    }
    t
}

pub(crate) fn no_answers(
    what: &'static str,
    of: usize,
    why: Option<anyhow::Error>,
) -> anyhow::Error {
    let why = why.map(|e| format!("{e:#}"));
    let why = why.unwrap_or_else(|| "The answers of the AI could not be read.".into());
    NoAnswers { what, of, why }.into()
}

/// The note about entries without an answer, with the reason in a line of its own.
pub(crate) fn left_out(n: usize, one: &str, many: &str, why: Option<anyhow::Error>) -> Vec<String> {
    if n == 0 {
        return vec![];
    }
    let mut out = vec![format!(
        "{}. Run the step again to add what is missing.",
        several(n, one, many)
    )];
    out.extend(why.map(|e| format!("Reason: {e:#}")));
    out
}

/// Put the text of a story into the plan. `again`: it was asked to be written again, over what
/// the user changed.
fn write_story(p: &mut Plan, id: &str, t: StoryText, reqs: &BTreeMap<&str, &Value>, again: bool) {
    let mut last = p.last;
    let Some(s) = p.stories.iter_mut().find(|s| s.id == id) else {
        return;
    };
    // the user was faster
    if s.status == "created" || (s.status != "planned" && !again) {
        return;
    }
    let ids: Vec<&str> = s.reqs.iter().map(String::as_str).collect();
    let mut criteria = vec![];
    for c in t.acceptance_criteria {
        let text = c.text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let mut from: Vec<String> = vec![];
        for id in c
            .requirements
            .iter()
            .flat_map(|r| requirements_named(&ids, r))
        {
            if !from.iter().any(|f| f == id) {
                from.push(id.to_string());
            }
        }
        if from.is_empty() && ids.len() == 1 {
            from.push(ids[0].to_string());
        }
        last += 1;
        criteria.push(PlanCriterion {
            id: format!("c{last}"),
            text,
            reqs: from,
        });
    }
    s.from = texts_of(&s.reqs, reqs);
    s.summary = clip(or(&t.summary, &s.title).trim(), 250);
    s.user_story = t.user_story.trim().to_string();
    s.description = t.description.trim().to_string();
    s.criteria = criteria;
    let questions = t.open_questions.iter().map(|q| q.trim().to_string());
    s.questions = questions.filter(|q| !q.is_empty()).collect();
    s.checks.clear();
    s.status = "draft".into();
    s.edited = false;
    p.last = last;
}

/// Places in the subject's criteria that no test of the plan checks.
fn unchecked(p: &Plan, s: &Subject) -> Vec<usize> {
    let tested: HashSet<&String> = p
        .tests
        .iter()
        .filter(|t| t.kind == "story" && t.stories.contains(&s.id) && live(&t.status))
        .flat_map(|t| &t.criteria)
        .collect();
    (0..s.criteria.len())
        .filter(|i| !tested.contains(&s.criteria[*i].id))
        .collect()
}

fn add_story_test(p: &mut Plan, s: &Subject, t: DesignedTest, all: &BTreeMap<&str, &Value>) {
    let title = clip(t.title.trim(), 200);
    let same = |x: &PlanTest| {
        x.stories.contains(&s.id) && x.test.title.trim().eq_ignore_ascii_case(&title)
    };
    let steps = steps_of(t.steps);
    if title.is_empty() || steps.is_empty() || p.tests.iter().any(same) {
        return;
    }
    let mut criteria: Vec<&PlanCriterion> = t
        .criteria
        .iter()
        .flat_map(|c| numbers(c))
        .filter_map(|n| s.criteria.get(n.checked_sub(1)?))
        .collect();
    if criteria.is_empty() && s.criteria.len() == 1 {
        criteria.push(&s.criteria[0]);
    }
    let mut reqs: Vec<String> = criteria.iter().flat_map(|c| c.reqs.clone()).collect();
    reqs.sort();
    reqs.dedup();
    let scenario: Vec<&str> = criteria.iter().map(|c| c.text.as_str()).collect();
    let mut ids: Vec<String> = criteria.iter().map(|c| c.id.clone()).collect();
    ids.dedup();
    let test = SuggestedTest {
        title,
        covers: String::new(),
        scenario: clip(&scenario.join(" / "), 500),
        criteria: vec![],
        test_type: or(&t.test_type, "functional").to_lowercase(),
        priority: or(&t.priority, "Medium"),
        preconditions: t.preconditions.trim().to_string(),
        steps,
        labels: vec![],
        components: vec![],
        assignee: None,
        test_set: None,
        also_covers: vec![],
        cases: None,
        source: None,
    };
    let id = p.id('t');
    p.tests.push(PlanTest {
        id,
        kind: "story".into(),
        stories: vec![s.id.clone()],
        criteria: ids,
        from: texts_of(&reqs, all),
        reqs,
        technique: t.technique.trim().to_lowercase(),
        smoke: t.smoke,
        smoke_by_hand: None,
        goal: String::new(),
        test,
        status: "draft".into(),
        edited: false,
        similar: None,
        draft: None,
        jira_key: String::new(),
        warnings: vec![],
        error: String::new(),
    });
}

/// The test sets of the plan, from its tests.
fn regroup(p: &mut Plan, doc: &Value, turkish: bool) {
    let doc_name = field(doc, "name");
    let name = doc_name
        .rsplit_once('.')
        .filter(|(_, ext)| ext.len() <= 5 && !ext.contains(' '))
        .map_or(doc_name, |(n, _)| n)
        .trim();
    let name = clip(name, 80);
    let say = |en: &'static str, tr: &'static str| if turkish { tr } else { en };
    let section: HashMap<&str, &str> = counted(doc)
        .map(|r| (field(r, "id"), field(r, "section")))
        .collect();
    // where a test belongs: the epic of its story, else the part of the document
    let feature = |t: &PlanTest| -> (String, String) {
        let story = t.stories.first().and_then(|s| p.story(s));
        let epic = story.and_then(|s| p.epics.iter().find(|e| e.id == s.epic));
        if let Some(e) = epic {
            return (e.id.clone(), e.name.clone());
        }
        let from = t.reqs.first().and_then(|r| section.get(r.as_str()));
        match from.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(s) => (format!("section {s}"), s.to_string()),
            None => ("other".into(), say("Other", "Diğer").into()),
        }
    };
    let tests: Vec<&PlanTest> = p.tests.iter().filter(|t| p.wanted(t)).collect();
    let mut new: Vec<PlanSet> = vec![];
    let mut put = |id: String, kind: &str, name: String, tests: Vec<String>| {
        if !tests.is_empty() {
            new.push(PlanSet {
                id,
                kind: kind.into(),
                name,
                tests,
                on: true,
                ..Default::default()
            });
        }
    };
    let of_stories: Vec<&&PlanTest> = tests.iter().filter(|t| t.kind == "story").collect();
    let mut features: Vec<(String, String, Vec<String>)> = vec![];
    for t in &of_stories {
        let (id, title) = feature(t);
        match features.iter_mut().find(|f| f.0 == id) {
            Some(f) => f.2.push(t.id.clone()),
            None => features.push((id, title, vec![t.id.clone()])),
        }
    }
    for (id, title, tests) in features {
        let full = clip(&format!("{name}: {title}"), 200);
        put(format!("g-{id}"), "feature", full, tests);
    }
    let marked = p.smoke_tests();
    let smoke = of_stories.iter().filter(|t| marked.contains(&t.id));
    let smoke: Vec<String> = smoke.map(|t| t.id.clone()).collect();
    let e2e = tests.iter().filter(|t| t.kind == "e2e");
    let e2e: Vec<String> = e2e.map(|t| t.id.clone()).collect();
    let mut regression: Vec<String> = of_stories
        .iter()
        .filter(|t| rank(t) <= 1)
        .map(|t| t.id.clone())
        .collect();
    regression.extend(e2e.clone());
    put(
        "g-smoke".into(),
        "smoke",
        format!("{name}: {}", say("Smoke test", "Duman testi")),
        smoke,
    );
    put(
        "g-e2e".into(),
        "e2e",
        format!("{name}: {}", say("End-to-end", "Uçtan uca")),
        e2e,
    );
    put(
        "g-regression".into(),
        "regression",
        format!("{name}: {}", say("Regression", "Regresyon")),
        regression,
    );
    for old in std::mem::take(&mut p.sets) {
        match new.iter_mut().find(|s| s.id == old.id) {
            Some(s) => {
                if old.edited || !old.key.is_empty() {
                    s.name = old.name;
                }
                (s.on, s.edited, s.key, s.added) = (old.on, old.edited, old.key, old.added);
            }
            None if !old.key.is_empty() => new.push(old),
            None => {}
        }
    }
    p.sets = new;
}

/// Each requirement with the stories and the number of tests that cover it, in Jira or planned.
fn matrix(doc: &Value, p: &Plan) -> Vec<Value> {
    counted(doc)
        .map(|r| {
            let id = field(r, "id");
            let planned = p.stories.iter().filter(|s| {
                s.status != "rejected" && s.reqs.iter().any(|q| q == id) && s.jira_key.is_empty()
            });
            let mut stories = keys(&r["stories"]);
            stories.extend(planned.map(|s| s.id.clone()));
            let mine: Vec<&PlanTest> = p
                .tests
                .iter()
                .filter(|t| p.wanted(t) && t.reqs.iter().any(|q| q == id))
                .collect();
            let e2e = mine.iter().filter(|t| t.kind == "e2e").count();
            let made: HashSet<&str> = mine.iter().map(|t| t.jira_key.as_str()).collect();
            let in_jira = keys(&r["tests"]);
            let old = in_jira
                .iter()
                .filter(|k| !made.contains(k.as_str()))
                .count();
            json!({"id": id, "section": r["section"], "text": r["text"], "stories": stories,
                   "tests": old + mine.len() - e2e, "e2e": e2e})
        })
        .collect()
}

/// A requirement with its stories and tests, and what the tests show; `as_of_now`: it was checked
/// against the stories, and its tests were written for the text it has now.
fn requirement_row(
    r: &Value,
    stories: &[String],
    planned: &[&PlanStory],
    tests: Vec<Value>,
    as_of_now: bool,
) -> Value {
    let drafts = planned.iter().map(|s| match s.summary.is_empty() {
        true => &s.title,
        false => &s.summary,
    });
    json!({"id": r["id"], "section": r["section"], "text": r["text"], "status": r["status"],
           "gap": r["gap"], "stories": stories, "drafts": drafts.collect::<Vec<_>>(),
           "state": state_now(&tests, as_of_now), "tests": tests})
}

/// How many items are in each state.
fn by_status(list: Vec<&str>) -> BTreeMap<&str, usize> {
    let mut c = BTreeMap::new();
    for s in list {
        *c.entry(s).or_default() += 1;
    }
    c
}

fn story_draft(s: &PlanStory) -> StoryDraft {
    StoryDraft {
        summary: s.summary.clone(),
        user_story: s.user_story.clone(),
        description: s.description.clone(),
        acceptance_criteria: s
            .criteria
            .iter()
            .map(|c| Criterion {
                text: c.text.clone(),
                evidence: c.reqs.clone(),
            })
            .collect(),
        open_questions: s.questions.clone(),
        split: vec![],
    }
}

/// Where a story comes from, under its text in Jira.
fn story_foot(doc: &Value, s: &PlanStory) -> String {
    let reqs = requirement_map(doc);
    let lines: Vec<String> = s
        .reqs
        .iter()
        .filter_map(|id| reqs.get(id.as_str()))
        .map(|r| {
            let section = match field(r, "section") {
                "" => String::new(),
                s => format!(" ({s})"),
            };
            format!(
                "* {}{section}: {}",
                field(r, "id"),
                clip(field(r, "text"), 400)
            )
        })
        .collect();
    format!(
        "h3. Requirements\nThis story comes from the specification \"{}\":\n{}\n_Drafted with Jira Test Assistant from these requirements and reviewed before it was created._",
        field(doc, "name"),
        lines.join("\n")
    )
}

fn edit(p: &mut Plan, id: &str, b: &Value) -> Result<()> {
    let text = |f: &str| b[f].as_str().map(|t| t.trim().to_string());
    if let Some(e) = p.epics.iter_mut().find(|e| e.id == id) {
        let name = text("name").filter(|n| !n.is_empty());
        let name = name.ok_or_else(|| anyhow!("the epic needs a name"))?;
        if !e.key.is_empty() {
            bail!("this epic is already in Jira");
        }
        e.name = clip(&name, 200);
        return Ok(());
    }
    if let Some(s) = p.sets.iter_mut().find(|s| s.id == id) {
        if let Some(on) = b["on"].as_bool() {
            s.on = on;
        }
        if let Some(n) = text("name") {
            if n.is_empty() {
                bail!("the test set needs a name");
            }
            if !s.key.is_empty() {
                bail!("this test set is already in Jira");
            }
            (s.name, s.edited) = (clip(&n, 200), true);
        }
        return Ok(());
    }
    if let Some(i) = p.stories.iter().position(|s| s.id == id) {
        if p.stories[i].status == "created" {
            bail!("this story is already in Jira");
        }
        // the epic: one of the plan by id, or a name for a new one
        if let Some(e) = text("epic") {
            let there = p.epics.iter().any(|x| x.id == e);
            p.stories[i].epic = if there { e } else { p.epic_for(&e, &[]) };
        }
        let mut last = p.last;
        let s = &mut p.stories[i];
        if let Some(v) = text("summary") {
            if v.is_empty() {
                bail!("the story needs a summary");
            }
            (s.summary, s.edited) = (clip(&v, 250), true);
        }
        if let Some(v) = text("user_story") {
            (s.user_story, s.edited) = (v, true);
        }
        if let Some(v) = text("description") {
            (s.description, s.edited) = (v, true);
        }
        if let Some(a) = b["criteria"].as_array() {
            let mut out = vec![];
            for c in a {
                let t = field(c, "text").trim().to_string();
                if t.is_empty() {
                    continue;
                }
                let old = s.criteria.iter().find(|o| c["id"] == o.id.as_str());
                let reqs = match c["reqs"].is_array() {
                    true => keys(&c["reqs"]),
                    false => old.map(|o| o.reqs.clone()).unwrap_or_default(),
                };
                let id = match old {
                    Some(o) => o.id.clone(),
                    None => {
                        last += 1;
                        format!("c{last}")
                    }
                };
                let reqs = reqs.into_iter().filter(|r| s.reqs.contains(r)).collect();
                out.push(PlanCriterion { id, text: t, reqs });
            }
            (s.criteria, s.edited) = (out, true);
        }
        if let Some(a) = b["questions"].as_array() {
            let q = a.iter().filter_map(|q| q.as_str()).map(|q| q.trim());
            s.questions = q.filter(|q| !q.is_empty()).map(String::from).collect();
            s.edited = true;
        }
        if s.edited {
            s.checks.clear();
            s.error.clear();
        }
        p.last = last;
        return Ok(());
    }
    if let Some(t) = p.tests.iter_mut().find(|t| t.id == id) {
        if t.status == "created" {
            bail!("this test is already in Jira");
        }
        if let Some(smoke) = b["smoke"].as_bool() {
            t.smoke_by_hand = Some(smoke);
        }
        if b["test"].is_object() {
            let mut new = json!(t.test);
            for (k, v) in b["test"].as_object().into_iter().flatten() {
                new[k] = v.clone();
            }
            let new: SuggestedTest = serde_json::from_value(new)?;
            if new.title.trim().is_empty() {
                bail!("the test needs a title");
            }
            if new.steps.iter().all(|s| s.action.trim().is_empty()) {
                bail!("the test needs at least one step");
            }
            (t.test, t.edited, t.similar) = (new, true, None);
            t.error.clear();
        }
        return Ok(());
    }
    bail!("no item {id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_by_what_the_ai_calls_them() {
        let ids = ["3.1.1", "3.1.2", "3.1.4", "3.1.4.2", "REQ-040", "REQ-0401"];
        let n = |s: &str| requirements_named(&ids, s);
        assert_eq!(n("3.1.4"), ["3.1.4"]);
        assert_eq!(n("Requirement 3.1.4."), ["3.1.4"]);
        assert_eq!(n("3.1.4.2 (expiry)"), ["3.1.4.2"]);
        assert_eq!(n("req-040: approval"), ["REQ-040"]);
        assert_eq!(
            n("REQ-0401; 3.1.1 and 3.1.2"),
            ["REQ-0401", "3.1.1", "3.1.2"]
        );
        assert_eq!(n("3.1.1 - 3.1.4"), ["3.1.1", "3.1.2", "3.1.4"]);
        assert_eq!(n("3.1.2–3.1.4"), ["3.1.2", "3.1.4"]);
        assert!(n("3.1").is_empty() && n("3.1.44").is_empty() && n("").is_empty());
    }

    #[test]
    fn criteria_and_stories_by_what_the_ai_calls_them() {
        assert_eq!(numbers("2"), [2]);
        assert_eq!(numbers("AC1, AC3"), [1, 3]);
        assert_eq!(numbers("1; 2"), [1, 2]);
        assert_eq!(
            numbers("Criterion 2: the account is locked after 5 attempts"),
            [2]
        );
        assert!(numbers("all").is_empty());
        let names = ["S1", "S10", "SHOP-3"];
        assert_eq!(stories_named(&names, "S10"), ["S10"]);
        assert_eq!(stories_named(&names, "shop-3 → S1"), ["SHOP-3", "S1"]);
        assert!(stories_named(&names, "S2").is_empty());
    }
}
