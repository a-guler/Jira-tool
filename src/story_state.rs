//! Where a story stands on its way from its text to passed tests, and the one thing it needs next.
//!
//! Text → Tests → Run → Passed, with the ways back: the text changed after the tests were written,
//! a test failed and waits for the fix of its NCR or bug, the fix is there and the test runs again.
//! It is worked out here only, so that every page says the same about a story.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::analyzer::Analyzer;
use crate::models::Issue;
use crate::release::LastRun;

/// An NCR or bug that explains why a test failed.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Problem {
    pub key: String,
    pub summary: String,
    pub ncr: bool,
    pub open: bool,
    /// The day it was opened
    pub since: String,
    /// When it was resolved, as Jira gives it; empty: not known
    #[serde(skip)]
    pub closed: String,
}

/// A test of the story with its last result.
#[derive(Clone, Debug, Default)]
pub struct TestNow {
    pub key: String,
    /// pass, fail, other (blocked, aborted); empty: it has no result
    pub result: String,
    /// The day of that result, and when its execution was created; empty: not known
    pub day: String,
    pub started: String,
    pub execution: String,
    /// An open execution in which it still has to be run
    pub waits_in: String,
    /// The NCRs and bugs linked with the test
    pub problems: Vec<Problem>,
}

/// All that says where a story stands.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// The story has acceptance criteria.
    pub criteria: bool,
    /// Open questions, where the check of its text says that no tests can be written from it yet
    pub questions: usize,
    /// The day its text changed; empty: it did not since the app knows it
    pub changed: String,
    /// The tests that were edited before that change
    pub check: Vec<String>,
    /// Test drafts to review, and approved ones that are not in Jira yet
    pub drafts: usize,
    pub approved: usize,
    /// Tests look like they cover it, and none is linked.
    pub unlinked: bool,
    pub tests: Vec<TestNow>,
    /// The NCRs and bugs linked with the story itself
    pub problems: Vec<Problem>,
}

/// What a story needs: one thing, with what is needed to do it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Need {
    /// retest, check, report, run, review, publish, link, criteria, ask, draft, wait; empty:
    /// nothing
    pub act: &'static str,
    pub n: usize,
    pub tests: Vec<String>,
    /// The execution where it is done, or where the test failed
    pub execution: String,
    /// The NCRs and bugs it is about: those it waits for, those that are fixed, or those that were
    /// closed before the test failed (again)
    pub problems: Vec<Problem>,
    /// The day the text changed
    pub at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct State {
    /// ok, changed, missing
    pub text: &'static str,
    /// ok, check, none
    pub tests: &'static str,
    /// ok, part, failed, none
    pub run: &'static str,
    /// passed, fixed, none
    pub end: &'static str,
    /// "now": something to do, "wait": waiting for a fix, "": nothing
    pub view: &'static str,
    pub need: Need,
    /// Open NCRs and bugs of a story whose tests all passed: they do not take the results back
    pub noted: Vec<Problem>,
    /// More tests were drafted for it, and are to be reviewed
    pub drafts: usize,
}

/// What a failed test says once its NCRs and bugs are looked at.
enum After {
    /// Nobody reported it yet; with the NCRs and bugs that were closed before it failed.
    New(Vec<Problem>),
    Waits(Vec<Problem>),
    Fixed(Vec<Problem>),
}

/// The problem was resolved after the test failed. Where that is not known it is taken so: the
/// problem was opened because of the failure.
fn fixed_since(p: &Problem, t: &TestNow) -> bool {
    use crate::dates::{day, time};
    // run again after the fix, and failed again
    if matches!((time(&t.started), time(&p.closed)), (Some(run), Some(fix)) if run > fix) {
        return false;
    }
    !matches!((day(&t.day), day(&p.closed)), (Some(failed), Some(fix)) if fix < failed)
}

fn after(t: &TestNow, of_story: &[Problem]) -> After {
    let own = match t.problems.is_empty() {
        true => of_story,
        false => &t.problems,
    };
    let (open, closed): (Vec<Problem>, Vec<Problem>) = own.iter().cloned().partition(|p| p.open);
    if !open.is_empty() {
        return After::Waits(open);
    }
    let (fixed, old): (Vec<Problem>, Vec<Problem>) =
        closed.into_iter().partition(|p| fixed_since(p, t));
    match fixed.is_empty() {
        true => After::New(old),
        false => After::Fixed(fixed),
    }
}

