//! Feedback on a draft, as a chat: the reviewer writes "add more steps", "too many steps" or
//! "that button is in the toolbar", the AI changes the draft and says what it did.
//!
//! It works for every draft the app writes: test cases, the stories and tests planned from a
//! specification, missing stories, and the report of a bug or NCR. A change is applied at once,
//! listed (computed by comparing, not told by the AI) and can be undone; the draft waits for
//! review again. What the reviewer says about the application or the team's way of working is
//! offered as project knowledge, so other drafts get it too. Nothing here writes to Jira.
use anyhow::{anyhow, bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::complete_json_with;
use crate::analyzer::{clip, language_rule, Analyzer};
use crate::answer::{plain, without_marker};
use crate::bug_answer::known_value;
use crate::fit;
use crate::knowledge::similar;
use crate::models::{Issue, SuggestedTest, TestStep};
use crate::specplan::{DesignedStep, PlanCriterion};
use crate::stories::{Criterion, StoryDraft};

pub const FEEDBACK_SYSTEM: &str = "You help a test engineer who reviews drafts that an AI wrote \
for a Jira project. They tell you what is wrong with ONE draft or what they want to be different, \
and you change the draft.
How to change it:
- Do what the reviewer's last message asks, completely, and nothing else. What it does not concern \
stays exactly as it is, word for word.
- Return the WHOLE draft, with the parts you did not change.
- The reviewer knows the application and the project better than you: what they say about it is \
right, also where the draft or the story says something else.
- Do not make up what neither the reviewer nor the texts below say (names of buttons, limits, \
messages). When you need something you do not know, change what you can and ask for it in `reply`.
- When the message is only a question, leave the draft as it is and answer it in `reply`.
";

const TEST_RULES: &str = "THE DRAFT IS A TEST CASE
- More steps: split steps that do several things, and add the checks the story asks for that are \
missing. Fewer steps, or too many: join steps that belong together and leave out trivial ones, but \
keep every check that matters.
- Where something is in the application, or what it is called: correct every step and precondition \
it concerns.
- steps: action (one thing the tester does), data (the exact values to use; empty when the step \
needs none), expected (the one result the tester can see).
- title, scenario, type, priority and preconditions change only when the message asks for it or when \
they no longer fit the steps.
";

const STORY_RULES: &str = "THE DRAFT IS A USER STORY
- acceptance_criteria: each one behaviour a tester can check, as Given / When / Then. `evidence` \
holds the keys it comes from, only from the keys below; a criterion that stays keeps its keys, one \
that comes from the reviewer alone has none.
- When the message answers an open question, put the answer into the criteria or the description \
and take the question out.
- user_story keeps the form \"As a …, I want …, so that …\".
";

const REPORT_RULES: &str = "THE DRAFT IS A BUG REPORT
- steps: how to reproduce it, one action each.
- expected is what should happen, actual is what happened. Never write into actual what the tester \
did not say.
- severity: exactly one of SEVERITIES (the most severe first); priority: exactly one of PRIORITIES. \
They change only when the message asks for it or changes how serious the problem is.
";

pub(crate) const ANSWER_RULES: &str = "Next to the draft:
- reply: one or two short sentences to the reviewer: what you changed, the answer, or why it cannot \
be done. No greeting.
- cleared: the names of the fields you emptied because the reviewer wants them empty. Normally an \
empty list.
- remember: what the reviewer said that also holds for the OTHER drafts of this project, at most 3. \
Each with text (one full sentence that is clear without this conversation) and kind (application: \
where something is in the application or what it is called; test_rules: how test cases are to be \
written; story_rules: how user stories are to be written; rules: a rule of the business; \
environment: the test environment or test data). Empty when the message is only about this draft, \
such as \"add more steps\", or when the team knowledge says it already.
";

/// Kinds of knowledge that can come from feedback: lists of the project knowledge.
const KINDS: [&str; 5] = [
    "application",
    "test_rules",
    "story_rules",
    "rules",
    "environment",
];
const LEVELS: [&str; 5] = ["Highest", "High", "Medium", "Low", "Lowest"];
const TYPES: [&str; 6] = [
    "functional",
    "negative",
    "edge",
    "security",
    "performance",
    "regression",
];
pub const MAX_MESSAGE: usize = 2000;
/// Earlier messages the AI gets.
const PAST: usize = 8;
/// Steps, criteria or questions of a draft, and characters of one text.
const MAX_ENTRIES: usize = 80;
const MAX_FIELD: usize = 5000;

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Remember {
    pub text: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["application", "test_rules", "story_rules", "rules", "environment"]))]
    pub kind: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct RevisedTest {
    pub reply: String,
    pub title: String,
    #[serde(default)]
    pub scenario: String,
    #[serde(default, rename = "type")]
    #[schemars(extend("enum" = ["functional", "negative", "edge", "security", "performance", "regression"]))]
    pub test_type: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["Highest", "High", "Medium", "Low", "Lowest"]))]
    pub priority: String,
    #[serde(default)]
    pub preconditions: String,
    pub steps: Vec<DesignedStep>,
    #[serde(default)]
    pub cleared: Vec<String>,
    #[serde(default)]
    pub remember: Vec<Remember>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct RevisedStory {
    pub reply: String,
    pub summary: String,
    #[serde(default)]
    pub user_story: String,
    #[serde(default)]
    pub description: String,
    pub acceptance_criteria: Vec<Criterion>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub cleared: Vec<String>,
    #[serde(default)]
    pub remember: Vec<Remember>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct RevisedReport {
    pub reply: String,
    pub summary: String,
    pub steps: Vec<String>,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub actual: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub priority: String,
    #[serde(default)]
    pub cleared: Vec<String>,
    #[serde(default)]
    pub remember: Vec<Remember>,
}

/// Which draft a conversation is about.
#[derive(Debug, Clone, PartialEq)]
enum On {
    /// A test draft, by its number
    Test(i64),
    /// A missing story, by its id
    Story(String),
    /// A story or test planned from a specification
    Plan(String, String),
}

impl On {
    fn parse(s: &str) -> Result<On> {
        let on = match s.split_once(':') {
            Some(("test", id)) => id.parse().ok().map(On::Test),
            Some(("story", id)) if !id.is_empty() => Some(On::Story(id.into())),
            Some(("plan", rest)) => rest
                .rsplit_once(':')
                .filter(|(d, i)| !d.is_empty() && !i.is_empty())
                .map(|(d, i)| On::Plan(d.into(), i.into())),
            _ => None,
        };
        on.ok_or_else(|| anyhow!("no draft {s}"))
    }
    fn key(&self) -> String {
        match self {
            On::Test(id) => format!("test:{id}"),
            On::Story(id) => format!("story:{id}"),
            On::Plan(d, i) => format!("plan:{d}:{i}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Test,
    Story,
    Report,
}

/// A draft in one form for all places, and what the AI should know about it.
struct Subject {
    kind: Kind,
    draft: Value,
    about: String,
}

struct Revised {
    draft: Value,
    reply: String,
    remember: Vec<Value>,
}

/// Earlier messages: what was said, what was answered, whether the change was undone.
pub(crate) type Past = Vec<(String, String, bool)>;

pub(crate) fn field<'a>(v: &'a Value, f: &str) -> &'a str {
    v[f].as_str().unwrap_or_default()
}
pub(crate) fn list<'a>(v: &'a Value, f: &str) -> &'a [Value] {
    v[f].as_array().map_or(&[], Vec::as_slice)
}

