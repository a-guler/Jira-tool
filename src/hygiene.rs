//! The test suite's health (tests that are not linked, not run, failing again and again, flaky,
//! empty, badly named, duplicated or outdated) and which tests are worth automating first.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::LazyLock;

use anyhow::{bail, Result};
use futures::stream::{self, StreamExt};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::complete_read;
use crate::analyzer::{clip, coverage_map, fingerprint, language_rule, Analyzer};
use crate::answer::{self, End, Read, Unread};
use crate::bugs::steps_from_description;
use crate::fit;
use crate::last_results::xray_statuses;
use crate::models::{Issue, TestRun, TestStep};
use crate::release::{failed, is_result, passed};

/// Steps are read from the test tool for at most this many tests with no description.
pub const MAX_STEP_READS: usize = 150;
/// At most this many tests are listed per check.
const MAX_ITEMS: usize = 200;
/// At most this many automation candidates are listed.
const MAX_CANDIDATES: usize = 50;
/// Tests without a recent result that Xray is asked about.
const MAX_ASKED: usize = 1000;
/// The flaky check looks at this many latest results.
const FLAKY_WINDOW: usize = 6;

/// A test's recent results, newest first: (execution, status).
pub type History = Vec<(String, String)>;

/// Each test's results in `execs` (newest execution first), newest first.
pub fn histories(execs: &[(String, Vec<TestRun>)]) -> BTreeMap<String, History> {
    let mut out: BTreeMap<String, History> = BTreeMap::new();
    for (exec, runs) in execs {
        for r in runs {
            if is_result(&r.status) {
                let h = out.entry(r.test.clone()).or_default();
                if !h.iter().any(|(e, _)| e == exec) {
                    h.push((exec.clone(), r.status.clone()));
                }
            }
        }
    }
    out
}

/// The latest results that passed or failed (true: failed); a blocked run says neither.
fn outcomes(h: &History) -> impl Iterator<Item = bool> + '_ {
    let clear = h.iter().filter(|(_, s)| failed(s) || passed(s));
    clear.map(|(_, s)| failed(s)).take(FLAKY_WINDOW)
}

/// How often the result went from passed to failed or back in the latest results.
pub fn flips(h: &History) -> usize {
    let outcomes: Vec<bool> = outcomes(h).collect();
    outcomes.windows(2).filter(|w| w[0] != w[1]).count()
}

/// The latest results all failed, at least twice in a row.
pub fn failing_again(h: &History) -> usize {
    h.iter().take_while(|(_, s)| failed(s)).count()
}

/// Why a test's title says little, if it does.
pub fn title_problem(summary: &str) -> Option<&'static str> {
    static CLONE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*(clone\s*[-:]|copy\s+of\b|kopya(sı)?\b)").unwrap());
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(test(\s*case)?|tc|new\s+test|untitled|todo|tbd|deneme|yeni\s+test|test\s+senaryosu)[\s\-_#.:]*\d*\s*$")
            .unwrap()
    });
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}{2,}").unwrap());
    if CLONE.is_match(summary) {
        Some("Cloned and not renamed")
    } else if PLACEHOLDER.is_match(summary) {
        Some("Placeholder title")
    } else if WORD.find_iter(summary).count() < 3 {
        Some("Too short to describe what is verified")
    } else {
        None
    }
}

