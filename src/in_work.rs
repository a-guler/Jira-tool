//! What is in work in a project: its active sprints and its open releases, each with how far its
//! stories are tested and what it needs. A project has no order of its own: sprints and releases
//! go on side by side, and a story of a sprint is often one of a release too, so they are two
//! lists that are not added up.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use futures::stream::{self, StreamExt};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::dates::{day, days_between, Day};

/// Active sprints that are read; more are named only.
pub const MOST_SPRINTS: usize = 8;
/// Finished sprints and releases that are read; the others are named only.
pub const MOST_FINISHED: usize = 5;
/// Sprints read at the same time.
const AT_ONCE: usize = 3;
/// A release nothing changed in for so many days is quiet.
const QUIET_DAYS: i64 = 30;
/// So close to the end, tests that were not run yet are worth a look.
const SPRINT_ENDS: i64 = 3;
const RELEASE_ENDS: i64 = 14;

fn n(v: &Value) -> usize {
    v.as_u64().unwrap_or(0) as usize
}

fn len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

/// The version most of the stories are for, when there is one.
fn release_of(stories: &[Value]) -> Option<String> {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for s in stories {
        let of = s["fix_versions"].as_array().into_iter().flatten();
        for v in of.filter_map(Value::as_str) {
            *by.entry(v).or_default() += 1;
        }
    }
    let (name, most) = by.into_iter().max_by_key(|x| x.1)?;
    (most * 2 > stories.len()).then(|| name.to_string())
}

/// A sprint in a line, from its page ([`Analyzer::sprint_view`]).
fn sprint_row(view: &Value) -> Value {
    let stories = view["stories"].as_array().cloned().unwrap_or_default();
    // a test of two stories is one test
    let mut tests: BTreeMap<&str, &str> = BTreeMap::new();
    for r in stories
        .iter()
        .filter_map(|s| s["runs"].as_array())
        .flatten()
    {
        tests.insert(
            r["test"].as_str().unwrap_or_default(),
            r["result"].as_str().unwrap_or_default(),
        );
    }
    let of = |kind: &str| tests.values().filter(|r| **r == kind).count();
    let ran = tests
        .values()
        .filter(|r| !matches!(**r, "" | "todo" | "executing"))
        .count();
    let (failed, passed) = (of("fail"), of("pass"));
    let bare = n(&view["kpis"]["without_tests"]);
    let unclear = stories.iter().filter(|s| s["verdict"] == "not_ready");
    let unclear = unclear.filter(|s| s["done"] != true).count();
    let s = &view["sprint"];
    let left = s["days_left"].as_i64();
    let ends = left.is_some_and(|d| d <= SPRINT_ENDS) && ran < tests.len();
    json!({
        "id": s["id"], "name": s["name"], "board": s["board"], "end": s["end"], "days_left": left,
        "release": release_of(&stories),
        "stories": stories.len(), "tested": stories.len() - bare.min(stories.len()), "bare": bare,
        "tests": tests.len(), "ran": ran, "passed": passed, "failed": failed,
        "unclear": unclear, "over": left.is_some_and(|d| d < 0),
        "needs": failed > 0 || bare > 0 || unclear > 0 || ends || left.is_some_and(|d| d < 0),
    })
}

