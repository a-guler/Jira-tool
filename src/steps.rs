//! Where a specification or a standard stands on its way from the text to passed tests: six steps
//! with how far each one is, and what can be done now. This is the one place that works it out, so
//! the overview of a project and the page of the document say the same.
//!
//! The steps are no gates: some tests can be in Jira while others are still to be reviewed. A
//! document is finished when everything that applies is in Jira and has passed; a failed test, a
//! changed text or a new edition brings it back into work.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::dates::{day, days_between, Day};
use crate::release::{self, LastRun};
use crate::standards::{Standard, Use};

/// How long a standard that was imported for a project waits there for its chapters to be chosen.
const NEW_FOR: i64 = 30;

/// What the tests of a clause or a requirement show, the worst first.
pub const FAILED: &str = "failed";
pub const PASSED: &str = "passed";
/// Some of its tests have a result, others have none
pub const PARTLY: &str = "partly";
/// Its tests are in Jira, without a result
pub const NOT_RUN: &str = "not_run";
/// Its tests are drafts
pub const DRAFTS: &str = "drafts";
pub const NONE: &str = "none";
/// Its tests have passed, but for an earlier text
pub const CHECK: &str = "check";

/// How the tests of something went, all together. A test: {"key", "result"}.
pub fn state(tests: &[Value]) -> &'static str {
    let results: Vec<Option<&str>> = tests.iter().map(|t| t["result"].as_str()).collect();
    if tests.is_empty() {
        NONE
    } else if results.iter().flatten().any(|r| release::failed(r)) {
        FAILED
    } else if results.iter().all(|r| r.is_some_and(release::passed)) {
        PASSED
    } else if results.iter().any(Option::is_some) {
        PARTLY
    } else if tests.iter().any(|t| t["key"].is_string()) {
        NOT_RUN
    } else {
        DRAFTS
    }
}

/// [`state`] for a text that may have changed: tests that passed for an earlier text say nothing
/// about the text of now.
pub fn state_now(tests: &[Value], as_of_now: bool) -> &'static str {
    match state(tests) {
        PASSED if !as_of_now => CHECK,
        s => s,
    }
}

/// One step: `n` of `of` (0: only a number, or nothing to count).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Step {
    pub id: &'static str,
    pub n: usize,
    pub of: usize,
    pub done: bool,
}

fn step(id: &'static str, n: usize, of: usize, done: bool) -> Step {
    Step { id, n, of, done }
}

/// Something that can be done now. The page has the words and the button for each `what`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Todo {
    pub what: &'static str,
    pub n: usize,
    /// The tests in Jira it is about
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<String>,
    /// The test executions these tests are in
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub executions: Vec<String>,
}

/// What a new version or edition of a document left as it was.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct News {
    /// The edition it takes the place of; empty for a version of the same document
    pub before: String,
    pub changed: usize,
    pub kept: usize,
    pub removed: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Way {
    /// "standard" or "spec"
    pub kind: &'static str,
    pub id: String,
    pub name: String,
    pub title: String,
    /// The step it is at, from 1
    pub step: usize,
    pub steps: Vec<Step>,
    pub now: Vec<Todo>,
    pub finished: bool,
    /// Questions the document leaves open
    pub questions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub news: Option<News>,
    /// Read from a page of Confluence
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub confluence: bool,
}

impl Way {
    fn at(mut self) -> Self {
        let open = self.steps.iter().position(|s| !s.done);
        self.finished = open.is_none();
        self.step = open.map_or(self.steps.len(), |i| i + 1);
        self.news = self.news.filter(|n| !self.finished && n.changed > 0);
        self
    }
}

/// The last results of tests, and the open test executions they wait in.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Results {
    /// The tests that were asked for
    pub asked: BTreeSet<String>,
    pub last: BTreeMap<String, LastRun>,
    /// test → executions that are not finished and have no result of it
    pub open: BTreeMap<String, Vec<String>>,
    pub note: Option<String>,
}