fn of_test(t: &SuggestedTest) -> Value {
    let steps = t.steps.iter();
    let steps = steps.map(|s| json!({"action": s.action, "data": s.data, "expected": s.expected}));
    json!({
        "title": t.title, "scenario": t.scenario, "type": t.test_type, "priority": t.priority,
        "preconditions": t.preconditions, "steps": steps.collect::<Vec<_>>(),
    })
}

fn into_test(v: &Value, t: &mut SuggestedTest) {
    let text = |f: &str| field(v, f).to_string();
    t.title = text("title");
    t.scenario = text("scenario");
    t.test_type = text("type");
    t.priority = text("priority");
    t.preconditions = text("preconditions");
    let step = |s: &Value| TestStep {
        action: field(s, "action").into(),
        expected: field(s, "expected").into(),
        data: field(s, "data").into(),
    };
    t.steps = list(v, "steps").iter().map(step).collect();
}

/// A missing story's draft as it is saved.
fn of_gap(d: &Value) -> Value {
    let one = |c: &Value| json!({"text": c["text"], "evidence": c["evidence"].as_array().cloned().unwrap_or_default()});
    json!({
        "summary": field(d, "summary"), "user_story": field(d, "user_story"),
        "description": field(d, "description"),
        "criteria": list(d, "criteria").iter().map(one).collect::<Vec<_>>(),
        "questions": list(d, "questions"),
    })
}

/// The text of a step, a criterion or a question.
fn entry_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        v if v["action"].is_string() => {
            let parts = ["action", "data", "expected"].map(|f| field(v, f).trim());
            parts.join("\n")
        }
        v => field(v, "text").trim().to_string(),
    }
}

/// Which old entry became which new one: pairs in the order of the new list, with what was
/// removed where it was.
fn align(old: &[Value], new: &[Value]) -> Vec<(Option<usize>, Option<usize>)> {
    let texts = |l: &[Value]| l.iter().map(entry_text).collect::<Vec<_>>();
    let (a, b) = (texts(old), texts(new));
    let score = |i: usize, j: usize| -> f32 {
        if a[i] == b[j] {
            return 3.0;
        }
        match similar(&a[i], &b[j]) {
            s if s >= 0.3 => 1.0 + s,
            _ => 0.0,
        }
    };
    let mut best = vec![vec![0f32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let s = score(i, j);
            let with = if s > 0.0 { s + best[i + 1][j + 1] } else { 0.0 };
            best[i][j] = with.max(best[i + 1][j]).max(best[i][j + 1]);
        }
    }
    let (mut i, mut j, mut out) = (0, 0, vec![]);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() {
            let s = score(i, j);
            if s > 0.0 && best[i][j] == s + best[i + 1][j + 1] {
                out.push((Some(i), Some(j)));
                (i, j) = (i + 1, j + 1);
                continue;
            }
        }
        if i < a.len() && (j == b.len() || best[i][j] == best[i + 1][j]) {
            out.push((Some(i), None));
            i += 1;
        } else {
            out.push((None, Some(j)));
            j += 1;
        }
    }
    out
}

/// What changed from one version of a draft to the next: `{field, was, now}` for a text,
/// `{field, op: added|removed|changed|moved, n, was, now}` for a step, criterion or question
/// (`n` counts from 1, in the new version; for a removed one in the old).
pub fn differences(old: &Value, new: &Value) -> Vec<Value> {
    let mut out = vec![];
    let names = new.as_object().into_iter().flatten();
    for (f, now) in names {
        let was = &old[f];
        if !now.is_array() {
            if was != now {
                out.push(json!({"field": f, "was": was, "now": now}));
            }
            continue;
        }
        let (a, b) = (list(old, f), list(new, f));
        let pairs = align(a, b);
        let gone = |t: &str| {
            let mut all = pairs.iter().filter(|p| p.1.is_none());
            all.find_map(|p| p.0.filter(|i| entry_text(&a[*i]) == t))
        };
        let come = |t: &str| {
            let mut all = pairs.iter().filter(|p| p.0.is_none());
            all.any(|p| p.1.is_some_and(|j| entry_text(&b[j]) == t))
        };
        for p in &pairs {
            let e = match *p {
                (Some(i), Some(j)) if entry_text(&a[i]) != entry_text(&b[j]) => {
                    json!({"field": f, "op": "changed", "n": j + 1, "was": a[i], "now": b[j]})
                }
                (None, Some(j)) => match gone(&entry_text(&b[j])) {
                    Some(i) => {
                        json!({"field": f, "op": "moved", "n": j + 1, "from": i + 1, "now": b[j]})
                    }
                    None => json!({"field": f, "op": "added", "n": j + 1, "now": b[j]}),
                },
                (Some(i), None) if !come(&entry_text(&a[i])) => {
                    json!({"field": f, "op": "removed", "n": i + 1, "was": a[i]})
                }
                _ => continue,
            };
            out.push(e);
        }
    }
    out
}