/// A title reduced to its words, to find tests with the same title.
pub fn title_key(summary: &str) -> String {
    static CLONE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*(clone\s*[-:]|copy\s+of\b)\s*").unwrap());
    let s = CLONE.replace(summary, "");
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A description with too little in it to run the test from.
fn thin(description: &str) -> bool {
    description.chars().filter(|c| c.is_alphanumeric()).count() < 10
}

/// Labels that say a test is automated already.
pub fn automated(labels: &[String]) -> bool {
    labels.iter().any(|l| {
        let l = l.to_lowercase();
        l.contains("automat") || l.contains("otomasyon") || l.contains("otomatik")
    })
}

/// Labels that put a test in the regression or smoke suite (common misspellings included).
fn regression_label(labels: &[String]) -> bool {
    labels.iter().any(|l| {
        let l = l.to_lowercase();
        l.contains("regres") || l.contains("smoke") || l.contains("sanity")
    })
}

fn high_priority(p: &str) -> bool {
    let p = p.to_lowercase();
    [
        "highest", "high", "critical", "blocker", "urgent", "yüksek", "kritik", "acil",
    ]
    .iter()
    .any(|w| p == *w || p.starts_with(&format!("{w} ")))
        || p == "1"
        || p == "2"
}

/// What a test brings to automation: (score 0-100, reasons). `steps`: None when unknown.
#[allow(clippy::too_many_arguments)]
pub fn automation_score(
    runs: usize,
    in_suite: Option<&str>,
    high: bool,
    steps: Option<usize>,
    flaky: bool,
    stale: bool,
    last_failed: bool,
) -> (i64, Vec<String>) {
    let mut score: i64 = 0;
    let mut why = vec![];
    if runs > 0 {
        score += runs.min(5) as i64 * 8;
        why.push(if runs == 1 {
            "Run in 1 recent execution".to_string()
        } else {
            format!("Run in {runs} recent executions")
        });
    }
    if let Some(why_suite) = in_suite {
        score += 15;
        why.push(why_suite.into());
    }
    if high {
        score += 15;
        why.push("High priority".into());
    }
    match steps {
        Some(n @ 3..=15) => {
            score += 15;
            why.push(format!("{n} clear steps"));
        }
        Some(n) if n > 15 => {
            score += 5;
            why.push(format!("Long ({n} steps): split it first"));
        }
        Some(_) => score += 5,
        None => score += 8,
    }
    if flaky {
        score -= 10;
        why.push("Flaky: determine the cause first".into());
    } else if stale {
        score -= 5;
        why.push("Its story changed since: update it first".into());
    } else if runs > 0 && !last_failed {
        score += 15;
        why.push("Passes reliably".into());
    }
    (score.clamp(0, 100), why)
}

/// Frameworks a script can be drafted for: (id, name, file extension).
pub const FRAMEWORKS: &[(&str, &str, &str)] = &[
    ("playwright-ts", "Playwright (TypeScript)", "spec.ts"),
    ("cypress", "Cypress (JavaScript)", "cy.js"),
    ("pytest-playwright", "pytest + Playwright (Python)", "py"),
    ("selenium-java", "Selenium + JUnit 5 (Java)", "java"),
    ("robot", "Robot Framework", "robot"),
];

pub const AUTOMATION_SYSTEM: &str = "You turn a manual test case into a first draft of an \
automated test, for a tester who will finish it. Write one test file in the framework asked \
for, following its usual conventions.\n\
- One test per manual test, named after it. Each manual step becomes a commented block (\"Step 1: …\") \
with the actions, and its expected result becomes an assertion.\n\
- Never invent URLs, credentials, selectors or test data. Read the base URL from an environment \
variable (BASE_URL) and the credentials from environment variables. Use role or label locators \
when the step names a visible button, field or text; otherwise use a clear placeholder selector \
and mark it with a TODO comment.\n\
- Keep it simple: no page objects, no helpers the file does not define, no retries or waits on \
fixed times.\n\
- code: the whole file. file_name: a file name for it. notes: up to 5 short points the tester \
must check or fill in (selectors marked TODO, test data, preconditions). Comments and notes are \
written in the output language; code identifiers stay in English.\n\
Return JSON only.";

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Script {
    pub code: String,
    pub file_name: String,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl Script {
    /// The code in a model's answer; many models write it in a Markdown fence and not as JSON.
    fn from_answer(text: &str, schema: &Value) -> Result<Read<Self>, Unread> {
        let e = match answer::read(text, schema) {
            Ok(r) => return Ok(r),
            Err(e) => e,
        };
        let t = answer::thoughtless(text);
        // the longest block; a short one may be a command to run
        let mut blocks = vec![];
        let mut rest = t.as_str();
        while let Some((_, after)) = rest.split_once("```") {
            let body = after.split_once('\n').map_or("", |(_, b)| b);
            let (code, next) = body.split_once("```").unwrap_or((body, ""));
            blocks.push((code.trim_end(), body.contains("```")));
            rest = next;
        }
        let longest = blocks.into_iter().max_by_key(|(c, _)| c.len());
        let Some((code, closed)) = longest.filter(|(c, _)| c.lines().count() > 2) else {
            return Err(e);
        };
        Ok(Read {
            value: Self {
                code: code.into(),
                file_name: String::new(),
                notes: vec![],
            },
            end: if closed { End::Complete } else { End::Partial },
        })
    }
}

/// One test's facts for the checks.
struct TestInfo<'a> {
    t: &'a Issue,
    stories: Vec<&'a Issue>,
    history: History,
    steps: Option<usize>,
}

impl Analyzer {
    /// The steps of tests whose description holds none, read from the test tool (at most
    /// [`MAX_STEP_READS`]). Returns the counts found and how many tests could not be read.
    async fn tool_steps(&self, tests: &[&Issue]) -> (HashMap<String, usize>, usize) {
        let jira = &self.jira;
        let keys: Vec<String> = tests
            .iter()
            .take(MAX_STEP_READS)
            .map(|t| t.key.clone())
            .collect();
        let found: Vec<(String, usize)> = stream::iter(keys)
            .map(|k| async move {
                let n = jira.test_steps(&k).await.map(|s| s.len()).unwrap_or(0);
                (k, n)
            })
            .buffer_unordered(6)
            .collect()
            .await;
        (
            found.into_iter().collect(),
            tests.len().saturating_sub(MAX_STEP_READS),
        )
    }

    /// The test suite's health checks and its automation candidates.
    pub async fn test_suite(&self, project: &str) -> Result<Value> {
        let (d, recent) = tokio::join!(
            self.load_sets(project, false),
            self.recent_execution_runs(project, ""),
        );
        let mut d = d?;
        // no longer used: listed, but nothing about them needs attention
        let (old, tests) = {
            let all = std::mem::take(&mut d.tests).into_iter();
            all.partition::<Vec<Issue>, _>(|t| crate::repository::obsolete(&t.labels))
        };
        d.tests = tests;
        let execs = recent.runs;
        let hist = histories(&execs);
        let report = self.store.latest_report(project).ok().flatten();
        let today = crate::dates::today();

        // tests -> their stories (links may be stored on either side)
        let cov = coverage_map(&d.reqs, &d.tests);
        let req_of: HashMap<&str, &Issue> = d.reqs.iter().map(|r| (r.key.as_str(), r)).collect();
        let mut stories_of: HashMap<&str, Vec<&Issue>> = HashMap::new();
        for (story, tests) in &cov {
            for t in tests {
                if let Some(r) = req_of.get(story.as_str()) {
                    stories_of.entry(t.key.as_str()).or_default().push(r);
                }
            }
        }
        let in_set: BTreeSet<&str> = d.members.values().flatten().map(String::as_str).collect();

        // steps: from the description, else from the test tool
        let desc_steps: HashMap<&str, usize> = d
            .tests
            .iter()
            .map(|t| (t.key.as_str(), steps_from_description(&t.description).len()))
            .collect();
        let no_desc: Vec<&Issue> = d
            .tests
            .iter()
            .filter(|t| thin(&t.description) && desc_steps[t.key.as_str()] == 0)
            .collect();
        let (tool, not_read) = self.tool_steps(&no_desc).await;
        // the test tool gave no steps at all while many tests have no description: the steps
        // live where they cannot be read, so "empty" would be a guess
        let steps_readable = tool.values().any(|n| *n > 0) || no_desc.len() * 2 <= d.tests.len();
        let mut notes: Vec<String> = vec![];
        if !steps_readable {
            notes.push(
                "Test steps could not be read from the test tool, so empty tests were not checked."
                    .into(),
            );
        } else if not_read > 0 {
            notes.push(format!(
                "Steps were read for the first {MAX_STEP_READS} tests with no description; {not_read} more were not checked for steps."
            ));
        }
        if let Some(n) = recent.note {
            notes.push(n);
        } else if execs.is_empty() {
            notes.push(
                "No run results were found in the last 120 days, so runs were not checked.".into(),
            );
        }

        let info: Vec<TestInfo> = d
            .tests
            .iter()
            .map(|t| {
                let k = t.key.as_str();
                let steps = match (desc_steps[k], tool.get(k)) {
                    (n, _) if n > 0 => Some(n),
                    (_, Some(n)) if *n > 0 => Some(*n),
                    (_, Some(_)) => Some(0),
                    _ if thin(&t.description) => None,
                    // a description without numbered steps: unknown
                    _ => None,
                };
                TestInfo {
                    t,
                    stories: stories_of.get(k).cloned().unwrap_or_default(),
                    history: hist.get(k).cloned().unwrap_or_default(),
                    steps,
                }
            })
            .collect();

        let stale: Vec<Value> = report
            .as_ref()
            .and_then(|r| r["stale_tests"].as_array().cloned())
            .unwrap_or_default();
        let stale_keys: BTreeSet<String> = stale
            .iter()
            .filter_map(|s| s["test"].as_str().map(String::from))
            .collect();
        // stories the analysis thought an unlinked test may cover: test -> (story, summary)
        let mut maybe: HashMap<String, (String, String, f64)> = HashMap::new();
        if let Some(rep) = &report {
            for r in rep["requirements"].as_array().into_iter().flatten() {
                for p in r["possible_tests"].as_array().into_iter().flatten() {
                    let (Some(t), Some(story)) = (p["key"].as_str(), r["key"].as_str()) else {
                        continue;
                    };
                    let sim = p["similarity"].as_f64().unwrap_or(0.0);
                    if maybe.get(t).is_none_or(|(_, _, s)| sim > *s) {
                        maybe.insert(
                            t.to_string(),
                            (
                                story.to_string(),
                                r["summary"].as_str().unwrap_or_default().to_string(),
                                sim,
                            ),
                        );
                    }
                }
            }
        }

        let item = |t: &Issue, note: String| -> Value {
            json!({"key": t.key, "summary": t.summary, "note": note})
        };
        let mut checks: Vec<(&str, Vec<Value>)> = vec![];

        // not linked to a story; a test of a standard checks its clauses instead
        let of_standard = self.store.tests_of_standards(project).unwrap_or_default();
        let mut v = vec![];
        let loose = |i: &&TestInfo| i.stories.is_empty() && !of_standard.contains(&i.t.key);
        for i in info.iter().filter(loose) {
            let mut it = item(i.t, String::new());
            if let Some((story, summary, _)) = maybe.get(&i.t.key) {
                it["note"] = json!(format!("Likely belongs to {story}: {summary}"));
                it["story"] = json!(story);
            }
            v.push(it);
        }
        checks.push(("unlinked", v));

        // not run lately (tests made in the last week are new, not forgotten)
        let mut v = vec![];
        let mut in_xray: BTreeMap<String, String> = BTreeMap::new();
        if !execs.is_empty() {
            let fresh = |t: &Issue| {
                let created = crate::dates::day(&t.created);
                created.is_some_and(|c| crate::dates::days_between(c, today) < 7)
            };
            let old = info.iter().filter(|i| i.history.is_empty() && !fresh(i.t));
            let old: Vec<&Issue> = old.map(|i| i.t).collect();
            // run earlier, or in an execution that is not among the recent ones
            let keys: Vec<String> = old.iter().take(MAX_ASKED).map(|t| t.key.clone()).collect();
            let known = xray_statuses(self.jira.as_ref(), &keys).await;
            for t in old {
                let last = known.as_ref().and_then(|k| k.get(&t.key));
                let note = match last.map(|s| (s, crate::run_status::kind(s))) {
                    Some((_, "pass")) => "Last result in Xray: passed".to_string(),
                    Some((_, "fail")) => "Last result in Xray: failed".to_string(),
                    Some((s, _)) if is_result(s) => format!("Last result in Xray: {s}"),
                    Some(_) => "Never run".to_string(),
                    None => String::new(),
                };
                v.push(item(t, note));
            }
            in_xray = known.into_iter().flatten().collect();
        }
        checks.push(("not_run", v));

        // failed in the latest runs, again and again
        let mut v = vec![];
        for i in &info {
            let n = failing_again(&i.history);
            if n >= 2 {
                let runs: Vec<&str> = i.history.iter().take(n).map(|(e, _)| e.as_str()).collect();
                v.push(item(
                    i.t,
                    format!("Failed in the last {n} runs: {}", runs.join(", ")),
                ));
            }
        }
        checks.push(("failing", v));

        // flaky: passes and fails in turn
        let mut v = vec![];
        for i in &info {
            if flips(&i.history) >= 2 {
                let seq: Vec<&str> = outcomes(&i.history)
                    .map(|failed| if failed { "✗" } else { "✓" })
                    .collect();
                v.push(item(
                    i.t,
                    format!("Latest results, newest first: {}", seq.join(" ")),
                ));
            }
        }
        checks.push(("flaky", v));

        // empty: no description to run it from and no steps
        let mut v = vec![];
        if steps_readable {
            for i in &info {
                if thin(&i.t.description) && i.steps == Some(0) {
                    v.push(item(i.t, String::new()));
                }
            }
        }
        checks.push(("empty", v));

        // titles that say little
        let mut v = vec![];
        for i in &info {
            if let Some(p) = title_problem(&i.t.summary) {
                v.push(item(i.t, p.into()));
            }
        }
        checks.push(("titles", v));

        // the same title, or tests of one story that say the same thing
        let mut by_title: BTreeMap<String, Vec<&Issue>> = BTreeMap::new();
        for t in &d.tests {
            let k = title_key(&t.summary);
            if !k.is_empty() {
                by_title.entry(k).or_default().push(t);
            }
        }
        let mut v = vec![];
        let mut paired: BTreeSet<(String, String)> = BTreeSet::new();
        for group in by_title.values().filter(|g| g.len() > 1) {
            let first = group[0];
            for t in &group[1..] {
                paired.insert((first.key.clone(), t.key.clone()));
                let mut it = item(t, format!("Same title as {}", first.key));
                it["other"] = json!(first.key);
                v.push(it);
            }
        }
        let (_, dup) = self.sim_thresholds();
        let groups: Vec<&Vec<Issue>> = cov.values().filter(|ts| ts.len() > 1).collect();
        let mut keys: Vec<&Issue> = vec![];
        let mut index: HashMap<&str, usize> = HashMap::new();
        for ts in &groups {
            for t in ts.iter() {
                if !index.contains_key(t.key.as_str()) && keys.len() < 1500 {
                    index.insert(t.key.as_str(), keys.len());
                    keys.push(t);
                }
            }
        }
        if !keys.is_empty() {
            let texts: Vec<String> = keys
                .iter()
                .map(|t| format!("{}\n{}", t.summary, clip(t.description.trim(), 600)))
                .collect();
            let vecs = self.vectors(&texts).await;
            let limit = if vecs.embedded() { dup.max(0.85) } else { 0.8 };
            for ts in &groups {
                for (a, ta) in ts.iter().enumerate() {
                    for tb in &ts[a + 1..] {
                        let (Some(&x), Some(&y)) =
                            (index.get(ta.key.as_str()), index.get(tb.key.as_str()))
                        else {
                            continue;
                        };
                        let pair = (ta.key.clone(), tb.key.clone());
                        if paired.contains(&pair) {
                            continue;
                        }
                        let sim = vecs.sim(x, y);
                        if sim >= limit {
                            paired.insert(pair);
                            let mut it = item(
                                tb,
                                format!(
                                    "Nearly identical to {} ({}% similar)",
                                    ta.key,
                                    (sim * 100.0).round()
                                ),
                            );
                            it["other"] = json!(ta.key);
                            v.push(it);
                        }
                    }
                }
            }
        }
        checks.push(("duplicates", v));

        // their story changed after the test was written
        let summary: HashMap<&str, &str> = d
            .tests
            .iter()
            .map(|t| (t.key.as_str(), t.summary.as_str()))
            .collect();
        let v: Vec<Value> = stale
            .iter()
            .filter_map(|s| {
                let key = s["test"].as_str()?;
                Some(json!({
                    "key": key,
                    "summary": summary.get(key).copied().or(s["test_summary"].as_str()).unwrap_or_default(),
                    "note": format!("Story {} changed {}", s["story"].as_str().unwrap_or_default(),
                        s["changed_at"].as_str().unwrap_or_default().get(..10).unwrap_or_default()),
                    "story": s["story"], "stale": s,
                }))
            })
            .collect();
        checks.push(("stale", v));

        let with_problems = checks
            .iter()
            .flat_map(|(_, v)| v.iter().filter_map(|i| i["key"].as_str()))
            .collect::<BTreeSet<&str>>()
            .len();
        let mut flags: HashMap<String, Vec<&str>> = HashMap::new();
        for (id, v) in &checks {
            for key in v.iter().filter_map(|i| i["key"].as_str()) {
                let of = flags.entry(key.to_string()).or_default();
                if !of.contains(id) {
                    of.push(id);
                }
            }
        }
        let checks: Vec<Value> = checks
            .into_iter()
            .map(|(id, mut v)| {
                let count = v.len();
                v.truncate(MAX_ITEMS);
                json!({"id": id, "count": count, "items": v})
            })
            .collect();

        // automation candidates
        let mut cands: Vec<(i64, Value)> = vec![];
        let mut done = 0;
        for i in &info {
            if automated(&i.t.labels) {
                done += 1;
                continue;
            }
            if i.steps == Some(0) && thin(&i.t.description) {
                continue;
            }
            let runs = i.history.len();
            let in_suite = if regression_label(&i.t.labels) {
                Some("Labelled for regression or smoke runs")
            } else if in_set.contains(i.t.key.as_str()) {
                Some("In a test set")
            } else {
                None
            };
            let high = high_priority(&i.t.priority)
                || i.stories.iter().any(|s| high_priority(&s.priority));
            let flaky = flips(&i.history) >= 2;
            let last_failed = i.history.first().is_some_and(|(_, s)| failed(s));
            let (score, why) = automation_score(
                runs,
                in_suite,
                high,
                i.steps,
                flaky,
                stale_keys.contains(&i.t.key),
                last_failed,
            );
            if score < 20 {
                continue;
            }
            cands.push((
                score,
                json!({
                    "key": i.t.key, "summary": i.t.summary, "score": score, "reasons": why,
                    "steps": i.steps, "runs": runs,
                    "stories": i.stories.iter().map(|s| json!({"key": s.key, "summary": s.summary})).collect::<Vec<_>>(),
                }),
            ));
        }
        cands.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                crate::testsets::key_order(a.1["key"].as_str().unwrap_or_default()).cmp(
                    &crate::testsets::key_order(b.1["key"].as_str().unwrap_or_default()),
                )
            })
        });
        let candidates: Vec<Value> = cands
            .into_iter()
            .take(MAX_CANDIDATES)
            .map(|(_, v)| v)
            .collect();

        // every test in short, and what they are sorted by
        let epics = self.epic_names(&d.reqs).await;
        let last = |t: &Issue| -> Value {
            let seen = hist.get(&t.key).and_then(|h| h.first());
            let status = seen.map(|(_, s)| s).or(in_xray.get(&t.key));
            match status.filter(|s| is_result(s)) {
                Some(s) => json!({"kind": crate::run_status::kind(s), "status": s}),
                None => Value::Null,
            }
        };
        let mut sets_of: HashMap<&str, Vec<&str>> = HashMap::new();
        for (set, tests) in &d.members {
            for t in tests {
                sets_of.entry(t).or_default().push(set);
            }
        }
        let row = |t: &Issue, old: bool| -> Value {
            let stories = stories_of.get(t.key.as_str());
            json!({
                "key": t.key, "summary": t.summary, "priority": t.priority,
                "components": t.components, "labels": t.labels, "last": last(t), "old": old,
                "stories": stories.into_iter().flatten().map(|s| &s.key).collect::<Vec<_>>(),
                "sets": sets_of.get(t.key.as_str()).cloned().unwrap_or_default(),
                "flags": flags.get(&t.key).cloned().unwrap_or_default(),
            })
        };
        let mut all: Vec<Value> = d.tests.iter().map(|t| row(t, false)).collect();
        all.extend(old.iter().map(|t| row(t, true)));
        let stories: serde_json::Map<String, Value> = d
            .reqs
            .iter()
            .map(|r| {
                let v = json!({"summary": r.summary, "components": r.components,
                               "epic": epics.get(&r.parent)});
                (r.key.clone(), v)
            })
            .collect();
        let sets = d
            .sets
            .iter()
            .map(|s| json!({"key": s.key, "name": s.summary, "status": s.status}));

        Ok(json!({
            "project": project,
            "all": all, "stories": stories, "sets": sets.collect::<Vec<_>>(),
            "set_type": d.set_type, "set_note": d.note,
            "folders": crate::repository::folders(&self.store, project)?,
            "tests": d.tests.len(),
            "healthy": d.tests.len().saturating_sub(with_problems),
            "executions": execs.len(),
            "checks": checks,
            "notes": notes,
            "automation": {
                "candidates": candidates,
                "automated": done,
                "frameworks": FRAMEWORKS.iter().map(|(id, name, _)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
            },
            "read_at": crate::store::now(),
        }))
    }

    /// A first draft of an automated test for `test`, in `framework`.
    pub async fn automation_script(
        &self,
        project: &str,
        test: &str,
        framework: &str,
    ) -> Result<Value> {
        let Some((_, fw_name, ext)) = FRAMEWORKS.iter().find(|(id, _, _)| *id == framework) else {
            bail!("unknown framework {framework}");
        };
        let (t, steps) = self.steps_of(test).await?;
        if steps.is_empty() && thin(&t.description) {
            bail!("{} has no steps to automate", t.key);
        }
        let req_types = self.requirement_types_for(project).await;
        let story_keys: Vec<&str> = t
            .links
            .iter()
            .filter(|l| {
                !crate::types::match_types(std::slice::from_ref(&l.issue_type), &req_types)
                    .is_empty()
            })
            .map(|l| l.key.as_str())
            .take(2)
            .collect();
        let stories = if story_keys.is_empty() {
            vec![]
        } else {
            self.jira
                .search(&format!("key in ({})", story_keys.join(", ")), 2)
                .await
                .unwrap_or_default()
        };
        let kn = self.knowledge(project);
        let mut user = format!("Framework: {fw_name}\n\nTEST {}: {}\n", t.key, t.summary);
        if !t.labels.is_empty() {
            user.push_str(&format!("Labels: {}\n", t.labels.join(", ")));
        }
        if steps.is_empty() {
            user.push_str(&format!(
                "Description:\n{}\n",
                fit::text(&t.key, &t.description, fit::TEST)
            ));
        } else {
            let pre = t
                .description
                .lines()
                .take_while(|l| !l.trim_start().starts_with('|'))
                .collect::<Vec<_>>()
                .join("\n");
            // steps read from the description: it holds nothing else worth sending
            let from_description = steps == steps_from_description(&t.description);
            if !from_description && !thin(&pre) {
                user.push_str(&format!(
                    "Description / preconditions:\n{}\n",
                    fit::text(&t.key, &pre, fit::ISSUE)
                ));
            }
            user.push_str("Steps:\n");
            for (n, s) in steps.iter().enumerate() {
                user.push_str(&format!("{}. {}", n + 1, s.action.trim()));
                if !s.data.trim().is_empty() {
                    user.push_str(&format!(" [data: {}]", s.data.trim()));
                }
                if !s.expected.trim().is_empty() {
                    user.push_str(&format!(" -> expected: {}", s.expected.trim()));
                }
                user.push('\n');
            }
        }
        for s in &stories {
            user.push_str(&format!(
                "\nSTORY {}: {}\nAcceptance criteria:\n{}\n",
                s.key,
                s.summary,
                fit::text(&s.key, &s.acceptance_criteria, fit::CRITERIA)
            ));
        }
        if !kn.environment.is_empty() {
            user.push_str(&format!(
                "\nTest environment: {}\n",
                kn.environment.join("; ")
            ));
        }
        let system = format!(
            "{AUTOMATION_SYSTEM}{}{}",
            kn.system_text(),
            language_rule(&self.s.output_language)
        );
        let fp = fingerprint(&[&system, &user]);
        let item = format!("automation:{}:{framework}", t.key);
        if let Some(v) = self.store.cached_result(project, &item, &fp)? {
            return Ok(v);
        }
        let ai = self.ai.as_ref();
        let mut s: Script = complete_read(ai, &system, &user, false, Script::from_answer).await?;
        s.code = strip_fence(&s.code);
        if s.code.trim().is_empty() {
            bail!("the AI wrote no code; try again");
        }
        let base = s
            .file_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        s.file_name = if base.is_empty() {
            format!("{}.{ext}", t.key.to_lowercase().replace('-', "_"))
        } else {
            base
        };
        s.notes.retain(|n| !n.trim().is_empty());
        s.notes.truncate(5);
        let v = json!({
            "test": t.key, "summary": t.summary, "framework": framework, "framework_name": fw_name,
            "code": s.code, "file_name": s.file_name, "notes": s.notes, "steps": steps.len(),
        });
        self.store.put_cached_result(project, &item, &fp, &v)?;
        Ok(v)
    }
}