/// The actions about tests in Jira: failed ones, those to plan, and those that wait in a test
/// execution. Returns how many have a result, too.
fn runs(keys: &BTreeSet<String>, r: &Results) -> (usize, Option<Todo>, Vec<Todo>) {
    let result = |k: &String| r.last.get(k).filter(|l| release::is_result(&l.status));
    let ran = keys.iter().filter(|k| result(k).is_some()).count();
    let bad: Vec<String> = keys
        .iter()
        .filter(|k| result(k).is_some_and(|l| release::failed(&l.status)))
        .cloned()
        .collect();
    let failed = (!bad.is_empty()).then(|| Todo {
        what: "failed",
        n: bad.len(),
        tests: bad,
        ..Default::default()
    });
    let left = keys.iter().filter(|k| result(k).is_none()).cloned();
    let (planned, free): (Vec<String>, Vec<String>) = left.partition(|k| r.open.contains_key(k));
    let mut out = vec![];
    if !free.is_empty() {
        out.push(Todo {
            what: "run",
            n: free.len(),
            tests: free,
            ..Default::default()
        });
    }
    if !planned.is_empty() {
        let its: BTreeSet<&String> = planned.iter().flat_map(|k| &r.open[k]).collect();
        out.push(Todo {
            what: "running",
            n: planned.len(),
            executions: its.into_iter().cloned().collect(),
            tests: planned,
        });
    }
    (ran, failed, out)
}

fn todo(what: &'static str, n: usize) -> Option<Todo> {
    (n > 0).then(|| Todo {
        what,
        n,
        ..Default::default()
    })
}

/// The tests of a standard as its conformance matrix has them, each once.
fn tests_of(matrix: &Value) -> Vec<&Value> {
    let all = ["rows", "whole"].into_iter();
    let rows = all.filter_map(|k| matrix[k].as_array()).flatten();
    let tests = rows.filter_map(|r| r["tests"].as_array()).flatten();
    let mut seen = BTreeSet::new();
    let id = |t: &Value| match t["draft"].as_i64() {
        Some(d) => format!("draft {d}"),
        None => t["key"].as_str().unwrap_or_default().to_string(),
    };
    tests.filter(|t| seen.insert(id(t))).collect()
}

fn keys_of(tests: &[&Value]) -> BTreeSet<String> {
    let keys = tests.iter().filter_map(|t| t["key"].as_str());
    keys.map(String::from).collect()
}

/// The steps of a standard, from its conformance matrix.
pub fn of_standard(s: &Standard, u: &Use, matrix: &Value, r: &Results) -> Way {
    let list = |k: &str| matrix[k].as_array().cloned().unwrap_or_default();
    let (rows, whole) = (list("rows"), list("whole"));
    let count = |f: &dyn Fn(&Value) -> bool| rows.iter().filter(|r| f(r)).count();
    let tests = tests_of(matrix);
    let keys = keys_of(&tests);
    let status = |of: &[&str]| {
        let its = tests.iter().filter_map(|t| t["status"].as_str());
        its.filter(|s| of.contains(s)).count()
    };
    let (drafts, approved) = (status(&["draft"]), status(&["approved", "failed"]));
    let (all, in_jira) = (tests.len(), all_in(&tests));
    let (none, changed) = (
        count(&|r| r["state"] == NONE),
        count(&|r| r["changed"] == true),
    );
    let passed = count(&|r| r["state"] == PASSED);
    let whole_ok = whole.iter().all(|r| r["state"] == PASSED);
    let (ran, failed, more) = runs(&keys, r);
    let some = all > 0;
    let mut now = vec![];
    if rows.is_empty() {
        now.extend(todo("scope", 1));
    } else {
        now.extend(failed);
        now.extend(todo("design", none));
        now.extend(todo("changed", changed));
        now.extend(todo("review", drafts));
        now.extend(todo("add", approved));
        now.extend(more);
    }
    let applies: BTreeSet<&str> = rows.iter().filter_map(|r| r["chapter"].as_str()).collect();
    let steps = vec![
        step("scope", applies.len(), 0, !rows.is_empty()),
        step(
            "design",
            all,
            0,
            some && none == 0 && changed == 0 && !rows.is_empty(),
        ),
        step("review", all - drafts, all, some && drafts == 0),
        step("add", in_jira, all, some && in_jira == all),
        step("run", ran, all, some && ran == all),
        step(
            "result",
            passed,
            rows.len(),
            passed == rows.len() && whole_ok && !rows.is_empty(),
        ),
    ];
    Way {
        kind: "standard",
        id: s.id.clone(),
        name: s.name.clone(),
        title: s.title.clone(),
        steps,
        now,
        questions: u.questions.iter().filter(|q| q.answer.is_empty()).count(),
        news: u.before.as_ref().map(|b| News {
            before: b.name.clone(),
            changed: b.changed,
            kept: b.kept,
            removed: 0,
        }),
        ..Default::default()
    }
    .at()
}