/// The execution all of these tests have in common; empty: there is none.
fn same(mut of: impl Iterator<Item = String>) -> String {
    let first = of.next().unwrap_or_default();
    match of.all(|e| e == first) {
        true => first,
        false => String::new(),
    }
}

fn add(all: &mut Vec<Problem>, more: Vec<Problem>) {
    for p in more {
        if !all.iter().any(|a| a.key == p.key) {
            all.push(p);
        }
    }
}

/// Where the story stands.
pub fn state(f: &Facts) -> State {
    let has = !f.tests.is_empty();
    let of = |r: &str| f.tests.iter().filter(|t| t.result == r).count();
    let (passed, failed) = (of("pass"), of("fail"));
    // failed and blocked tests, by what is known of the reason; those without a result
    let (mut new, mut waits, mut fixed, mut todo) = (vec![], vec![], vec![], vec![]);
    let (mut open, mut closed, mut before) = (vec![], vec![], vec![]);
    for t in &f.tests {
        match t.result.as_str() {
            "pass" => {}
            "fail" | "other" => match after(t, &f.problems) {
                After::Waits(p) => {
                    add(&mut open, p);
                    waits.push(t);
                }
                After::Fixed(p) => {
                    add(&mut closed, p);
                    fixed.push(t);
                }
                // a blocked test shows no failure: it is still to be run
                After::New(_) if t.result == "other" => todo.push(t),
                After::New(old) => {
                    add(&mut before, old);
                    new.push(t);
                }
            },
            _ => todo.push(t),
        }
    }
    let keys = |l: &[&TestNow]| l.iter().map(|t| t.key.clone()).collect::<Vec<_>>();
    let open_run = |l: &[&TestNow]| same(l.iter().map(|t| t.waits_in.clone()));
    let need = |act, n| Need {
        act,
        n,
        ..Default::default()
    };
    let need = if !has {
        match f {
            _ if f.drafts > 0 => need("review", f.drafts),
            _ if f.approved > 0 => need("publish", f.approved),
            _ if f.unlinked => need("link", 0),
            _ if !f.criteria => need("criteria", 0),
            _ if f.questions > 0 => need("ask", f.questions),
            _ => need("draft", 0),
        }
    } else if !f.check.is_empty() {
        Need {
            tests: f.check.clone(),
            at: f.changed.clone(),
            ..need("check", f.check.len())
        }
    } else if !fixed.is_empty() {
        Need {
            tests: keys(&fixed),
            execution: open_run(&fixed),
            problems: closed,
            ..need("retest", fixed.len())
        }
    } else if !new.is_empty() {
        Need {
            tests: keys(&new),
            execution: same(new.iter().map(|t| t.execution.clone())),
            problems: before,
            ..need("report", new.len())
        }
    } else if !todo.is_empty() {
        Need {
            tests: keys(&todo),
            execution: open_run(&todo),
            ..need("run", todo.len())
        }
    } else if !waits.is_empty() {
        Need {
            tests: keys(&waits),
            execution: same(waits.iter().map(|t| t.execution.clone())),
            problems: open,
            ..need("wait", waits.len())
        }
    } else if f.drafts > 0 {
        need("review", f.drafts)
    } else if f.approved > 0 {
        need("publish", f.approved)
    } else {
        Need::default()
    };
    // a report of a test is linked with its story as well
    let noted = match has && passed == f.tests.len() {
        true => f.problems.iter().filter(|p| p.open).cloned().collect(),
        false => vec![],
    };
    State {
        noted,
        text: match () {
            _ if !f.check.is_empty() => "changed",
            _ if !f.criteria || f.questions > 0 => "missing",
            _ => "ok",
        },
        tests: match () {
            _ if !has => "none",
            _ if !f.check.is_empty() => "check",
            _ => "ok",
        },
        run: match () {
            _ if failed > 0 => "failed",
            _ if !has || f.tests.iter().all(|t| t.result.is_empty()) => "none",
            _ if passed == f.tests.len() => "ok",
            _ => "part",
        },
        end: match () {
            _ if has && passed == f.tests.len() => "passed",
            _ if need.act == "retest" => "fixed",
            _ => "none",
        },
        view: match need.act {
            "" => "",
            "wait" => "wait",
            _ => "now",
        },
        need,
        drafts: f.drafts,
    }
}