/// The AI's version on top of the old one: what it left out stays, and values are only taken
/// when the field knows them.
pub(crate) struct Merge<'a> {
    old: &'a Value,
    cleared: Vec<String>,
}

impl<'a> Merge<'a> {
    pub(crate) fn new(old: &'a Value, cleared: &[String]) -> Self {
        let cleared = cleared.iter().map(|c| plain(c)).collect();
        Merge { old, cleared }
    }
    fn emptied(&self, f: &str) -> bool {
        self.cleared.contains(&plain(f))
    }
    /// A text that may be emptied.
    pub(crate) fn text(&self, f: &str, new: &str) -> Value {
        match new.trim() {
            "" if !self.emptied(f) => self.old[f].clone(),
            t => json!(clip(t, MAX_FIELD)),
        }
    }
    /// A text the draft cannot do without.
    pub(crate) fn needed(&self, f: &str, new: &str, most: usize) -> Value {
        match new.trim() {
            "" => self.old[f].clone(),
            t => json!(clip(t, most)),
        }
    }
    /// One of the known values, else as it was.
    fn value(&self, f: &str, new: &str, known: &[String]) -> Value {
        let old = field(self.old, f);
        let mut known = known.to_vec();
        if !known.iter().any(|k| k == old) {
            known.push(old.to_string());
        }
        match known_value(new, &known) {
            v if v.is_empty() => json!(old),
            v => json!(v),
        }
    }
    fn texts(&self, f: &str, new: Vec<String>, needed: bool) -> Value {
        let new = new.iter().map(|t| without_marker(t.trim()));
        let new: Vec<String> = new
            .filter(|t| !t.is_empty())
            .take(MAX_ENTRIES)
            .map(|t| clip(t, MAX_FIELD))
            .collect();
        if new.is_empty() && (needed || !self.emptied(f)) {
            return self.old[f].clone();
        }
        json!(new)
    }
}