fn all_in(tests: &[&Value]) -> usize {
    tests.iter().filter(|t| t["key"].is_string()).count()
}

/// What a specification and its plan hold, counted (see [`crate::specplan`]).
#[derive(Clone, Debug, Default)]
pub struct SpecCounts {
    pub requirements: usize,
    /// Compared with the stories already
    pub checked: usize,
    /// Neither a story in Jira nor a draft describes them
    pub without_story: usize,
    /// Described by a story, without any test
    pub without_test: usize,
    /// Drafts written, and those among them that wait for a review
    pub stories: usize,
    pub stories_open: usize,
    pub tests: usize,
    pub tests_open: usize,
    /// Drafts whose requirement has another text now
    pub outdated: usize,
    /// Drafts that can be created in Jira now, and those that were
    pub ready: usize,
    pub created: usize,
    pub questions: usize,
}

/// The steps of a specification. `rows`: its requirements with "state" ([`state`]) and "tests".
pub fn of_spec(doc: &Value, c: &SpecCounts, rows: &[Value], r: &Results) -> Way {
    let tests: Vec<&Value> = rows
        .iter()
        .filter_map(|r| r["tests"].as_array())
        .flatten()
        .collect();
    let keys = keys_of(&tests);
    let (ran, failed, more) = runs(&keys, r);
    let passed = rows.iter().filter(|r| r["state"] == PASSED).count();
    let unchecked = c.requirements - c.checked;
    // tests that are written and not in Jira yet
    let planned = (c.tests + c.stories).saturating_sub(c.created);
    let waiting = tests
        .iter()
        .filter(|t| !t["key"].is_string())
        .filter_map(|t| t["id"].as_str())
        .collect::<BTreeSet<_>>()
        .len();
    let some = c.requirements > 0;
    let stories = some && unchecked == 0 && c.without_story == 0 && c.stories_open == 0;
    let tested = some && c.without_story == 0 && c.without_test == 0 && c.tests_open == 0;
    let mut now = vec![];
    now.extend(failed);
    // what the AI can go on with: one of them at a time, as each needs the one before
    now.extend(todo("check", unchecked));
    if unchecked == 0 {
        now.extend(todo("stories", c.without_story));
    }
    now.extend(todo("changed", c.outdated));
    now.extend(todo("review_stories", c.stories_open));
    if unchecked == 0 && c.without_story == 0 {
        now.extend(todo("tests", c.without_test));
    }
    now.extend(todo("review", c.tests_open));
    now.extend(todo("add", c.ready));
    now.extend(more);
    let steps = vec![
        step("reqs", c.checked, c.requirements, some && unchecked == 0),
        step(
            "stories",
            c.stories - c.stories_open,
            c.stories,
            stories && c.outdated == 0,
        ),
        step(
            "tests",
            c.tests - c.tests_open,
            c.tests,
            tested && stories && c.outdated == 0,
        ),
        step(
            "add",
            c.created,
            c.stories + c.tests,
            tested && stories && planned == 0,
        ),
        step(
            "run",
            ran,
            keys.len() + waiting,
            !keys.is_empty() && waiting == 0 && ran == keys.len(),
        ),
        step("result", passed, rows.len(), some && passed == rows.len()),
    ];
    let ch = &doc["changes"];
    let n = |k: &str| ch[k].as_u64().unwrap_or(0) as usize;
    let changed = n("new") + n("changed");
    Way {
        kind: "spec",
        id: doc["id"].as_str().unwrap_or_default().into(),
        name: doc["name"].as_str().unwrap_or_default().into(),
        steps,
        now,
        questions: c.questions,
        news: ch.is_object().then(|| News {
            before: String::new(),
            changed: changed + n("removed"),
            kept: c.requirements.saturating_sub(changed),
            removed: n("removed"),
        }),
        confluence: doc["source"]["url"].is_string(),
        ..Default::default()
    }
    .at()
}

/// Standards of the library that are there, by id.
type Library = BTreeSet<String>;

/// Whether a project works with a standard: chapters of it apply, or it was imported for the
/// project a short time ago and nobody has chosen them yet.
fn in_use(s: &Standard, u: &Use, library: &Library, today: Day) -> bool {
    let age = day(&s.added_at).map(|d| days_between(d, today));
    let new = age.is_none_or(|a| a.abs() <= NEW_FOR);
    // a newer edition is used in its place
    !library.contains(&u.replaced) && (u.applies() || (!u.ways.is_empty() && new))
}

