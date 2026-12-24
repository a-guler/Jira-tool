//! Test drafts for requirements that no test of the project covers yet. The AI gets the
//! requirement, what the products provide of it, the delta and the tests of the products, and
//! writes tests for what is left to show in the project.
use std::collections::{BTreeSet, HashMap};

use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ask::{Entry, Numbered, Question};
use super::views::World;
use super::{is_whole, Followed, Item, MISSING, PARTIAL};
use crate::analyzer::{clip, Analyzer};
use crate::models::{Issue, SuggestedTest, TestStep};
use crate::progress::{Stage, Tracker};

pub const DELTA_TESTS_SYSTEM: &str = "You are a senior test engineer. A project uses products that \
have tests of their own, so the project only has to show what the products do not. For each numbered \
requirement of the project you get what the products provide of it, the delta (what the project adds \
or changes), tests of the products, and the tests the project has already. Write the tests that are \
missing for what the line \"Test:\" names.
- Test exactly that. Do not repeat what the products' tests show. Use them to learn how the function \
  is reached, what it is called and which data it takes: start from their preconditions and steps \
  where they fit, and change what the delta changes.
- Usually 1-3 tests for a delta and 2-6 for a whole requirement. For a limit, one test at the limit \
  and one just beyond it. For an interface or a format, one with valid and one with refused input. \
  For products that work together, one test across them. No two tests that check the same, and none \
  the project has already.
- title: what is checked, specific (max 120 characters). type: functional, negative, edge, \
  security, performance or regression. priority: Highest, High, Medium or Low, by the damage a \
  failure would do.
- preconditions: the state and data needed before step 1. steps: 3-10 concrete steps that bring the \
  system into the situation, do what is tested, and check what is seen and, where it matters, what \
  is stored or sent. Each has one action, its test data (exact values, empty when it needs none) and \
  an expected result a tester can observe.
Do not invent functions, limits, messages or roles. Where the requirement leaves something open, \
test what it states. A requirement that says nothing about how the system behaves, such as a \
training or a delivery date, gets no tests.
Answer for every requirement, by its number.";

/// Requirements in one request.
const PER_CALL: usize = 6;
/// Tests of the products shown for a requirement, and how many of them with their steps.
const SHOWN: usize = 8;
const WITH_STEPS: usize = 2;

const TYPES: [&str; 6] = [
    "functional",
    "negative",
    "edge",
    "security",
    "performance",
    "regression",
];
const PRIORITIES: [&str; 4] = ["Highest", "High", "Medium", "Low"];