/// Code without the Markdown fence an AI sometimes puts around it.
fn strip_fence(code: &str) -> String {
    let t = code.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let body = rest.split_once('\n').map(|(_, b)| b).unwrap_or_default();
        return body
            .trim_end()
            .trim_end_matches("```")
            .trim_end()
            .to_string()
            + "\n";
    }
    code.to_string()
}

/// Steps for the demo AI's script (kept here so the demo stays small).
pub fn demo_steps(user: &str) -> Vec<TestStep> {
    let mut steps = vec![];
    for l in user.lines() {
        let Some((n, rest)) = l.split_once(". ") else {
            continue;
        };
        if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let (action, expected) = rest.split_once(" -> expected: ").unwrap_or((rest, ""));
        steps.push(TestStep {
            action: action.into(),
            expected: expected.into(),
            data: String::new(),
        });
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &[&str]) -> History {
        s.iter()
            .enumerate()
            .map(|(n, s)| (format!("E-{n}"), s.to_string()))
            .collect()
    }

    #[test]
    fn runs_tell_flaky_and_failing_tests() {
        let execs = vec![
            (
                "E-3".to_string(),
                vec![
                    TestRun {
                        test: "T-1".into(),
                        status: "PASS".into(),
                    },
                    TestRun {
                        test: "T-2".into(),
                        status: "FAIL".into(),
                    },
                    TestRun {
                        test: "T-3".into(),
                        status: "TODO".into(),
                    },
                ],
            ),
            (
                "E-2".to_string(),
                vec![
                    TestRun {
                        test: "T-1".into(),
                        status: "FAIL".into(),
                    },
                    TestRun {
                        test: "T-2".into(),
                        status: "FAILED".into(),
                    },
                ],
            ),
            (
                "E-1".to_string(),
                vec![TestRun {
                    test: "T-1".into(),
                    status: "PASS".into(),
                }],
            ),
        ];
        let hs = histories(&execs);
        assert!(!hs.contains_key("T-3"), "a test not run yet has no history");
        assert_eq!(flips(&hs["T-1"]), 2);
        assert_eq!(failing_again(&hs["T-1"]), 0);
        assert_eq!(failing_again(&hs["T-2"]), 2);
        assert_eq!(hs["T-2"][0].0, "E-3", "newest first");
        assert_eq!(flips(&h(&["PASS", "PASS", "FAIL", "FAIL"])), 1);
        // a blocked run neither passed nor failed
        let blocked = h(&["PASS", "BLOCKED", "PASS", "BLOCKED"]);
        assert_eq!((flips(&blocked), failing_again(&blocked)), (0, 0));
        // only the latest results count
        assert_eq!(
            flips(&h(&[
                "PASS", "PASS", "PASS", "PASS", "PASS", "PASS", "FAIL", "PASS"
            ])),
            0
        );
    }

    #[test]
    fn titles_that_say_little() {
        assert_eq!(
            title_problem("CLONE - Login with valid credentials"),
            Some("Cloned and not renamed")
        );
        assert_eq!(title_problem("Test 12"), Some("Placeholder title"));
        assert_eq!(title_problem("deneme"), Some("Placeholder title"));
        assert_eq!(
            title_problem("Login"),
            Some("Too short to describe what is verified")
        );
        assert_eq!(title_problem("Login with valid credentials"), None);
        assert_eq!(title_problem("Geçersiz şifre ile giriş"), None);
        assert_eq!(
            title_key("CLONE - Login with valid credentials!"),
            title_key("login  with valid credentials")
        );
    }

    #[test]
    fn automation_scores_follow_the_signals() {
        let (best, why) =
            automation_score(5, Some("In a test set"), true, Some(6), false, false, false);
        assert_eq!(best, 100);
        assert!(why.contains(&"Passes reliably".to_string()));
        let (flaky, why) =
            automation_score(5, Some("In a test set"), true, Some(6), true, false, false);
        assert!(flaky < best);
        assert!(why.iter().any(|w| w.starts_with("Flaky")));
        let (never, _) = automation_score(0, None, false, None, false, false, false);
        assert_eq!(never, 8);
        assert!(automated(&["UI-Automated".into()]));
        assert!(automated(&["otomasyon".into()]));
        assert!(!automated(&["regression".into()]));
        assert!(high_priority("High") && high_priority("1") && !high_priority("Low"));
    }

    #[test]
    fn fenced_code_is_unwrapped() {
        assert_eq!(
            strip_fence("```ts\ntest('a', () => {});\n```"),
            "test('a', () => {});\n"
        );
        assert_eq!(strip_fence("x = 1\n"), "x = 1\n");
        let s = demo_steps("Steps:\n1. Open /login -> expected: form shown\n2. Submit\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].expected, "form shown");
    }
}