impl Analyzer {
    /// The last results of these tests, and the open test executions in which they wait.
    pub async fn results_of(&self, project: &str, keys: &[String]) -> Results {
        if keys.is_empty() {
            return Results::default();
        }
        let (last, note) = self.last_results(project, keys).await;
        // the same executions as just read
        let recent = self.recent_execution_runs(project, "").await;
        let wanted: BTreeSet<&String> = keys.iter().collect();
        let mut open: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (execution, runs) in &recent.runs {
            if recent.done.contains(execution) {
                continue;
            }
            let waits = |s: &str| matches!(crate::run_status::kind(s), "todo" | "executing");
            for r in runs.iter().filter(|r| waits(&r.status)) {
                if wanted.contains(&r.test) {
                    open.entry(r.test.clone())
                        .or_default()
                        .push(execution.clone());
                }
            }
        }
        Results {
            asked: keys.iter().cloned().collect(),
            last,
            open,
            note,
        }
    }

    /// The tests of each story, as the last analysis found them.
    pub(crate) fn tests_by_story(
        &self,
        project: &str,
        wanted: bool,
    ) -> Result<HashMap<String, Vec<String>>> {
        if !wanted {
            return Ok(HashMap::new());
        }
        let report = self.store.latest_report(project)?.unwrap_or_default();
        let rows = report["requirements"].as_array().into_iter().flatten();
        let tests = |r: &Value| -> Vec<String> {
            let l = r["linked_tests"].as_array().into_iter().flatten();
            l.filter_map(|t| t.as_str().map(String::from)).collect()
        };
        let of = rows.filter_map(|r| Some((r["key"].as_str()?.to_string(), tests(r))));
        Ok(of.collect())
    }

    /// The tests in Jira that the documents of a project are about.
    pub fn document_tests(&self, project: &str, today: Day) -> Result<Vec<String>> {
        let none = Results::default();
        let mut keys = BTreeSet::new();
        for d in self.documents(project, &none, today)? {
            keys.extend(d.1);
        }
        Ok(keys.into_iter().collect())
    }

    /// Where each document of a project stands, with its tests in Jira.
    fn documents(
        &self,
        project: &str,
        r: &Results,
        today: Day,
    ) -> Result<Vec<(Way, BTreeSet<String>)>> {
        let mut out = vec![];
        let docs = self.spec_docs(project)?;
        let linked = self.tests_by_story(project, !docs.is_empty())?;
        for d in docs {
            let (way, rows) = self.spec_way(project, &d, &linked, r)?;
            let tests = rows.iter().filter_map(|r| r["tests"].as_array()).flatten();
            out.push((way, keys_of(&tests.collect::<Vec<_>>())));
        }
        for s in self.standards_in_use(project, today)? {
            let u = self.store.the_use(project, &s.id)?;
            let m = self.store.matrix(project, &s.id, &r.last)?;
            let tests = keys_of(&tests_of(&m));
            out.push((of_standard(&s, &u, &m, r), tests));
        }
        Ok(out)
    }

    /// The standards of the library that a project works with.
    pub fn standards_in_use(&self, project: &str, today: Day) -> Result<Vec<Standard>> {
        let all = self.store.all_standards()?;
        let library: Library = all.iter().map(|s| s.id.clone()).collect();
        let mut out = vec![];
        for s in all {
            if in_use(&s, &self.store.the_use(project, &s.id)?, &library, today) {
                out.push(s);
            }
        }
        Ok(out)
    }

    /// Where the documents of a project stand, for its overview.
    pub fn documents_view(&self, project: &str, r: &Results, today: Day) -> Result<Value> {
        let all = self.documents(project, r, today)?;
        let (done, open): (Vec<Way>, Vec<Way>) =
            all.into_iter().map(|d| d.0).partition(|w| w.finished);
        Ok(json!({ "documents": open, "finished": done.len(), "done": done, "note": r.note }))
    }

    /// Where one document stands. A specification comes with what the tests of each requirement
    /// show ("rows").
    pub fn document_view(
        &self,
        project: &str,
        kind: &str,
        id: &str,
        r: &Results,
    ) -> Result<Option<Value>> {
        let mut v = match kind {
            "spec" => {
                let Some(d) = self.spec_docs(project)?.into_iter().find(|d| d["id"] == id) else {
                    return Ok(None);
                };
                let linked = self.tests_by_story(project, true)?;
                let (way, rows) = self.spec_way(project, &d, &linked, r)?;
                let mut v = json!(way);
                v["rows"] = json!(rows);
                v
            }
            _ => {
                let s = self.store.the_standard(id)?;
                let u = self.store.the_use(project, id)?;
                let m = self.store.matrix(project, id, &r.last)?;
                json!(of_standard(&s, &u, &m, r))
            }
        };
        v["note"] = json!(r.note);
        Ok(Some(v))
    }