/// The keys of the issues linked with `i` whose type fits, once each.
fn linked(i: &Issue, fits: impl Fn(&str) -> bool) -> BTreeSet<String> {
    let fit = i.links.iter().filter(|l| fits(&l.issue_type));
    fit.map(|l| l.key.clone()).collect()
}

/// The issue types that are NCRs; bugs are known by their names.
pub struct Kinds {
    /// In small letters
    pub ncr_types: BTreeSet<String>,
}

impl Kinds {
    fn is_ncr(&self, issue_type: &str) -> bool {
        self.ncr_types.contains(&issue_type.to_lowercase())
    }
    fn is_problem(&self, issue_type: &str) -> bool {
        crate::bugs::is_bug_name(issue_type) || self.is_ncr(issue_type)
    }
    /// The keys of the NCRs and bugs linked with an issue.
    pub fn problems_of(&self, i: &Issue) -> BTreeSet<String> {
        let of = i.all_links().filter(|l| self.is_problem(&l.issue_type));
        of.map(|l| l.key.clone()).collect()
    }
    /// Those of them that were read.
    pub fn read(&self, i: &Issue, issues: &BTreeMap<String, Issue>) -> Vec<Problem> {
        let of = self.problems_of(i).into_iter();
        of.filter_map(|k| issues.get(&k))
            .map(|p| Problem {
                key: p.key.clone(),
                summary: p.summary.clone(),
                ncr: self.is_ncr(&p.issue_type),
                open: !p.done,
                since: p.created.get(..10).unwrap_or_default().to_string(),
                // closed by a status of the team's own, Jira may not say when: not later than
                // its last change
                closed: match p.resolved.is_empty() && p.done {
                    true => p.updated.clone(),
                    false => p.resolved.clone(),
                },
            })
            .collect()
    }
}

/// A test that failed, with the execution it failed in and when that was created.
#[derive(Clone, Debug, Default)]
pub struct Failed {
    pub test: String,
    pub execution: String,
    pub created: String,
}

/// What is known of the stories before they are looked at.
pub struct Known<'a> {
    /// The rows of the last analysis, by story
    pub rows: &'a BTreeMap<String, Value>,
    /// The last results of the tests
    pub last: &'a BTreeMap<String, LastRun>,
    /// Issues that were read already
    pub issues: BTreeMap<String, Issue>,
}