/// A release in a line, from what the Portfolio reads of it ([`Analyzer::upcoming_releases`]).
/// `signed`: a decision about it is recorded.
pub fn release_row(r: &Value, signed: bool, today: Day) -> Value {
    let runs = &r["runs"];
    let (tests, passed, failed) = (n(&runs["total"]), n(&runs["pass"]), n(&runs["fail"]));
    let ran = tests - (n(&runs["todo"]) + n(&runs["executing"])).min(tests);
    let (stories, done) = (n(&r["stories"]), n(&r["done"]));
    let bare = len(&r["without_tests"]);
    let open = len(&r["open_ncrs"]) + len(&r["open_bugs"]);
    let critical = n(&r["critical"]);
    let left = r["days_left"].as_i64();
    let over = left.is_some_and(|d| d < 0);
    let changed = r["changed_at"].as_str().and_then(day);
    let still = changed.is_none_or(|d| days_between(d, today) > QUIET_DAYS);
    let complete = stories > 0 && done == stories && bare == 0 && open == 0;
    let ready = complete && tests > 0 && passed == tests && !signed;
    let close = left.is_some_and(|d| d <= RELEASE_ENDS);
    json!({
        "name": r["version"], "date": r["release_date"], "days_left": left,
        "stories": stories, "done": done, "tested": n(&r["with_tests"]), "bare": bare,
        "tests": tests, "ran": ran, "passed": passed, "failed": failed,
        "open": open, "critical": critical, "over": over, "ready": ready, "signed": signed,
        "changed_at": r["changed_at"],
        // one that is due later is in work, also when nothing changed lately
        "quiet": still && (left.is_none() || over),
        "needs": failed > 0 || critical > 0 || bare > 0 || over || ready
            || (close && (ran < tests || open > 0)),
    })
}

/// Sprints that are only named.
fn names(l: &[Value]) -> Vec<Value> {
    let one =
        |s: &Value| json!({"id": s["id"], "name": s["name"], "board": s["board"], "end": s["end"]});
    l.iter().map(one).collect()
}

impl Analyzer {
    /// The figures of these sprints; one that could not be read says why.
    async fn read_sprints(&self, project: &str, l: Vec<Value>, today: Day) -> Vec<Value> {
        stream::iter(l)
            .map(|s| async move {
                let id = s["id"].to_string();
                match self.sprint_view(project, &id, today).await {
                    Ok(v) => sprint_row(&v),
                    Err(e) => {
                        tracing::warn!("sprint {id} of {project} not read: {e:#}");
                        json!({"id": s["id"], "name": s["name"], "board": s["board"], "error": crate::trouble::text(&e)})
                    }
                }
            })
            .buffered(AT_ONCE)
            .collect()
            .await
    }

    /// The active sprints of the project's boards. One that could not be read says why.
    pub async fn sprints_in_work(&self, project: &str, today: Day) -> Result<Value> {
        let list = self.sprint_list(project).await?;
        let all = list["sprints"].as_array().cloned().unwrap_or_default();
        let active: Vec<Value> = all.into_iter().filter(|s| s["state"] == "active").collect();
        let some = active.iter().take(MOST_SPRINTS).cloned().collect();
        let rows = self.read_sprints(project, some, today).await;
        let more = names(active.get(MOST_SPRINTS..).unwrap_or_default());
        let boards: BTreeSet<&str> = active.iter().filter_map(|s| s["board"].as_str()).collect();
        // a project without boards has no sprints; one whose boards cannot be read says so
        Ok(json!({"sprints": rows, "more": more, "boards": boards, "unread": list["unread"]}))
    }

    /// The sprints that ended last, with their figures as they are now, and the others by name.
    pub async fn finished_sprints(&self, project: &str, today: Day) -> Result<Value> {
        let list = self.sprint_list(project).await?;
        let all = list["sprints"].as_array().cloned().unwrap_or_default();
        let done = all.into_iter().filter(|s| s["state"] == "closed");
        let mut done: Vec<Value> = done.collect();
        let rest = done.split_off(done.len().min(MOST_FINISHED));
        let rows = self.read_sprints(project, done, today).await;
        Ok(json!({"sprints": rows, "more": names(&rest), "unread": list["unread"]}))
    }