    /// The tests in Jira of one document.
    pub fn tests_of_document(&self, project: &str, kind: &str, id: &str) -> Result<Vec<String>> {
        let none = Results::default();
        let keys = match kind {
            "spec" => {
                let docs = self.spec_docs(project)?;
                let Some(d) = docs.iter().find(|d| d["id"] == id) else {
                    return Ok(vec![]);
                };
                let linked = self.tests_by_story(project, true)?;
                let rows = self.spec_way(project, d, &linked, &none)?.1;
                let tests = rows.iter().filter_map(|r| r["tests"].as_array()).flatten();
                keys_of(&tests.collect::<Vec<_>>())
            }
            _ => keys_of(&tests_of(&self.store.matrix(project, id, &none.last)?)),
        };
        Ok(keys.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Results of tests in Jira, and tests that wait in a test execution.
    fn results(last: &[(&str, &str)], open: &[(&str, &str)]) -> Results {
        let run = |s: &str| LastRun {
            status: s.into(),
            execution: "P-90".into(),
            ..Default::default()
        };
        Results {
            last: last.iter().map(|(k, s)| (k.to_string(), run(s))).collect(),
            open: open
                .iter()
                .map(|(k, x)| (k.to_string(), vec![x.to_string()]))
                .collect(),
            ..Default::default()
        }
    }

    fn now(w: &Way) -> Vec<(&str, usize)> {
        w.now.iter().map(|t| (t.what, t.n)).collect()
    }

    fn done(w: &Way) -> String {
        let l = w.steps.iter().map(|s| if s.done { 'x' } else { '.' });
        l.collect()
    }

    fn standard(rows: Value, r: &Results) -> Way {
        let u: Use = serde_json::from_value(json!({})).unwrap();
        let s = Standard {
            name: "XS-1".into(),
            ..Default::default()
        };
        of_standard(&s, &u, &json!({"rows": rows, "whole": []}), r)
    }

    /// A clause with its tests: "draft", "approved", or a key in Jira with its result.
    fn clause(n: i64, tests: &[&str], r: &Results) -> Value {
        let tests: Vec<Value> = tests
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let id = n * 10 + i as i64;
                match t.starts_with("P-") {
                    false => json!({"draft": id, "status": t, "key": null, "result": null}),
                    true => json!({"draft": id, "status": "published", "key": t,
                                   "result": r.last.get(*t).map(|l| &l.status)}),
                }
            })
            .collect();
        json!({"item": n, "chapter": "4", "state": state(&tests), "tests": tests, "changed": false})
    }

    #[test]
    fn a_standard_goes_on_with_a_part_of_its_tests() {
        let none = Results::default();
        let w = standard(json!([]), &none);
        assert_eq!((w.step, now(&w)), (1, vec![("scope", 1)]));

        // nothing has to wait: one test is in Jira, one approved, one to review, one missing
        let rows = json!([
            clause(1, &["P-1"], &none),
            clause(2, &["approved"], &none),
            clause(3, &["draft"], &none),
            clause(4, &[], &none)
        ]);
        let w = standard(rows, &none);
        let all = vec![("design", 1), ("review", 1), ("add", 1), ("run", 1)];
        assert_eq!((w.step, now(&w), done(&w).as_str()), (2, all, "x....."));
        let at = |i: usize| (w.steps[i].n, w.steps[i].of);
        assert_eq!(
            (at(2), at(3), at(4), at(5)),
            ((2, 3), (1, 3), (0, 3), (0, 4))
        );
    }