impl Analyzer {
    /// Where each of these stories stands, by key. Reads the tests that failed or whose story
    /// changed, and the NCRs and bugs linked with them; nothing when there are none.
    pub async fn story_states(
        &self,
        project: &str,
        stories: &[Issue],
        known: Known<'_>,
    ) -> Result<BTreeMap<String, State>> {
        let test_type = self.s.test_issue_type.to_lowercase();
        let (ncr_types, _) = self.ncr_types_for(project).await;
        let ncr_types = ncr_types.iter().map(|t| t.to_lowercase()).collect();
        let kinds = Kinds { ncr_types };
        let is_test = |t: &str| t.to_lowercase() == test_type;
        let kind = |t: &String| {
            let of = known
                .last
                .get(t)
                .map(|r| crate::run_status::kind(&r.status));
            of.unwrap_or_default()
        };
        let not_passed = |t: &String| matches!(kind(t), "fail" | "other");
        // a story of another project is looked after there
        let ours = |s: &&Issue| crate::last_results::project_of(&s.key) == project;
        let mut changes = BTreeMap::new();
        if !known.rows.is_empty() {
            for s in stories.iter().filter(ours) {
                let body = crate::stale::story_body(s);
                if let Some(c) = self.store.story_seen(project, &s.key, &body, &s.updated)? {
                    changes.insert(s.key.clone(), c);
                }
            }
        }
        let mut issues = known.issues;
        let mut wanted: BTreeSet<String> = BTreeSet::new();
        for s in stories {
            let tests = linked(s, is_test).into_iter();
            let changed = changes.contains_key(&s.key);
            wanted.extend(tests.filter(|t| changed || not_passed(t)));
            wanted.extend(kinds.problems_of(s));
        }
        self.read_keys(wanted, &mut issues).await;
        // the NCRs and bugs of the tests that did not pass
        let of_tests = known.last.keys().filter(|t| not_passed(t));
        let of_tests = of_tests.filter_map(|t| issues.get(t));
        let more: BTreeSet<String> = of_tests.flat_map(|t| kinds.problems_of(t)).collect();
        self.read_keys(more, &mut issues).await;

        let stale = self.tests_to_check(project, stories, &changes, &issues, &is_test)?;
        let recent = self.recent_execution_runs(project, "").await;
        // the day of a failure says whether a fix came after it; it is read where there is one
        let closed = |t: &Issue| kinds.read(t, &issues).iter().any(|p| !p.open);
        let unknown = known.last.iter().filter(|(t, r)| {
            let asked = r.day.is_empty() && recent.created.contains_key(&r.execution);
            asked && not_passed(t) && issues.get(*t).is_some_and(closed)
        });
        let unknown: BTreeSet<String> = unknown.map(|(_, r)| r.execution.clone()).collect();
        let days = self.days_of(unknown).await;
        let (mut drafts, mut approved) = (BTreeMap::new(), BTreeMap::new());
        for d in self.store.list_drafts(project, None)? {
            match d.status.as_str() {
                "draft" => *drafts.entry(d.covers).or_insert(0) += 1,
                "approved" => *approved.entry(d.covers).or_insert(0) += 1,
                _ => {}
            }
        }
        let checked = self.store.readiness(project)?;
        let questions = |s: &Issue| {
            let of = checked.get(&s.key);
            let of = of.filter(|(fp, _)| *fp == crate::sprints::story_fp(s));
            let of = of.filter(|(_, v)| v["verdict"] == "not_ready");
            of.map_or(0, |(_, v)| v["problems"].as_array().map_or(0, Vec::len))
        };
        let mut out = BTreeMap::new();
        for s in stories {
            let tests = linked(s, is_test).into_iter().map(|t| {
                let run = known.last.get(&t);
                let at = |r: &LastRun| (r.execution.clone(), t.clone());
                let day = run.and_then(|r| match r.day.is_empty() {
                    true => days.get(&at(r)).cloned(),
                    false => Some(r.day.clone()),
                });
                let started = run.and_then(|r| recent.created.get(&r.execution).cloned());
                let failed = not_passed(&t);
                let own = issues.get(&t).filter(|_| failed);
                TestNow {
                    result: kind(&t).to_string(),
                    day: day.unwrap_or_default(),
                    started: started.unwrap_or_default(),
                    execution: run.map(|r| r.execution.clone()).unwrap_or_default(),
                    waits_in: recent.waiting_in(&t).unwrap_or_default().to_string(),
                    problems: own.map(|t| kinds.read(t, &issues)).unwrap_or_default(),
                    key: t,
                }
            });
            let check = stale.iter().filter(|x| x["story"] == s.key.as_str());
            let check = check.filter_map(|x| x["test"].as_str().map(String::from));
            let row = known.rows.get(&s.key);
            let f = Facts {
                criteria: crate::sprints::has_criteria(s),
                questions: questions(s),
                changed: changes.get(&s.key).map_or("", |c| &c.changed_at).into(),
                check: check.collect(),
                drafts: drafts.get(&s.key).copied().unwrap_or(0),
                approved: approved.get(&s.key).copied().unwrap_or(0),
                unlinked: row.is_some_and(|r| r["category"] == "unlinked"),
                tests: tests.collect(),
                problems: kinds.read(s, &issues),
            };
            out.insert(s.key.clone(), state(&f));
        }
        Ok(out)
    }