    /// Unreleased versions besides those in `read`: later ones, and those without a date or work.
    pub async fn other_releases(&self, project: &str, read: &[Value]) -> Result<Vec<Value>> {
        let there: BTreeSet<&str> = read.iter().filter_map(|r| r["name"].as_str()).collect();
        let all = self.jira.versions(project).await?;
        let open = all.iter().filter(|v| !v.released);
        let rest = open.filter(|v| !there.contains(v.name.as_str()));
        Ok(rest
            .map(|v| json!({"name": v.name, "date": v.release_date}))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> Day {
        day("2026-03-20").unwrap()
    }

    fn story(key: &str, version: &str, runs: Value) -> Value {
        json!({"key": key, "fix_versions": [version], "runs": runs, "verdict": "ok"})
    }

    #[test]
    fn a_sprint_counts_each_test_once() {
        let run = |t: &str, r: &str| json!({"test": t, "result": r});
        let v = json!({
            "sprint": {"id": 7, "name": "Sprint 7", "board": "Map", "days_left": 6},
            "stories": [
                story("A-1", "5.2", json!([run("A-10", "pass"), run("A-11", "fail")])),
                story("A-2", "5.2", json!([run("A-10", "pass"), {"test": "A-12", "status": ""}])),
                story("A-3", "5.1", json!([])),
            ],
            "kpis": {"without_tests": 1},
        });
        let r = sprint_row(&v);
        assert_eq!(
            (&r["tests"], &r["ran"], &r["failed"]),
            (&json!(3), &json!(2), &json!(1))
        );
        assert_eq!((&r["stories"], &r["tested"]), (&json!(3), &json!(2)));
        assert_eq!(r["release"], "5.2");
        assert_eq!(r["needs"], true);
        // tests to run are the work of a sprint; they need a look when it ends soon
        let calm = |left: i64| {
            json!({"sprint": {"id": 7, "days_left": left}, "kpis": {"without_tests": 0},
                   "stories": [story("A-2", "5.2", json!([run("A-10", "pass"), run("A-12", "")]))]})
        };
        assert_eq!(sprint_row(&calm(6))["needs"], false);
        assert_eq!(sprint_row(&calm(2))["needs"], true);
        assert_eq!(sprint_row(&calm(-1))["over"], true);
    }

    #[test]
    fn no_release_has_most_of_the_stories() {
        let l = [
            story("A-1", "5.2", json!([])),
            story("A-2", "5.1", json!([])),
        ];
        assert_eq!(release_of(&l), None);
        assert_eq!(release_of(&[]), None);
    }

    #[test]
    fn an_old_release_without_changes_is_quiet() {
        let r = |left: Option<i64>, changed: &str| {
            json!({"version": "5", "days_left": left, "stories": 2, "done": 1, "with_tests": 2,
                   "without_tests": [], "open_bugs": [], "open_ncrs": [], "changed_at": changed,
                   "runs": {"total": 2, "pass": 1, "fail": 0, "todo": 1, "executing": 0}})
        };
        let quiet = |v: Value| release_row(&v, false, today())["quiet"] == true;
        assert!(quiet(r(None, "2026-01-02T10:00:00.000+0000")));
        assert!(quiet(r(Some(-200), "2025-08-02T10:00:00.000+0000")));
        assert!(!quiet(r(None, "2026-03-10T10:00:00.000+0000")));
        assert!(!quiet(r(Some(21), "2026-01-02T10:00:00.000+0000")));
        // tests to run matter when it is close
        assert_eq!(
            release_row(&r(Some(21), "2026-03-10"), false, today())["needs"],
            false
        );
        assert_eq!(
            release_row(&r(Some(5), "2026-03-10"), false, today())["needs"],
            true
        );
    }

    #[test]
    fn a_release_is_ready_until_it_is_signed_off() {
        let r = json!({"version": "5", "days_left": 1, "stories": 2, "done": 2, "with_tests": 2,
                       "without_tests": [], "open_bugs": [], "open_ncrs": [], "changed_at": "2026-03-19",
                       "runs": {"total": 2, "pass": 2, "fail": 0, "todo": 0, "executing": 0}});
        assert_eq!(release_row(&r, false, today())["ready"], true);
        let signed = release_row(&r, true, today());
        assert_eq!(
            (&signed["ready"], &signed["needs"]),
            (&json!(false), &json!(false))
        );
    }
}