    #[test]
    fn a_failed_test_or_a_changed_clause_brings_a_standard_back() {
        let passed = results(&[("P-1", "PASS"), ("P-2", "PASS")], &[]);
        let rows = |r: &Results| vec![clause(1, &["P-1"], r), clause(2, &["P-2"], r)];
        let w = standard(json!(rows(&passed)), &passed);
        assert_eq!((w.finished, w.step, done(&w).as_str()), (true, 6, "xxxxxx"));
        assert!(w.now.is_empty());

        let failed = results(&[("P-1", "PASS"), ("P-2", "FAIL")], &[]);
        let w = standard(json!(rows(&failed)), &failed);
        assert_eq!(
            (w.finished, w.step, done(&w).as_str()),
            (false, 6, "xxxxx.")
        );
        assert_eq!(w.now[0].tests, ["P-2"]);

        let mut l = rows(&passed);
        l[0]["changed"] = json!(true);
        l[0]["state"] = json!(state_now(l[0]["tests"].as_array().unwrap(), false));
        let w = standard(json!(l), &passed);
        assert_eq!(
            (w.finished, w.step, now(&w)),
            (false, 2, vec![("changed", 1)])
        );
        assert_eq!(w.steps[5].n, 1);

        // one of them waits in a test execution, the other is in none
        let open = results(&[], &[("P-2", "P-91")]);
        let w = standard(json!(rows(&open)), &open);
        assert_eq!(now(&w), [("run", 1), ("running", 1)]);
        assert_eq!(w.now[1].executions, ["P-91"]);
    }

    /// Requirements with the keys of their tests.
    fn rows(tests: &[&[&str]], r: &Results) -> Vec<Value> {
        let of = |l: &&[&str]| {
            let l = l.iter();
            let l = l.map(|k| json!({"key": k, "result": r.last.get(*k).map(|x| &x.status)}));
            let l: Vec<Value> = l.collect();
            json!({"state": state(&l), "tests": l})
        };
        tests.iter().map(of).collect()
    }

    #[test]
    fn a_specification_does_one_kind_of_drafting_at_a_time() {
        let none = Results::default();
        let doc = json!({"id": "d1", "name": "Rules.pdf"});
        let mut c = SpecCounts {
            requirements: 4,
            ..Default::default()
        };
        let w = of_spec(&doc, &c, &rows(&[&[], &[], &[], &[]], &none), &none);
        assert_eq!((w.step, now(&w)), (1, vec![("check", 4)]));
        assert!(w.news.is_none());

        c.checked = 4;
        c.without_story = 2;
        c.without_test = 1;
        let w = of_spec(&doc, &c, &rows(&[&[], &[], &[], &[]], &none), &none);
        assert_eq!((w.step, now(&w)), (2, vec![("stories", 2)]));

        // stories written, one of them to review, one approved and ready for Jira
        c = SpecCounts {
            stories: 2,
            stories_open: 1,
            ready: 1,
            without_story: 0,
            ..c
        };
        let w = of_spec(&doc, &c, &rows(&[&[], &[], &[], &[]], &none), &none);
        let all = vec![("review_stories", 1), ("tests", 1), ("add", 1)];
        assert_eq!((w.step, now(&w)), (2, all));
        assert_eq!((w.steps[3].n, w.steps[3].of), (0, 2));
    }

    #[test]
    fn a_new_version_of_a_finished_specification_names_what_changed() {
        let r = results(&[("P-1", "PASS"), ("P-2", "PASS")], &[]);
        let doc = json!({"id": "d1", "name": "Rules.pdf",
                         "changes": {"new": 1, "changed": 1, "removed": 1}});
        let c = SpecCounts {
            requirements: 2,
            checked: 2,
            ..Default::default()
        };
        let all = rows(&[&["P-1"], &["P-2"]], &r);
        let w = of_spec(&doc, &c, &all, &r);
        // everything has passed for the new text, too: the change is no news any more
        assert_eq!((w.finished, w.step, w.news.clone()), (true, 6, None));

        // two requirements are new or changed and not compared with the stories yet
        let c = SpecCounts {
            requirements: 3,
            checked: 1,
            outdated: 1,
            ..Default::default()
        };
        let mut all = rows(&[&["P-1"], &["P-2"], &[]], &r);
        all[1]["state"] = json!(CHECK);
        let w = of_spec(&doc, &c, &all, &r);
        assert_eq!((w.step, now(&w)), (1, vec![("check", 2), ("changed", 1)]));
        assert_eq!((w.steps[5].n, w.steps[5].of), (1, 3));
        let news = w.news.unwrap();
        assert_eq!((news.changed, news.kept, news.removed), (3, 1, 1));

        let bad = results(&[("P-1", "PASS"), ("P-2", "FAIL")], &[]);
        let w = of_spec(&doc, &c, &rows(&[&["P-1"], &["P-2"], &[]], &bad), &bad);
        assert_eq!(w.now[0].what, "failed");
    }
}