    /// The tests to check because their story changed, also when that was after the last analysis:
    /// the report is brought up to date, as the pages of the tests go by it.
    fn tests_to_check(
        &self,
        project: &str,
        stories: &[Issue],
        changes: &BTreeMap<String, crate::store::StoryChange>,
        issues: &BTreeMap<String, Issue>,
        is_test: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<Value>> {
        let ours = |s: &&Issue| crate::last_results::project_of(&s.key) == project;
        let all: Vec<Issue> = stories.iter().filter(ours).cloned().collect();
        let mut cov: BTreeMap<String, Vec<Issue>> = BTreeMap::new();
        let mut unread = BTreeSet::new();
        for s in all.iter().filter(|s| changes.contains_key(&s.key)) {
            for t in linked(s, is_test) {
                match issues.get(&t) {
                    Some(t) => cov.entry(s.key.clone()).or_default().push(t.clone()),
                    None => {
                        unread.insert(s.key.clone());
                    }
                }
            }
        }
        let reviewed = self.store.test_reviews(project)?;
        let rows = crate::stale::stale_tests(&all, changes, &cov, &reviewed);
        let Some(mut report) = self.store.latest_report(project)? else {
            return Ok(vec![]);
        };
        let sure = all.iter().filter(|s| !unread.contains(&s.key));
        let sure: BTreeSet<String> = sure.map(|s| s.key.clone()).collect();
        let fresh = |s: &&Value| s["story"].as_str().is_some_and(|k| sure.contains(k));
        let rows = rows.iter().filter(fresh).cloned().collect();
        if crate::stale::renew(&mut report, &sure, rows) {
            self.store.replace_latest_report(project, &report)?;
        }
        Ok(report["stale_tests"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    /// What is to do about failed tests, by the same rules as for their stories: report, wait or
    /// retest. The tests and their NCRs and bugs are read into `issues`.
    pub async fn after_failures(
        &self,
        failed: &[Failed],
        issues: &mut BTreeMap<String, Issue>,
    ) -> BTreeMap<String, Need> {
        let tests = failed.iter().map(|f| f.test.clone()).collect();
        self.read_keys(tests, issues).await;
        // a test's NCR can be in another project than the execution
        let mut ncr_types: BTreeSet<String> = BTreeSet::new();
        let project = |f: &Failed| crate::last_results::project_of(&f.test).to_string();
        for p in failed.iter().map(project).collect::<BTreeSet<_>>() {
            let (types, _) = self.ncr_types_for(&p).await;
            ncr_types.extend(types.into_iter().map(|t| t.to_lowercase()));
        }
        let kinds = Kinds { ncr_types };
        let linked = failed.iter().filter_map(|f| issues.get(&f.test));
        let linked: BTreeSet<String> = linked.flat_map(|t| kinds.problems_of(t)).collect();
        self.read_keys(linked, issues).await;
        let problems = |f: &Failed| {
            let test = issues.get(&f.test);
            test.map(|t| kinds.read(t, issues)).unwrap_or_default()
        };
        let closed = |f: &&Failed| {
            let l = problems(f);
            !l.is_empty() && l.iter().all(|p| !p.open)
        };
        let closed: BTreeSet<String> = failed
            .iter()
            .filter(closed)
            .map(|f| f.execution.clone())
            .collect();
        let days = self.days_of(closed).await;
        let need = |f: &Failed| {
            let day = days.get(&(f.execution.clone(), f.test.clone())).cloned();
            let now = TestNow {
                key: f.test.clone(),
                result: "fail".into(),
                day: day.unwrap_or_default(),
                started: f.created.clone(),
                execution: f.execution.clone(),
                problems: problems(f),
                ..Default::default()
            };
            let of = Facts {
                criteria: true,
                tests: vec![now],
                ..Default::default()
            };
            (f.test.clone(), state(&of).need)
        };
        failed.iter().map(need).collect()
    }

    /// The days of the runs of these executions, by execution and test.
    pub(crate) async fn days_of(
        &self,
        executions: BTreeSet<String>,
    ) -> BTreeMap<(String, String), String> {
        let read = executions.iter().map(|e| self.jira.run_dates(e));
        let read = futures::future::join_all(read).await;
        let mut out = BTreeMap::new();
        for (e, r) in executions.iter().zip(read) {
            match r {
                Ok(l) => out.extend(l.into_iter().flatten().map(|(t, d)| ((e.clone(), t), d))),
                Err(err) => tracing::warn!("run dates of {e} not read: {err:#}"),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test(key: &str, result: &str) -> TestNow {
        TestNow {
            key: key.into(),
            result: result.into(),
            ..Default::default()
        }
    }
    fn problem(key: &str, open: bool, closed: &str) -> Problem {
        Problem {
            key: key.into(),
            ncr: true,
            open,
            closed: closed.into(),
            ..Default::default()
        }
    }
    fn facts(tests: Vec<TestNow>) -> Facts {
        Facts {
            criteria: true,
            tests,
            ..Default::default()
        }
    }
    fn chain(s: &State) -> [&'static str; 4] {
        [s.text, s.tests, s.run, s.end]
    }

    #[test]
    fn an_open_ncr_does_not_take_back_a_passed_test() {
        let mut f = facts(vec![test("T-1", "pass")]);
        f.problems = vec![
            problem("N-1", true, ""),
            problem("N-2", false, "2026-01-02"),
        ];
        let s = state(&f);
        assert_eq!((s.end, s.need.act), ("passed", ""));
        assert_eq!(s.noted.len(), 1);
        // a story with a failed test says what it waits for
        f.tests.push(test("T-2", "fail"));
        assert!(state(&f).noted.is_empty());
    }

    #[test]
    fn a_story_without_a_test_needs_one() {
        let s = state(&facts(vec![]));
        assert_eq!(chain(&s), ["ok", "none", "none", "none"]);
        assert_eq!((s.need.act, s.view), ("draft", "now"));
        // its text comes first
        let mut f = facts(vec![]);
        f.criteria = false;
        let s = state(&f);
        assert_eq!((s.text, s.need.act), ("missing", "criteria"));
        // tests that look like they cover it are there already
        f.unlinked = true;
        assert_eq!(state(&f).need.act, "link");
        // the check of its text found questions that must be answered first
        let mut unclear = facts(vec![]);
        unclear.questions = 2;
        let s = state(&unclear);
        assert_eq!((s.text, s.need.act, s.need.n), ("missing", "ask", 2));
        // and what was drafted is reviewed first of all, then created
        (f.drafts, f.approved) = (3, 1);
        let s = state(&f);
        assert_eq!((s.need.act, s.need.n), ("review", 3));
        f.drafts = 0;
        let s = state(&f);
        assert_eq!((s.need.act, s.need.n), ("publish", 1));
    }

    #[test]
    fn tests_are_run_until_all_have_passed() {
        let s = state(&facts(vec![test("T-1", ""), test("T-2", "")]));
        assert_eq!(chain(&s), ["ok", "ok", "none", "none"]);
        assert_eq!((s.need.act, s.need.n), ("run", 2));
        // one of them is in an open execution, the other in none
        let mut one = test("T-1", "");
        one.waits_in = "E-1".into();
        let s = state(&facts(vec![one.clone(), test("T-2", "")]));
        assert_eq!(s.need.execution, "");
        let s = state(&facts(vec![one, test("T-2", "pass")]));
        assert_eq!((s.run, s.need.n), ("part", 1));
        assert_eq!(s.need.execution, "E-1");
        assert_eq!(s.need.tests, ["T-1"]);
        let s = state(&facts(vec![test("T-1", "pass"), test("T-2", "pass")]));
        assert_eq!(chain(&s), ["ok", "ok", "ok", "passed"]);
        assert_eq!((s.need.act, s.view), ("", ""));
        // more tests were drafted
        let mut f = facts(vec![test("T-1", "pass")]);
        f.drafts = 1;
        assert_eq!(state(&f).need.act, "review");
    }

    #[test]
    fn a_changed_text_comes_before_everything_else() {
        let mut f = facts(vec![test("T-1", "pass"), test("T-2", "fail")]);
        f.changed = "2026-12-22T09:00:00.000+0000".into();
        f.check = vec!["T-1".into()];
        let s = state(&f);
        assert_eq!(chain(&s), ["changed", "check", "failed", "none"]);
        assert_eq!((s.need.act, s.need.n), ("check", 1));
        assert_eq!(s.need.at, f.changed);
    }

    #[test]
    fn a_failed_test_waits_for_its_fix_and_is_run_again() {
        let mut t = test("T-1", "fail");
        (t.day, t.execution) = ("2026-12-20".into(), "E-1".into());
        // nobody reported it
        let s = state(&facts(vec![t.clone(), test("T-2", "pass")]));
        assert_eq!(chain(&s), ["ok", "ok", "failed", "none"]);
        assert_eq!((s.need.act, s.view), ("report", "now"));
        assert_eq!(s.need.execution, "E-1");
        // reported
        t.problems = vec![problem("N-1", true, "")];
        let s = state(&facts(vec![t.clone(), test("T-2", "pass")]));
        assert_eq!((s.need.act, s.view), ("wait", "wait"));
        assert_eq!(s.need.problems[0].key, "N-1");
        // while it waits, the others can be run
        let s = state(&facts(vec![t.clone(), test("T-2", "")]));
        assert_eq!((s.need.act, s.need.n), ("run", 1));
        // fixed on the same day or later
        for day in [
            "2026-12-20T18:00:00.000+0000",
            "2026-12-23T08:00:00.000+0000",
            "",
        ] {
            t.problems = vec![problem("N-1", false, day)];
            let s = state(&facts(vec![t.clone()]));
            assert_eq!((s.need.act, s.end, s.view), ("retest", "fixed", "now"));
            assert_eq!(s.need.tests, ["T-1"]);
        }
        // more tests were drafted meanwhile: it waits all the same
        let mut f = facts(vec![t.clone()]);
        f.tests[0].problems = vec![problem("N-1", true, "")];
        f.drafts = 2;
        let s = state(&f);
        assert_eq!((s.view, s.drafts), ("wait", 2));
        // one of two NCRs is still open
        t.problems.push(problem("N-2", true, ""));
        assert_eq!(state(&facts(vec![t.clone()])).need.act, "wait");
        // run again, and passed
        t.result = "pass".into();
        assert_eq!(state(&facts(vec![t])).end, "passed");
    }

    #[test]
    fn a_fix_from_before_the_failure_did_not_hold() {
        let mut t = test("T-1", "fail");
        t.day = "2026-12-24".into();
        t.problems = vec![problem("N-1", false, "2026-12-23T08:00:00.000+0000")];
        let s = state(&facts(vec![t.clone()]));
        assert_eq!(
            (s.need.act, s.need.problems[0].key.as_str()),
            ("report", "N-1")
        );
        // failed again on the day of the fix: the execution was created after it
        t.day = "2026-12-23".into();
        assert_eq!(state(&facts(vec![t.clone()])).need.act, "retest");
        t.started = "2026-12-23T09:30:00.000+0000".into();
        assert_eq!(state(&facts(vec![t.clone()])).need.act, "report");
        // opened again
        t.problems[0].open = true;
        assert_eq!(state(&facts(vec![t])).need.act, "wait");
    }

    #[test]
    fn a_problem_of_the_story_counts_where_the_test_has_none() {
        let mut f = facts(vec![test("T-1", "fail"), test("T-2", "fail")]);
        f.problems = vec![problem("N-1", true, "")];
        let s = state(&f);
        assert_eq!((s.need.act, s.need.n), ("wait", 2));
        // the test's own one says more
        f.tests[1].problems = vec![problem("N-2", false, "")];
        let s = state(&f);
        assert_eq!((s.need.act, s.need.n), ("retest", 1));
        assert_eq!(s.need.problems.len(), 1);
    }

    #[test]
    fn a_blocked_test_is_no_failure() {
        let mut t = test("T-1", "other");
        let s = state(&facts(vec![t.clone(), test("T-2", "pass")]));
        assert_eq!((s.run, s.need.act), ("part", "run"));
        t.problems = vec![problem("N-1", true, "")];
        assert_eq!(state(&facts(vec![t.clone()])).need.act, "wait");
        t.problems = vec![problem("N-1", false, "")];
        assert_eq!(state(&facts(vec![t])).need.act, "retest");
    }
}