// Every field is asked for, and the fixed values are named: a small model leaves out what it may,
// and writes on and on where any text will do.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DeltaTest {
    pub title: String,
    #[serde(rename = "type")]
    #[schemars(extend("enum" = TYPES))]
    pub test_type: String,
    #[schemars(extend("enum" = PRIORITIES))]
    pub priority: String,
    pub preconditions: String,
    #[schemars(length(min = 1))]
    pub steps: Vec<DeltaStep>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DeltaStep {
    pub action: String,
    /// The exact values to use; empty when the step needs none
    pub data: String,
    pub expected: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DeltaTestsFor {
    /// The number of the requirement
    pub requirement: u32,
    pub tests: Vec<DeltaTest>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DeltaTests {
    pub requirements: Vec<DeltaTestsFor>,
}

impl Numbered for DeltaTestsFor {
    type All = DeltaTests;
    fn each(all: DeltaTests) -> Vec<Self> {
        all.requirements
    }
    fn number(&mut self) -> &mut u32 {
        &mut self.requirement
    }
}

/// `word` as one of `known`, whatever its case.
fn one_of(word: &str, known: &[&str], or: &str) -> String {
    let is = |k: &&&str| k.eq_ignore_ascii_case(word.trim());
    known.iter().find(is).map_or(or, |k| *k).to_string()
}

impl DeltaTest {
    /// The draft for the story `covers`. None: it says too little to be a test.
    fn draft(self, covers: &str, scenario: &str) -> Option<SuggestedTest> {
        let steps = self.steps.into_iter().map(|s| TestStep {
            action: s.action.trim().to_string(),
            data: match s.data.trim() {
                d if ["n/a", "none", "-"].contains(&d.to_lowercase().as_str()) => String::new(),
                d => d.to_string(),
            },
            expected: s.expected.trim().to_string(),
        });
        let steps: Vec<TestStep> = steps.filter(|s| !s.action.is_empty()).collect();
        let title = clip(self.title.trim(), 200);
        (!title.is_empty() && !steps.is_empty()).then(|| SuggestedTest {
            title,
            covers: covers.to_string(),
            scenario: scenario.to_string(),
            test_type: one_of(&self.test_type, &TYPES, "functional"),
            priority: one_of(&self.priority, &PRIORITIES, "Medium"),
            preconditions: self.preconditions,
            steps,
            ..Default::default()
        })
    }
}

/// A requirement that tests are drafted for.
struct Wanted {
    /// The story the tests are linked with
    story: String,
    /// What is tested, as the draft says it
    scenario: String,
    entry: Entry,
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A test with its steps, as the AI sees it.
fn told(title: &str, steps: &[TestStep]) -> String {
    let mut out = clip(&flat(title), 200);
    for (n, s) in steps.iter().take(10).enumerate() {
        let data = match s.data.trim() {
            "" => String::new(),
            d => format!(" (data: {})", clip(&flat(d), 150)),
        };
        let (action, expected) = (flat(&s.action), flat(&s.expected));
        out.push_str(&format!(
            "\n    {}. {}{data} -> {}",
            n + 1,
            clip(&action, 250),
            clip(&expected, 250)
        ));
    }
    out
}

/// What is read from Jira for the questions: the texts of stories, and the steps of tests.
#[derive(Default)]
struct Texts {
    issues: HashMap<String, Issue>,
    steps: HashMap<String, Vec<TestStep>>,
}

impl Texts {
    fn of(&self, key: &str) -> String {
        let text = self.issues.get(key).map(|i| flat(&i.description));
        clip(&text.unwrap_or_default(), 1500)
    }
}

impl World {
    /// The story that a test of the requirement `need` is linked with: itself, or the first one
    /// that describes a requirement of a specification.
    pub fn story_of(&self, item: &str, need: &str) -> Option<String> {
        let n = self.needs(item).iter().find(|n| n.id == need)?;
        match n.doc.as_str() {
            "" => Some(n.key.clone()),
            _ => n.stories.first().cloned(),
        }
    }

    /// The question about a requirement. None: no story in Jira stands for it.
    fn wanted(&self, item: &Item, need: &str, texts: &Texts) -> Option<Wanted> {
        let story = self.story_of(&item.id, need)?;
        let n = self.needs(&item.id).iter().find(|n| n.id == need)?;
        let stands = self.stands(&item.id, n, None);
        let whole = self.whole(&item.id, n, &stands);
        let (delta, kind) = Self::delta(&whole, &stands);
        let own = self.side(&item.id)?;
        let mut text = flat(&n.text);
        let body = texts.of(&story);
        if !body.is_empty() {
            text.push_str(&format!(" | {body}"));
        }
        let mut theirs: Vec<(&str, &str)> = Vec::new();
        for s in stands.iter().filter(|s| !s.used().is_empty()) {
            let to = &s.relation.to;
            text.push_str(&format!("\nProvided by {}:", self.name(to)));
            for c in s.used() {
                let body = clip(&texts.of(&c.key), 600);
                text.push_str(&format!("\n- {}: {} | {body}", c.key, flat(&c.text)));
                let title = |t: &String| self.side(to).and_then(|s| s.tests.get_key_value(t));
                let found = c.tests.iter().filter_map(title);
                theirs.extend(found.map(|(t, title)| (t.as_str(), title.as_str())));
            }
        }
        let differs = whole.status == PARTIAL || whole.status == MISSING;
        if differs && !delta.is_empty() {
            let of = match kind {
                "" => String::new(),
                k => format!(" ({k})"),
            };
            text.push_str(&format!("\nDelta{of}: {}", flat(delta)));
        }
        let mut seen = BTreeSet::new();
        theirs.retain(|(t, _)| seen.insert(*t));
        if !theirs.is_empty() {
            text.push_str("\nTests of the products:");
            for (i, (t, title)) in theirs.iter().take(SHOWN).enumerate() {
                let steps = texts.steps.get(*t).filter(|_| i < WITH_STEPS);
                let steps = steps.map_or(&[][..], |s| s);
                text.push_str(&format!("\n- {}", told(title, steps)));
            }
        }
        // those that are drafted, too: asking again only adds what is missing
        let drafted = self.drafts.get(&(item.project.clone(), story.clone()));
        let drafted = drafted.into_iter().flatten().map(|d| &d.1);
        let mine: Vec<&String> = n.tests.iter().filter_map(|t| own.tests.get(t)).collect();
        let mine: Vec<&String> = mine.into_iter().chain(drafted).collect();
        if !mine.is_empty() {
            text.push_str("\nThe project has these tests already:");
            for t in mine {
                text.push_str(&format!("\n- {}", clip(&flat(t), 200)));
            }
        }
        let (test, scenario) = match whole.status {
            PARTIAL if delta.is_empty() => ("what the products leave open of it", n.text.clone()),
            PARTIAL => ("the delta only", format!("Delta: {delta}")),
            s if is_whole(s) && whole.joint.is_some() => (
                "that these products do it together",
                "Interaction of the products".to_string(),
            ),
            // the products' tests show that it works, not that it does in this project
            s if is_whole(s) && !theirs.is_empty() => (
                "that it works in the project, with its own data and configuration",
                "Use in the project".to_string(),
            ),
            _ => ("the whole requirement", n.text.clone()),
        };
        text.push_str(&format!("\nTest: {test}"));
        Some(Wanted {
            story,
            scenario: clip(&flat(&scenario), 300),
            entry: Entry {
                project: item.project.clone(),
                name: format!("tests:{}>{}", item.id, n.id),
                key: n.key.clone(),
                text,
                ..Entry::default()
            },
        })
    }
}

impl Analyzer {
    /// Draft tests for the requirements `needs` of an item. They wait under Tests → Drafts of its
    /// Jira project; nothing is created in Jira. Returns a note.
    pub async fn draft_delta_tests(
        &self,
        followed: &[Followed],
        item: &str,
        needs: &[String],
        tracker: &Tracker,
    ) -> Result<String> {
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::Fetch);
        let world = World::load(self, followed)?;
        let Some(i) = world.map.item(item) else {
            bail!("no item {item}");
        };
        let texts = self.texts_for_tests(&world, item, needs).await;
        let of = |id: &String| world.wanted(i, id, &texts);
        let wanted: Vec<Wanted> = needs.iter().filter_map(of).collect();
        if wanted.is_empty() {
            bail!("no story in Jira describes these requirements: create it first");
        }
        tracker.set_done(0);
        tracker.set_total(0);
        tracker.stage(Stage::DeltaTests);
        let known = self.knowledge(&i.project);
        let all: String = wanted.iter().map(|w| w.entry.text.as_str()).collect();
        let system = format!(
            "{DELTA_TESTS_SYSTEM}{}{}",
            self.house_style().await,
            known.text_for(&all)
        );
        let question = Question {
            system: &system,
            version: "delta-tests-1",
            head: "REQUIREMENTS\n",
            entry: "Requirement",
            most: PER_CALL,
            part: crate::diagnostics::DRAFTED,
        };
        let entries: Vec<Entry> = wanted.iter().map(|w| w.entry.clone()).collect();
        let said = self
            .ask_about::<DeltaTestsFor>(&question, &entries, tracker)
            .await;
        let (mut made, mut there, mut none) = (0, 0, Vec::new());
        let mut about = said.about;
        for (n, w) in wanted.iter().enumerate() {
            let tests = about.remove(&n).map(|a| a.tests).unwrap_or_default();
            let drafts: Vec<SuggestedTest> = (tests.into_iter())
                .filter_map(|t| t.draft(&w.story, &w.scenario))
                .collect();
            if drafts.is_empty() {
                none.push(w.entry.key.clone());
            }
            for d in &drafts {
                match self.store.add_draft(&i.project, d)? {
                    Some(_) => made += 1,
                    None => there += 1,
                }
            }
        }
        if tracker.cancelled() && made + there == 0 {
            return Err(crate::analyzer::Cancelled.into());
        }
        if let Some(e) = said.why.filter(|_| made + there == 0) {
            return Err(e);
        }
        let mut notes = vec![match made {
            1 => "1 test draft created.".to_string(),
            n => format!("{n} test drafts created."),
        }];
        if there > 0 {
            notes.push(format!("Drafts that existed already: {there}."));
        }
        if !none.is_empty() {
            notes.push(format!("No tests drafted for: {}.", none.join(", ")));
        }
        Ok(notes.join("\n"))
    }

    /// The texts of the requirements and of what the products provide of them, and the steps of
    /// product tests. Without them the titles have to do.
    async fn texts_for_tests(&self, world: &World, item: &str, needs: &[String]) -> Texts {
        let (mut stories, mut tests) = (BTreeSet::new(), BTreeSet::new());
        for n in (world.needs(item).iter()).filter(|n| needs.contains(&n.id)) {
            stories.extend(world.story_of(item, &n.id));
            let mut theirs: Vec<&String> = Vec::new();
            let stands = world.stands(item, n, None);
            for c in stands.iter().flat_map(|s| s.used()) {
                stories.insert(c.key.clone());
                theirs.extend(&c.tests);
            }
            tests.extend(theirs.into_iter().take(WITH_STEPS).cloned());
        }
        let stories: Vec<String> = stories.into_iter().collect();
        let mut texts = Texts::default();
        let read = stories.chunks(100).map(|keys| async move {
            let jql = format!("key in ({}) ORDER BY key", keys.join(", "));
            self.jira.search(&jql, keys.len()).await
        });
        for found in futures::future::join_all(read).await {
            match found {
                Ok(l) => texts
                    .issues
                    .extend(l.into_iter().map(|i| (i.key.clone(), i))),
                Err(e) => tracing::warn!("stories for test drafts not read: {e:#}"),
            }
        }
        let tests: Vec<String> = tests.into_iter().collect();
        if !tests.is_empty() {
            texts.steps = self.jira.steps_of(&tests).await.unwrap_or_else(|e| {
                tracing::warn!("steps of product tests not read: {e:#}");
                HashMap::new()
            });
        }
        texts
    }
}

#[cfg(test)]
mod tests {
    use super::super::views::tests::chain;
    use super::*;

    #[test]
    fn the_question_names_the_delta_and_the_tests_of_the_product() {
        let mut w = chain();
        let kiosk = w.map.item("KIOSK").unwrap().clone();
        let shop = w.sides.get_mut("SHOP").unwrap();
        shop.tests = [("S-10", "Search finds a product")]
            .map(|(k, t)| (k.to_string(), t.to_string()))
            .into();
        let step = TestStep {
            action: "Open the search".into(),
            data: "milk".into(),
            expected: "Results are listed".into(),
        };
        let texts = Texts {
            steps: [("S-10".to_string(), vec![step])].into(),
            ..Default::default()
        };
        let q = w.wanted(&kiosk, "K-1", &texts).unwrap();
        assert_eq!(q.story, "K-1");
        let t = &q.entry.text;
        assert!(t.contains("- Search finds a product\n    1. Open the search (data: milk) -> Results are listed"), "{t}");
        assert!(
            t.ends_with("Test: that it works in the project, with its own data and configuration"),
            "{t}"
        );
        assert!(!t.contains("already"), "{t}");
        let fit = w.fits.get_mut("KIOSK>SHOP").unwrap();
        fit.needs.get_mut("K-2").unwrap().delta = "Up to 50 letters".into();
        // K-2 differs from the product and has a test of its own
        let q = w.wanted(&kiosk, "K-2", &texts).unwrap();
        assert!(
            q.entry.text.ends_with("Test: the delta only"),
            "{}",
            q.entry.text
        );
        assert!(q.scenario.starts_with("Delta: "), "{}", q.scenario);
        // a draft counts as a test it has: the AI only adds what is missing
        let draft = (1, "A search without a hit".to_string(), "draft".to_string());
        w.drafts.insert(("KIOSK".into(), "K-2".into()), vec![draft]);
        let q = w.wanted(&kiosk, "K-2", &texts).unwrap();
        assert!(
            q.entry.text.contains("already:\n- A search without a hit"),
            "{}",
            q.entry.text
        );
    }

    #[test]
    fn a_requirement_of_a_document_needs_a_story() {
        let mut w = chain();
        let kiosk = w.map.item("KIOSK").unwrap().clone();
        let need = |w: &mut World| {
            let side = w.sides.get_mut("KIOSK").unwrap();
            side.abilities[0].doc = "Specification".into();
            side.abilities[0].id.clone()
        };
        let id = need(&mut w);
        assert!(w.wanted(&kiosk, &id, &Texts::default()).is_none());
        w.sides.get_mut("KIOSK").unwrap().abilities[0].stories = vec!["K-77".into()];
        let q = w.wanted(&kiosk, &id, &Texts::default()).unwrap();
        assert_eq!(q.story, "K-77");
    }

    #[test]
    fn a_test_without_steps_is_no_draft() {
        let step = |action: &str| DeltaStep {
            action: action.into(),
            ..Default::default()
        };
        let t = DeltaTest {
            title: " Payment of 50 EUR without a PIN ".into(),
            test_type: "Edge".into(),
            priority: "urgent".into(),
            steps: vec![
                DeltaStep {
                    data: "N/A".into(),
                    ..step("Hold the card to the terminal")
                },
                step(" "),
            ],
            ..Default::default()
        };
        let d = t.clone().draft("K-4", "Delta: up to 50 EUR").unwrap();
        assert_eq!(d.title, "Payment of 50 EUR without a PIN");
        assert_eq!(
            (d.test_type.as_str(), d.priority.as_str()),
            ("edge", "Medium")
        );
        assert_eq!((d.covers.as_str(), d.steps.len()), ("K-4", 1));
        assert_eq!(d.steps[0].data, "");
        let empty = DeltaTest {
            steps: vec![step("")],
            ..t
        };
        assert!(empty.draft("K-4", "").is_none());
    }
}