/// A text without quotes and with single spaces.
fn bare(t: &str) -> String {
    let t: String = t.chars().filter(|c| !"\"'“”„‘’«»`".contains(*c)).collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Texts the AI only wrote with other quotes or spaces stay as they were, unless that is all it
/// did (then it was asked for).
pub(crate) fn quiet(old: &Value, new: Value) -> Value {
    fn keep(old: &Value, new: &mut Value) {
        match (old, new) {
            (Value::String(a), Value::String(b)) => {
                if a != b && bare(a) == bare(b) {
                    b.clone_from(a);
                }
            }
            (Value::Object(a), Value::Object(b)) => {
                for (k, v) in b.iter_mut() {
                    keep(a.get(k).unwrap_or(&Value::Null), v);
                }
            }
            (Value::Array(a), Value::Array(b)) => {
                for (i, j) in align(a, b) {
                    if let (Some(i), Some(j)) = (i, j) {
                        keep(&a[i], &mut b[j]);
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = new.clone();
    keep(old, &mut out);
    if out == *old {
        return new;
    }
    out
}

fn names(of: &[&str]) -> Vec<String> {
    of.iter().map(|s| s.to_string()).collect()
}

/// The steps of an answer; the old ones when it has none. `none`: the expected result of a new
/// step without one.
pub(crate) fn revised_steps(old: &Value, new: Vec<DesignedStep>, most: usize, none: &str) -> Value {
    let mut steps: Vec<Value> = vec![];
    for s in new.into_iter().take(most) {
        let action = clip(without_marker(s.action.trim()), MAX_FIELD);
        if action.is_empty() {
            continue;
        }
        let same = |o: &&Value| field(o, "action").trim() == action;
        let before = list(old, "steps").iter().find(same);
        let expected = match s.expected.trim() {
            "" => before.map_or(none, |o| field(o, "expected")).to_string(),
            t => clip(t, MAX_FIELD),
        };
        steps.push(
            json!({"action": action, "data": clip(s.data.trim(), MAX_FIELD), "expected": expected}),
        );
    }
    match steps.is_empty() {
        true => old["steps"].clone(),
        false => json!(steps),
    }
}

/// For each new entry the old one it was (from 0), also where it was moved.
pub(crate) fn origins(old: &[Value], new: &[Value]) -> Vec<Option<usize>> {
    let pairs = align(old, new);
    let mut left: Vec<usize> = {
        let of = pairs.iter().filter(|p| p.1.is_none());
        of.filter_map(|p| p.0).collect()
    };
    let mut out = vec![None; new.len()];
    for p in &pairs {
        let Some(j) = p.1 else { continue };
        out[j] = p.0.or_else(|| {
            let same = |i: &usize| entry_text(&old[*i]) == entry_text(&new[j]);
            left.iter().position(same).map(|n| left.remove(n))
        });
    }
    out
}

fn revised_test(old: &Value, r: RevisedTest) -> Value {
    let m = Merge::new(old, &r.cleared);
    json!({
        "title": m.needed("title", &r.title, 250),
        "scenario": m.text("scenario", &r.scenario),
        "type": m.value("type", &r.test_type, &names(&TYPES)),
        "priority": m.value("priority", &r.priority, &names(&LEVELS)),
        "preconditions": m.text("preconditions", &r.preconditions),
        "steps": revised_steps(old, r.steps, MAX_ENTRIES, "-"),
    })
}

fn revised_story(old: &Value, r: RevisedStory, keys: &[String]) -> Value {
    let m = Merge::new(old, &r.cleared);
    let mut criteria: Vec<Value> = vec![];
    for c in r.acceptance_criteria.into_iter().take(MAX_ENTRIES) {
        let text = clip(without_marker(c.text.trim()), 2000);
        if !text.is_empty() {
            let of = keys.iter().filter(|k| {
                let said = |e: &String| plain(e) == plain(k) && !k.is_empty();
                c.evidence.iter().any(said)
            });
            criteria.push(json!({"text": text, "evidence": of.collect::<Vec<_>>()}));
        }
    }
    let before = list(old, "criteria");
    for (i, j) in align(before, &criteria) {
        let (Some(i), Some(j)) = (i, j) else { continue };
        // the same criterion: tests keep pointing to it, and it keeps where it comes from
        if before[i]["id"].is_string() {
            criteria[j]["id"] = before[i]["id"].clone();
        }
        if list(&criteria[j], "evidence").is_empty() {
            criteria[j]["evidence"] = before[i]["evidence"].clone();
        }
    }
    json!({
        "summary": m.needed("summary", &r.summary, 250),
        "user_story": m.text("user_story", &clip(r.user_story.trim(), 2000)),
        "description": m.text("description", &r.description),
        "criteria": if criteria.is_empty() { old["criteria"].clone() } else { json!(criteria) },
        "questions": m.texts("questions", r.open_questions, false),
    })
}

fn revised_report(old: &Value, r: RevisedReport, sev: &[String], prio: &[String]) -> Value {
    let m = Merge::new(old, &r.cleared);
    json!({
        "summary": m.needed("summary", &r.summary, 250),
        "steps": m.texts("steps", r.steps, true),
        "expected": m.text("expected", &r.expected),
        "actual": m.needed("actual", &r.actual, MAX_FIELD),
        "environment": m.text("environment", &clip(r.environment.trim(), 500)),
        "severity": m.value("severity", &r.severity, sev),
        "priority": m.value("priority", &r.priority, prio),
    })
}

/// The last messages of a conversation, for a prompt.
pub(crate) fn said_so_far(said: &Past) -> String {
    let mut out = String::new();
    if said.len() > PAST {
        out.push_str("\nTHE CONVERSATION SO FAR (its beginning is left out)\n");
    } else if !said.is_empty() {
        out.push_str("\nTHE CONVERSATION SO FAR (what was asked is done already)\n");
    }
    for (asked, reply, undone) in said.iter().skip(said.len().saturating_sub(PAST)) {
        let undone = match undone {
            true => " (the reviewer undid this change)",
            false => "",
        };
        let (asked, reply) = (clip(asked, 600), clip(reply, 400));
        out.push_str(&format!("Reviewer: {asked}\nYou: {reply}{undone}\n"));
    }
    out
}

/// The draft as the AI sees it: with the field names of its answer.
fn shown(kind: Kind, d: &Value) -> Value {
    if kind != Kind::Story {
        return d.clone();
    }
    let one = |c: &Value| json!({"text": c["text"], "evidence": c["evidence"]});
    json!({
        "summary": d["summary"], "user_story": d["user_story"], "description": d["description"],
        "acceptance_criteria": list(d, "criteria").iter().map(one).collect::<Vec<_>>(),
        "open_questions": d["questions"],
    })
}

fn issue_about(i: &Issue) -> String {
    let mut t = format!("{} [{}] {}", i.key, i.issue_type, i.summary);
    if !i.description.trim().is_empty() {
        t.push_str(&format!(
            "\n{}",
            fit::text(&i.key, &i.description, fit::STORY)
        ));
    }
    if !i.acceptance_criteria.trim().is_empty() {
        t.push_str(&format!(
            "\nAcceptance criteria:\n{}",
            fit::text(&i.key, &i.acceptance_criteria, fit::CRITERIA)
        ));
    }
    t
}

pub(crate) fn other_drafts(what: &str, titles: Vec<&str>) -> String {
    if titles.is_empty() {
        return String::new();
    }
    let all: Vec<&str> = titles.into_iter().take(30).collect();
    format!("\n\n{what}\n- {}", all.join("\n- "))
}

/// A bug or NCR that is being written, and what the reviewer says about it.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ReportFeedback {
    pub text: String,
    /// Summary, steps, expected, actual, environment, severity and priority as they are now
    pub draft: Value,
    pub test: String,
    pub story: String,
    pub issue_type: String,
    /// What the tester wrote first
    pub happened: String,
    /// The conversation so far
    pub said: Vec<Said>,
}
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Said {
    pub text: String,
    pub reply: String,
    pub undone: bool,
}

/// Whether two tests are for the same clause of a standard, or neither is for one.
fn same_clause(a: &SuggestedTest, b: &SuggestedTest) -> bool {
    let of = |t: &SuggestedTest| {
        t.source
            .as_ref()
            .map(|s| (s.standard.clone(), s.clause.clone()))
    };
    of(a) == of(b)
}

impl Analyzer {
    /// A story in Jira, for a prompt; a draft can be changed without it.
    pub(crate) async fn told_story(&self, key: &str) -> String {
        match self.issue(key).await {
            Ok(i) => issue_about(&i),
            Err(e) => {
                tracing::warn!("{key} was not read for the feedback on a draft: {e:#}");
                key.to_string()
            }
        }
    }

    async fn draft_subject(&self, project: &str, on: &On) -> Result<Subject> {
        match on {
            On::Test(id) => {
                let d = self.store.get_draft(*id)?;
                let d = d.filter(|d| d.project == project);
                let d = d.ok_or_else(|| anyhow!("no draft {id}"))?;
                if d.status == "published" {
                    bail!("this test is already in Jira");
                }
                if !self.store.may_tell(&d.test) {
                    bail!("the text of this standard may not be sent to the AI server: release its chapter on the page of the standard → Data sent to the AI, or edit the draft by hand");
                }
                let stories = std::iter::once(&d.covers).chain(&d.test.also_covers);
                let stories: Vec<&String> = stories.filter(|k| !k.is_empty()).collect();
                let mut about = self.store.told_clause(project, &d)?;
                if !stories.is_empty() || about.is_empty() {
                    about.push_str("THE STORY IT TESTS\n");
                }
                for k in stories.into_iter().take(4) {
                    about.push_str(&format!("{}\n", self.told_story(k).await));
                }
                let all = self.store.list_drafts(project, None)?;
                let others = all
                    .iter()
                    .filter(|o| o.id != d.id && o.covers == d.covers && o.status != "rejected")
                    .filter(|o| same_clause(&o.test, &d.test));
                about.push_str(&other_drafts(
                    "OTHER DRAFTS FOR THE STORY (do not repeat them)",
                    others.map(|o| o.test.title.as_str()).collect(),
                ));
                Ok(Subject {
                    kind: Kind::Test,
                    draft: of_test(&d.test),
                    about,
                })
            }
            On::Story(id) => {
                let gap = self.gap(project, id)?;
                if gap["status"] == "published" {
                    bail!("this story is already in Jira");
                }
                if !gap["draft"].is_object() {
                    bail!("create a draft of the story first");
                }
                let mut about = format!(
                    "WHAT THE STORY IS ABOUT\n{}\n{}\nEVIDENCE",
                    field(&gap, "title"),
                    field(&gap, "behaviour")
                );
                for e in list(&gap, "evidence") {
                    let (k, s) = (field(e, "key"), field(e, "summary"));
                    about.push_str(&format!("\n- {k}: {s}"));
                }
                Ok(Subject {
                    kind: Kind::Story,
                    draft: of_gap(&gap["draft"]),
                    about,
                })
            }
            On::Plan(doc, id) => self.plan_subject(project, doc, id).await,
        }
    }

    async fn plan_subject(&self, project: &str, doc_id: &str, id: &str) -> Result<Subject> {
        let doc = self.spec_doc(project, doc_id)?;
        let p = self.spec_plan(project, doc_id)?;
        let reqs = |ids: &[String]| -> String {
            let all = list(&doc, "requirements").iter();
            let its = all.filter(|r| ids.iter().any(|i| r["id"] == i.as_str()));
            its.map(|r| format!("\n- {}: {}", field(r, "id"), field(r, "text")))
                .collect()
        };
        if let Some(s) = p.stories.iter().find(|s| s.id == id) {
            if s.status == "created" {
                bail!("this story is already in Jira");
            }
            if s.status == "planned" {
                bail!("create a draft of the story first");
            }
            let others = p.stories.iter().filter(|o| o.id != id);
            let others = others.filter(|o| matches!(o.status.as_str(), "draft" | "approved"));
            let mut about = format!("REQUIREMENTS IT COMES FROM{}", reqs(&s.reqs));
            about.push_str(&other_drafts(
                "OTHER STORIES OF THE SPECIFICATION (do not repeat them)",
                others.map(|o| o.summary.as_str()).collect(),
            ));
            return Ok(Subject {
                kind: Kind::Story,
                draft: of_plan_story(s),
                about,
            });
        }
        let Some(t) = p.tests.iter().find(|t| t.id == id) else {
            bail!("no item {id}");
        };
        if t.status == "created" {
            bail!("this test is already in Jira");
        }
        let mut about = String::from(match t.kind.as_str() {
            "e2e" => "IT IS AN END-TO-END TEST THROUGH THESE STORIES\n",
            _ => "THE STORY IT TESTS\n",
        });
        if !t.goal.is_empty() {
            about = format!("GOAL OF THE USER: {}\n{about}", t.goal);
        }
        for s in t.stories.iter().take(8) {
            match p.stories.iter().find(|x| x.id == *s) {
                Some(x) => {
                    about.push_str(&format!(
                        "{}\n{}\n{}",
                        x.summary, x.user_story, x.description
                    ));
                    for c in &x.criteria {
                        let its = t.criteria.contains(&c.id);
                        let mark = if its { " (this test checks it)" } else { "" };
                        about.push_str(&format!("\n- {}{mark}", c.text));
                    }
                    about.push('\n');
                }
                None => about.push_str(&format!("{}\n", self.told_story(s).await)),
            }
        }
        let r = reqs(&t.reqs);
        if !r.is_empty() {
            about.push_str(&format!("\nREQUIREMENTS{r}"));
        }
        let others = p.tests.iter().filter(|o| {
            o.id != id && o.status != "rejected" && o.stories.iter().any(|s| t.stories.contains(s))
        });
        about.push_str(&other_drafts(
            "OTHER TESTS OF THE STORY (do not repeat them)",
            others.map(|o| o.test.title.as_str()).collect(),
        ));
        Ok(Subject {
            kind: Kind::Test,
            draft: of_test(&t.test),
            about,
        })
    }

    /// Ask the AI for the new version.
    async fn revise(
        &self,
        project: &str,
        s: &Subject,
        said: &Past,
        text: &str,
        values: (&[String], &[String]),
    ) -> Result<Revised> {
        let k = self.knowledge(project);
        let mut user = format!(
            "Project {project}.\n\n{}\n\nTHE DRAFT AS IT IS NOW\n{}\n",
            s.about,
            serde_json::to_string(&shown(s.kind, &s.draft))?
        );
        let told = match s.kind {
            Kind::Story => k.text_for(&format!("{user}\n{text}")),
            _ => {
                let about = format!("{user}\n{text}");
                let mut facts = k.application_text(&about);
                // (a draft from a standard has its clause already)
                if !s.about.starts_with("THE CLAUSE") {
                    facts.push_str(&format!("\n{}", k.clauses.text_for(&about)));
                }
                format!("{}\n{facts}", k.system_text())
            }
        };
        user.push_str(&said_so_far(said));
        user.push_str(&format!("\nTHE REVIEWER'S MESSAGE\n{text}\n"));
        let rules = match s.kind {
            Kind::Test => TEST_RULES,
            Kind::Story => STORY_RULES,
            Kind::Report => REPORT_RULES,
        };
        let system = format!(
            "{FEEDBACK_SYSTEM}\n{rules}\n{ANSWER_RULES}{told}{}\n\nWrite `reply` in the language of \
             the reviewer's message.",
            language_rule(&self.s.output_language)
        );
        let ai = self.ai.as_ref();
        let (draft, reply, remember) = match s.kind {
            Kind::Test => {
                let mut r: RevisedTest = complete_json_with(ai, &system, &user, true).await?;
                let (reply, more) = (
                    std::mem::take(&mut r.reply),
                    std::mem::take(&mut r.remember),
                );
                (revised_test(&s.draft, r), reply, more)
            }
            Kind::Story => {
                let mut r: RevisedStory = complete_json_with(ai, &system, &user, true).await?;
                let (reply, more) = (
                    std::mem::take(&mut r.reply),
                    std::mem::take(&mut r.remember),
                );
                let mut keys: Vec<String> = vec![];
                for l in s.about.lines().filter_map(|l| l.strip_prefix("- ")) {
                    if let Some((k, _)) = l.split_once(": ").filter(|(k, _)| !k.contains(' ')) {
                        keys.push(k.to_string());
                    }
                }
                (revised_story(&s.draft, r, &keys), reply, more)
            }
            Kind::Report => {
                let mut r: RevisedReport = complete_json_with(ai, &system, &user, true).await?;
                let (reply, more) = (
                    std::mem::take(&mut r.reply),
                    std::mem::take(&mut r.remember),
                );
                (revised_report(&s.draft, r, values.0, values.1), reply, more)
            }
        };
        let draft = quiet(&s.draft, draft);
        let reply = clip(reply.trim(), 1000);
        if reply.is_empty() && draft == s.draft {
            bail!("the AI gave no usable answer: send the message again or rephrase it");
        }
        Ok(Revised {
            draft,
            reply,
            remember: self.new_facts(project, remember),
        })
    }

    /// What the reviewer said about the project, without what it knows already.
    pub(crate) fn new_facts(&self, project: &str, said: Vec<Remember>) -> Vec<Value> {
        let knows = self.knowledge_raw(project).unwrap_or_default();
        let mut remembered: Vec<Value> = vec![];
        for r in said {
            let t = r.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if t.is_empty() || remembered.len() == 3 {
                continue;
            }
            let kind = match known_value(&r.kind, &names(&KINDS)) {
                k if k.is_empty() => "application".to_string(),
                k => k,
            };
            // what the project knows already is not offered again
            let its = list(&knows, &kind).iter().map(|x| field(x, "text"));
            if its.into_iter().any(|x| similar(x, &t) >= 0.75) {
                continue;
            }
            remembered.push(json!({"kind": kind, "text": clip(&t, 500)}));
        }
        remembered
    }

    /// Put a new version into a draft that still is as `was`. It waits for review again.
    /// Returns the version that was saved.
    async fn save_version(
        &self,
        project: &str,
        on: &On,
        was: &Value,
        new: &Value,
        said: &str,
    ) -> Result<Value> {
        const MOVED: &str = "the draft was changed in the meantime: send your message again";
        match on {
            On::Test(id) => {
                let d = self.store.get_draft(*id)?;
                let d = d.ok_or_else(|| anyhow!("no draft {id}"))?;
                if d.status == "published" {
                    bail!("this test is already in Jira");
                }
                if of_test(&d.test) != *was {
                    bail!(MOVED);
                }
                let mut t = d.test.clone();
                into_test(new, &mut t);
                // a story has no two drafts with one title
                let all = self.store.list_drafts(project, None)?;
                let taken = |o: &crate::store::Draft| {
                    o.id != d.id && o.covers == d.covers && o.test.title == t.title
                };
                if all.iter().any(taken) {
                    t.title = d.test.title.clone();
                }
                self.store.update_test(d.id, &t)?;
                if d.status != "draft" {
                    let note = (d.status == "rejected").then_some("");
                    if note.is_some() {
                        self.forget_rejection(project, d.id)?;
                    }
                    self.store.set_status(d.id, "draft", None, note)?;
                }
                if let Err(e) = self.note_edit(project, d.id, &d.covers, &d.test, &t, said) {
                    tracing::warn!("draft correction not noted: {e:#}");
                }
                Ok(of_test(&t))
            }
            On::Story(id) => {
                let gap = self.gap(project, id)?;
                if of_gap(&gap["draft"]) != *was {
                    bail!(MOVED);
                }
                let texts = |f: &str| -> Vec<String> {
                    let all = list(new, f).iter().filter_map(|x| x.as_str());
                    all.map(String::from).collect()
                };
                let d = StoryDraft {
                    summary: field(new, "summary").into(),
                    user_story: field(new, "user_story").into(),
                    description: field(new, "description").into(),
                    acceptance_criteria: list(new, "criteria")
                        .iter()
                        .filter_map(|c| serde_json::from_value(c.clone()).ok())
                        .collect(),
                    open_questions: texts("questions"),
                    split: serde_json::from_value(gap["draft"]["split"].clone())
                        .unwrap_or_default(),
                };
                let g = self.edit_missing_story(project, id, d).await?;
                Ok(of_gap(&g["draft"]))
            }
            On::Plan(doc, id) => self.change_plan(project, doc, |p| {
                let mut last = p.last;
                if let Some(s) = p.stories.iter_mut().find(|s| s.id == *id) {
                    if s.status == "created" {
                        bail!("this story is already in Jira");
                    }
                    if of_plan_story(s) != *was {
                        bail!(MOVED);
                    }
                    let text = |f: &str| field(new, f).to_string();
                    s.summary = text("summary");
                    s.user_story = text("user_story");
                    s.description = text("description");
                    let mut criteria = vec![];
                    for c in list(new, "criteria") {
                        let id = match field(c, "id") {
                            "" => {
                                last += 1;
                                format!("c{last}")
                            }
                            id => id.to_string(),
                        };
                        let of = list(c, "evidence").iter().filter_map(|r| r.as_str());
                        let of = of.filter(|r| s.reqs.iter().any(|q| q == r));
                        criteria.push(PlanCriterion {
                            id,
                            text: field(c, "text").into(),
                            reqs: of.map(String::from).collect(),
                        });
                    }
                    s.criteria = criteria;
                    let q = list(new, "questions").iter().filter_map(|q| q.as_str());
                    s.questions = q.map(String::from).collect();
                    (s.edited, s.status) = (true, "draft".into());
                    s.checks.clear();
                    s.error.clear();
                    let saved = of_plan_story(s);
                    p.last = last;
                    return Ok(saved);
                }
                let Some(t) = p.tests.iter_mut().find(|t| t.id == *id) else {
                    bail!("no item {id}");
                };
                if t.status == "created" {
                    bail!("this test is already in Jira");
                }
                if of_test(&t.test) != *was {
                    bail!(MOVED);
                }
                into_test(new, &mut t.test);
                (t.edited, t.similar, t.status) = (true, None, "draft".into());
                t.error.clear();
                Ok(of_test(&t.test))
            }),
        }
    }

    /// The conversation about a draft for the page: `{on, messages, undo}`. `undo` is the last
    /// change that can be taken back, and whether the draft was edited by hand after it.
    fn conversation(&self, project: &str, on: &On, now: &Value) -> Result<Value> {
        let all = self.store.feedback(project, &on.key())?;
        let knows = self.knowledge_raw(project)?;
        let changed = |m: &Value| !list(m, "changes").is_empty() && m["undone"] != true;
        let undo = all
            .iter()
            .rev()
            .find(|(_, m)| changed(m))
            .map(|(id, m)| json!({"id": id, "edited": m["after"] != *now}));
        let messages: Vec<Value> = all
            .into_iter()
            .map(|(id, mut m)| {
                m["id"] = json!(id);
                if let Some(o) = m.as_object_mut() {
                    o.remove("before");
                    o.remove("after");
                }
                for r in m["remember"].as_array_mut().into_iter().flatten() {
                    let saved = Self::remembers(&knows, field(r, "kind"), field(r, "text"));
                    r["saved"] = json!(saved);
                }
                m
            })
            .collect();
        Ok(json!({"on": on.key(), "messages": messages, "undo": undo}))
    }

    /// The conversation about one draft.
    pub async fn feedback_on(&self, project: &str, on: &str) -> Result<Value> {
        let on = On::parse(on)?;
        let now = self.version_now(project, &on)?;
        self.conversation(project, &on, &now)
    }

    /// The draft as it is now, without asking Jira.
    fn version_now(&self, project: &str, on: &On) -> Result<Value> {
        match on {
            On::Test(id) => {
                let d = self.store.get_draft(*id)?.filter(|d| d.project == project);
                Ok(of_test(&d.ok_or_else(|| anyhow!("no draft {id}"))?.test))
            }
            On::Story(id) => Ok(of_gap(&self.gap(project, id)?["draft"])),
            On::Plan(doc, id) => {
                let p = self.spec_plan(project, doc)?;
                let story = p.stories.iter().find(|s| s.id == *id).map(of_plan_story);
                let test = || p.tests.iter().find(|t| t.id == *id);
                story
                    .or_else(|| test().map(|t| of_test(&t.test)))
                    .ok_or_else(|| anyhow!("no item {id}"))
            }
        }
    }

    /// The reviewer says something about a draft: the AI changes it, or answers.
    pub async fn feedback(&self, project: &str, on: &str, text: &str) -> Result<Value> {
        let text = message(text)?;
        let on = On::parse(on)?;
        let s = self.draft_subject(project, &on).await?;
        let said: Past = self
            .store
            .feedback(project, &on.key())?
            .iter()
            .map(|(_, m)| {
                let of = |f: &str| field(m, f).to_string();
                (of("text"), of("reply"), m["undone"] == true)
            })
            .collect();
        let r = self.revise(project, &s, &said, text, (&[], &[])).await?;
        let now = if r.draft == s.draft {
            r.draft
        } else {
            self.save_version(project, &on, &s.draft, &r.draft, text)
                .await?
        };
        let changes = differences(&s.draft, &now);
        let mut m = json!({
            "at": crate::dates::stamp_exact(), "text": text, "reply": r.reply,
            "changes": changes, "remember": r.remember,
        });
        if !changes.is_empty() {
            m["before"] = s.draft;
            m["after"] = now.clone();
        }
        self.store.add_feedback(project, &on.key(), &m)?;
        self.conversation(project, &on, &now)
    }

    /// Take the last change back. `edited`: also when the draft was edited by hand after it.
    pub async fn undo_feedback(&self, project: &str, on: &str, edited: bool) -> Result<Value> {
        let on = On::parse(on)?;
        let now = self.version_now(project, &on)?;
        let all = self.store.feedback(project, &on.key())?;
        let last = all.into_iter().rev();
        let mut last = last.filter(|(_, m)| m["before"].is_object() && m["undone"] != true);
        let Some((id, mut m)) = last.next() else {
            bail!("nothing to undo");
        };
        if m["after"] != now && !edited {
            bail!("the draft was edited after this change");
        }
        let now = self
            .save_version(project, &on, &now, &m["before"], "")
            .await?;
        m["undone"] = json!(true);
        self.store.update_feedback(id, &m)?;
        self.conversation(project, &on, &now)
    }

    /// Feedback on a bug or NCR that is being written. Nothing is saved: the page has the draft.
    pub async fn revise_report(&self, project: &str, b: &ReportFeedback) -> Result<Value> {
        let text = message(&b.text)?;
        let old = json!({
            "summary": field(&b.draft, "summary"), "steps": list(&b.draft, "steps"),
            "expected": field(&b.draft, "expected"), "actual": field(&b.draft, "actual"),
            "environment": field(&b.draft, "environment"), "severity": field(&b.draft, "severity"),
            "priority": field(&b.draft, "priority"),
        });
        let (test, story, severities, priorities) = tokio::join!(
            self.steps_of(&b.test),
            async {
                match b.story.trim() {
                    "" => String::new(),
                    k => self.told_story(k).await,
                }
            },
            self.severities_of(project, &b.issue_type),
            self.jira.priorities(),
        );
        let priorities = priorities.unwrap_or_default();
        let mut about = String::new();
        if let Ok((t, steps)) = test {
            about.push_str(&format!("THE FAILED TEST\n{}: {}", t.key, t.summary));
            for (n, s) in steps.iter().enumerate() {
                about.push_str(&format!("\n{}. {} → {}", n + 1, s.action, s.expected));
            }
        }
        about.push_str(&format!("\n\nWHAT THE TESTER SAW\n{}", b.happened.trim()));
        if !story.is_empty() {
            about.push_str(&format!("\n\nTHE STORY\n{story}"));
        }
        let or_none = |l: &[String]| match l.is_empty() {
            true => "(none)".to_string(),
            false => l.join(", "),
        };
        about.push_str(&format!(
            "\n\nSEVERITIES (most severe first): {}\nPRIORITIES: {}",
            or_none(&severities),
            or_none(&priorities)
        ));
        let s = Subject {
            kind: Kind::Report,
            draft: old,
            about,
        };
        let said: Past = b
            .said
            .iter()
            .map(|s| (s.text.clone(), s.reply.clone(), s.undone))
            .collect();
        let r = self
            .revise(project, &s, &said, text, (&severities, &priorities))
            .await?;
        Ok(json!({
            "changes": differences(&s.draft, &r.draft), "draft": r.draft,
            "reply": r.reply, "remember": r.remember,
        }))
    }
}

pub(crate) fn message(text: &str) -> Result<&str> {
    let text = text.trim();
    if text.is_empty() {
        bail!("write what to change");
    }
    if text.chars().count() > MAX_MESSAGE {
        bail!("the message is too long (at most {MAX_MESSAGE} characters)");
    }
    Ok(text)
}

fn of_plan_story(s: &crate::specplan::PlanStory) -> Value {
    let one = |c: &PlanCriterion| json!({"id": c.id, "text": c.text, "evidence": c.reqs});
    json!({
        "summary": s.summary, "user_story": s.user_story, "description": s.description,
        "criteria": s.criteria.iter().map(one).collect::<Vec<_>>(), "questions": s.questions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(a: &str, e: &str) -> Value {
        json!({"action": a, "data": "", "expected": e})
    }
    fn test_draft(steps: Vec<Value>) -> Value {
        json!({"title": "Discount is applied", "scenario": "", "type": "functional",
            "priority": "High", "preconditions": "A cart with one product", "steps": steps})
    }
    fn ops(d: &[Value]) -> Vec<String> {
        let one = |c: &Value| match c["op"].as_str() {
            Some(op) => format!("{} {op} {}", field(c, "field"), c["n"]),
            None => field(c, "field").to_string(),
        };
        d.iter().map(one).collect()
    }

    #[test]
    fn what_changed_is_named_by_step() {
        let cart = step("Open the cart page", "The cart shows the product");
        let code = step("Enter the discount code SAVE10", "The code is accepted");
        let total = step("Look at the total amount", "The total is 10 % lower");
        let old = test_draft(vec![cart.clone(), code.clone(), total.clone()]);
        assert!(differences(&old, &old).is_empty());
        // one more in the middle, one in other words
        let press = step("Press Apply in the toolbar", "A spinner is visible");
        let code2 = step(
            "Enter the discount code SAVE10 below the list",
            "The code is accepted",
        );
        let new = test_draft(vec![cart.clone(), code2, press, total.clone()]);
        let d = differences(&old, &new);
        assert_eq!(ops(&d), ["steps changed 2", "steps added 3"]);
        // fewer
        let new = test_draft(vec![cart.clone(), total.clone()]);
        assert_eq!(ops(&differences(&old, &new)), ["steps removed 2"]);
        // another order
        let mut new = test_draft(vec![code.clone(), cart, total]);
        let d = differences(&old, &new);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0]["op"], "moved");
        new["title"] = json!("Another title");
        assert!(ops(&differences(&old, &new)).contains(&"title".to_string()));
    }

    #[test]
    fn other_quotes_are_no_change() {
        let old = test_draft(vec![
            step("Press \"Apply\" in the toolbar", "The code is accepted"),
            step("Look at the total", "It is lower"),
        ]);
        let mut new = old.clone();
        new["steps"][0]["action"] = json!("Press “Apply” in  the toolbar");
        new["steps"][1]["expected"] = json!("It is 10 % lower");
        let d = differences(&old, &quiet(&old, new.clone()));
        assert_eq!(ops(&d), ["steps changed 2"]);
        // unless that was the request
        new["steps"][1] = old["steps"][1].clone();
        let d = differences(&old, &quiet(&old, new));
        assert_eq!(ops(&d), ["steps changed 1"]);
    }

    #[test]
    fn what_the_ai_leaves_out_stays() {
        let old = test_draft(vec![step("Open the cart page", "The cart is shown")]);
        // only the steps came back, with a priority nobody knows
        let r = RevisedTest {
            priority: "urgent!!".into(),
            steps: vec![
                DesignedStep {
                    action: "1. Open the cart page".into(),
                    ..Default::default()
                },
                DesignedStep {
                    action: "Remove the product".into(),
                    expected: "The cart is empty".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let new = revised_test(&old, r);
        assert_eq!(new["title"], old["title"]);
        assert_eq!(new["preconditions"], old["preconditions"]);
        assert_eq!(new["priority"], "High");
        assert_eq!(new["steps"][0]["expected"], "The cart is shown");
        assert_eq!(new["steps"].as_array().unwrap().len(), 2);
        // emptied on purpose
        let r = RevisedTest {
            cleared: vec!["Preconditions".into()],
            ..Default::default()
        };
        let new = revised_test(&old, r);
        assert_eq!(new["preconditions"], "");
        assert_eq!(new["steps"], old["steps"]);
    }

    #[test]
    fn a_changed_criterion_stays_the_same_criterion() {
        let old = json!({"summary": "Save products", "user_story": "", "description": "",
            "criteria": [
                {"id": "c1", "text": "Given a product, when I press the heart, then it is saved", "evidence": ["R1"]},
                {"id": "c2", "text": "Given 50 saved products, when I save one more, then a message says the list is full", "evidence": ["R2"]},
            ], "questions": ["How many products can be saved?"]});
        let r = RevisedStory {
            acceptance_criteria: vec![
                Criterion {
                    text: "Given nobody is signed in, when the heart is pressed, then the sign-in opens".into(),
                    evidence: vec!["R9".into()],
                },
                Criterion {
                    text: "Given 100 saved products, when I save one more, then a message says the list is full".into(),
                    evidence: vec![],
                },
            ],
            ..Default::default()
        };
        let new = revised_story(&old, r, &["R1".into(), "R2".into()]);
        assert_eq!(new["criteria"][1]["id"], "c2");
        assert_eq!(new["criteria"][1]["evidence"], json!(["R2"]));
        // a key nobody gave is no evidence
        assert_eq!(new["criteria"][0]["evidence"], json!([]));
        assert!(new["criteria"][0]["id"].is_null());
        assert_eq!(new["questions"], old["questions"]);
        assert_eq!(new["summary"], "Save products");
    }

    #[test]
    fn drafts_by_name() {
        for s in ["test:12", "story:gabc", "plan:d1:s4"] {
            assert_eq!(On::parse(s).unwrap().key(), s);
        }
        for s in ["", "test:x", "plan:d1", "plan::s1", "story:", "other:1"] {
            assert!(On::parse(s).is_err(), "{s}");
        }
    }
}
