//! Execution tracking for the test engineer: how a project's test executions are going (pass and
//! fail rate, failing tests, what is left to run) and how its NCRs move (opened, closed,
//! verified, how long they stay open).
use std::collections::{BTreeMap, HashMap};

use crate::dates::{days_between, plus_days, Day};
use anyhow::Result;
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::lead::{norm, run_counts, run_kind};
use crate::models::{Issue, TestRun};
use crate::release::LastRun;
use crate::story_state::Failed;

/// Longest period the tab covers (days).
pub const MAX_DAYS: i64 = 365;
/// Open NCRs listed, oldest first.
const OLDEST_OPEN: usize = 8;
/// Failing tests listed.
const FAILING: usize = 200;
/// Open NCRs, and resolved ones waiting for verification, listed.
const NCR_LIST: usize = 300;
/// Tests read for one execution.
pub const EXEC_TESTS: usize = 2000;

/// The date part of a Jira time or date ("2026-12-10T14:00:17.000+0300", "2026-12-10").
fn day(s: &str) -> Option<Day> {
    crate::dates::day(s)
}

/// `part` of `whole` in whole percent (None when `whole` is 0).
fn pct(part: u64, whole: u64) -> Option<u64> {
    (whole > 0).then(|| ((part as f64 / whole as f64) * 100.0).round() as u64)
}

/// Weeks shown in the trend for a period of `days`: at least 4, at most 13.
fn weeks_for(days: i64) -> i64 {
    ((days + 6) / 7).clamp(4, 13)
}

/// Run totals over the executions among `items` (test plans and executions, as
/// [`Analyzer::test_plans`] gives them), the pass rate, and which tests failed where.
pub fn execution_stats(items: &[Value]) -> Value {
    let execs: Vec<&Value> = items.iter().filter(|i| i["kind"] == "execution").collect();
    let mut totals: BTreeMap<&str, u64> = ["pass", "fail", "todo", "executing", "other", "total"]
        .into_iter()
        .map(|k| (k, 0))
        .collect();
    let mut failing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut with_runs = 0;
    for e in &execs {
        let Some(r) = e["runs"].as_object() else {
            continue;
        };
        with_runs += 1;
        for (k, n) in totals.iter_mut() {
            *n += r.get(*k).and_then(Value::as_u64).unwrap_or(0);
        }
        for t in r
            .get("failed_tests")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(t) = t.as_str() {
                failing
                    .entry(t.to_string())
                    .or_default()
                    .push(e["key"].as_str().unwrap_or_default().to_string());
            }
        }
    }
    let (pass, total) = (totals["pass"], totals["total"]);
    let not_run = totals["todo"] + totals["executing"];
    let open = execs.iter().filter(|e| e["done"] != true).count();
    json!({
        "executions": execs.len(),
        "open": open,
        "done": execs.len() - open,
        "overdue": execs.iter().filter(|e| e["overdue"] == true).count(),
        "plans": items.iter().filter(|i| i["kind"] == "plan").count(),
        "with_runs": with_runs,
        "runs": totals,
        // of the tests that ran, how many passed
        "pass_rate": pct(pass, total - not_run),
        // of all runs, how many have a result
        "executed_pct": pct(total - not_run, total),
        "failing": failing
            .into_iter()
            .map(|(test, execs)| json!({"test": test, "executions": execs}))
            .collect::<Vec<_>>(),
    })
}

/// The issues linked with an NCR, once each.
fn links_of(n: &Issue) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    let new = n.links.iter().filter(|l| seen.insert(&l.key));
    new.map(|l| json!({"key": l.key, "type": l.issue_type}))
        .collect()
}

/// Say of each listed NCR which story it is linked with and which tests show that it is fixed: those
/// linked with it, else those of its story. Titles come from the last report.
fn with_story_and_tests(ncrs: &mut Value, report: Option<&Value>, test_type: &str) {
    let rows = report.and_then(|r| r["requirements"].as_array());
    let rows = || rows.into_iter().flatten();
    let tests = || rows().filter_map(|r| r["linked_test_info"].as_array());
    let titles: HashMap<&str, &str> = tests()
        .flatten()
        .filter_map(|t| Some((t["key"].as_str()?, t["summary"].as_str()?)))
        .collect();
    let named = |k: &str| json!({"key": k, "summary": titles.get(k)});
    for list in ["to_verify", "open_list"] {
        for n in ncrs[list].as_array_mut().into_iter().flatten() {
            let links = n["links"].take();
            let links = || links.as_array().into_iter().flatten();
            let key = |l: &Value| l["key"].as_str().unwrap_or_default().to_string();
            let is_test = |l: &&Value| l["type"].as_str().is_some_and(|t| norm(t) == test_type);
            let own: Vec<String> = links().filter(is_test).map(key).collect();
            let stories: Vec<&Value> = rows()
                .filter(|r| links().any(|l| l["key"] == r["key"]))
                .collect();
            let about = |l: &Value| {
                let row = stories.iter().find(|r| r["key"] == l["key"]);
                json!({"key": l["key"], "summary": row.map(|r| r["summary"].clone())})
            };
            n["linked"] = links().filter(|l| !is_test(l)).map(about).collect();
            let of_story = stories
                .iter()
                .filter_map(|r| r["linked_tests"].as_array())
                .flatten()
                .filter_map(|t| t.as_str().map(String::from));
            let tests: std::collections::BTreeSet<String> = match own.is_empty() {
                true => of_story.collect(),
                false => own.into_iter().collect(),
            };
            n["tests"] = tests.iter().map(|k| named(k)).collect();
            n.as_object_mut().map(|o| o.remove("links"));
        }
    }
}

/// NCR figures over the last `days`: opened, closed and verified, a weekly trend, open ones by
/// severity and the oldest open ones, and the state of the last verification check.
pub fn ncr_stats(
    ncrs: &[Issue],
    verification: Option<&Value>,
    marks: &HashMap<String, (String, String)>,
    days: i64,
    today: Day,
) -> Value {
    let since = plus_days(today, -days);
    let created = |n: &Issue| day(&n.created);
    let resolved = |n: &Issue| if n.done { day(&n.resolved) } else { None };
    let in_period = |d: Option<Day>| d.is_some_and(|d| d > since && d <= today);

    let open: Vec<&Issue> = ncrs.iter().filter(|n| !n.done).collect();
    let opened = ncrs.iter().filter(|n| in_period(created(n))).count();
    let closed: Vec<&Issue> = ncrs.iter().filter(|n| in_period(resolved(n))).collect();
    // days from opened to closed, for those closed in the period
    let close_days: Vec<i64> = closed
        .iter()
        .filter_map(|n| Some(days_between(created(n)?, resolved(n)?).max(0)))
        .collect();
    let avg_days_to_close = (!close_days.is_empty())
        .then(|| (close_days.iter().sum::<i64>() as f64 / close_days.len() as f64).round() as i64);

    // weekly trend, the last week ending today
    let weeks = weeks_for(days);
    let trend: Vec<Value> = (0..weeks)
        .map(|w| {
            let end = plus_days(today, -7 * (weeks - 1 - w));
            let start = plus_days(end, -6);
            let within = |d: Option<Day>| d.is_some_and(|d| d >= start && d <= end);
            json!({
                "start": start.to_string(),
                "end": end.to_string(),
                "opened": ncrs.iter().filter(|n| within(created(n))).count(),
                "closed": ncrs.iter().filter(|n| within(resolved(n))).count(),
            })
        })
        .collect();

    let mut by_severity: BTreeMap<String, usize> = BTreeMap::new();
    for n in &open {
        let s = if n.severity.is_empty() {
            "(not set)"
        } else {
            &n.severity
        };
        *by_severity.entry(s.to_string()).or_default() += 1;
    }
    let age = |n: &Issue| created(n).map(|c| days_between(c, today));
    let mut oldest = open.clone();
    oldest.sort_by_key(|n| std::cmp::Reverse(age(n).unwrap_or(-1)));
    let oldest: Vec<Value> = oldest
        .iter()
        .take(OLDEST_OPEN)
        .map(|n| {
            json!({
                "key": n.key, "summary": n.summary, "status": n.status, "severity": n.severity,
                "components": n.components, "age_days": age(n),
            })
        })
        .collect();
    let ages: Vec<i64> = open.iter().filter_map(|n| age(n)).collect();
    // every open NCR, oldest first, for the engineer's list
    let open_list: Vec<Value> = {
        let mut all = open.clone();
        all.sort_by_key(|n| std::cmp::Reverse(age(n).unwrap_or(-1)));
        all.iter()
            .take(NCR_LIST)
            .map(|n| {
                json!({
                    "links": links_of(n), "fix_versions": n.release_versions(),
                    "key": n.key, "summary": n.summary, "status": n.status, "severity": n.severity,
                    "components": n.components, "assignee": n.assignee, "age_days": age(n),
                    "created": n.created.get(..10).unwrap_or_default(),
                    "in_period": in_period(created(n)),
                })
            })
            .collect()
    };

    // verification: the manual marks count now; the rest comes from the last check
    let resolved_keys: Vec<&str> = ncrs
        .iter()
        .filter(|n| n.done)
        .map(|n| n.key.as_str())
        .collect();
    let verified = resolved_keys
        .iter()
        .filter(|k| marks.contains_key(**k))
        .count();
    let verified_in_period = marks
        .iter()
        .filter(|(k, (_, at))| resolved_keys.contains(&k.as_str()) && in_period(day(at)))
        .count();
    let checked: Vec<&str> = verification
        .and_then(|v| v["ncrs"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| r["key"].as_str())
        .collect();
    let not_checked = resolved_keys
        .iter()
        .filter(|k| !checked.contains(k))
        .count();
    // resolved NCRs not verified yet, newest resolved first, with what the last check found
    let check_status: HashMap<&str, &str> = verification
        .and_then(|v| v["ncrs"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["key"].as_str()?, r["status"].as_str()?)))
        .collect();
    let mut waiting: Vec<&Issue> = ncrs
        .iter()
        .filter(|n| n.done && !marks.contains_key(&n.key))
        .collect();
    waiting.sort_by(|a, b| b.resolved.cmp(&a.resolved));
    let to_verify: Vec<Value> = waiting
        .iter()
        .take(NCR_LIST)
        .map(|n| {
            json!({
                "key": n.key, "summary": n.summary, "severity": n.severity,
                "components": n.components,
                "resolved": n.resolved.get(..10).unwrap_or_default(),
                "days_since": resolved(n).map(|r| days_between(r, today)),
                "check": check_status.get(n.key.as_str()),
                "links": links_of(n), "fix_versions": n.release_versions(),
            })
        })
        .collect();
    json!({
        "total": ncrs.len(),
        "open": open.len(),
        "resolved": resolved_keys.len(),
        "opened": opened,
        "closed": closed.len(),
        "avg_days_to_close": avg_days_to_close,
        "avg_open_age_days": (!ages.is_empty())
            .then(|| (ages.iter().sum::<i64>() as f64 / ages.len() as f64).round() as i64),
        "trend": trend,
        "open_by_severity": by_severity,
        "oldest_open": oldest,
        "open_list": open_list,
        "to_verify": to_verify,
        "verification": {
            "verified": verified,
            "verified_in_period": verified_in_period,
            "verified_pct": pct(verified as u64, resolved_keys.len() as u64),
            "checked_at": verification.map(|v| v["checked_at"].clone()),
            "counts": verification.map(|v| v["counts"].clone()),
            "not_checked": not_checked,
        },
    })
}

impl Analyzer {
    /// Execution and NCR tracking of one project over the last `days`. `version` keeps only the
    /// test plans and executions of that fix version (NCRs are not filtered).
    pub async fn tracking(
        &self,
        project: &str,
        days: i64,
        version: Option<&str>,
        today: Day,
    ) -> Result<Value> {
        let (items, ncrs) = tokio::join!(
            self.test_plans_since(project, today, days),
            self.fetch_ncrs_noted(project)
        );
        let mut items = items?;
        if let Some(v) = version {
            items.retain(|i| {
                i["fix_versions"]
                    .as_array()
                    .is_some_and(|f| f.iter().any(|x| x == v))
            });
        }
        // results recorded in the app that still have to be sent
        let unsent: HashMap<String, i64> = self.store.unsent_runs(project)?.into_iter().collect();
        for i in items.iter_mut() {
            if let Some(n) = i["key"].as_str().and_then(|k| unsent.get(k)) {
                i["unsent"] = json!(n);
            }
        }
        self.say_what_for(project, &mut items, today).await;
        let mut exec = execution_stats(&items);
        self.about_failing(&mut exec, &items).await;
        let (ncrs, ncr_note) = ncrs?;
        let verification = self.last_verification(project)?;
        let marks = self.store.ncr_marks(project)?;
        let mut ncrs = ncr_stats(&ncrs, verification.as_ref(), &marks, days, today);
        let report = self.store.latest_report(project)?;
        let test_type = norm(&self.s.test_issue_type);
        with_story_and_tests(&mut ncrs, report.as_ref(), &test_type);
        Ok(json!({
            "project": project,
            "days": days,
            "version": version,
            "today": today.to_string(),
            "execution": exec,
            "items": items,
            "ncrs": ncrs,
            "ncr_note": ncr_note,
        }))
    }
}

impl Analyzer {
    /// Say of each failing test what it is called, which stories it tests and what is to do about
    /// it: report it, wait for the fix, or run it again.
    async fn about_failing(&self, exec: &mut Value, items: &[Value]) {
        let Some(rows) = exec["failing"].as_array_mut() else {
            return;
        };
        let total = rows.len();
        rows.truncate(FAILING);
        let item = |k: &Value| items.iter().find(|i| i["key"] == *k);
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let failed: Vec<Failed> = rows
            .iter()
            .map(|r| {
                let last = &r["executions"][0];
                Failed {
                    test: text(&r["test"]),
                    execution: text(last),
                    created: item(last).map(|i| text(&i["created"])).unwrap_or_default(),
                }
            })
            .collect();
        let mut issues = BTreeMap::new();
        let needs = self.after_failures(&failed, &mut issues).await;
        for r in rows {
            let test = text(&r["test"]);
            let of = |e: &Value| item(e).map(|i| i["runs"]["again_in"][&test].clone());
            let again = r["executions"].as_array().into_iter().flatten();
            let again = again.filter_map(of).find(|v| !v.is_null());
            r["again_in"] = json!(again);
            r["summary"] = json!(issues.get(&test).map_or("", |i| i.summary.as_str()));
            r["need"] = json!(needs.get(&test));
        }
        exec["failing_total"] = json!(total);
    }
}

/// A problem with the asked execution itself, for the HTTP status: not found or not an execution.
pub enum ExecProblem {
    NotFound(String),
    NotExecution(String),
}

/// One test's row in an execution: its result now, its result in the execution before, and
/// whether that is a change ("new_failure", "fixed").
pub fn exec_row(run: &TestRun, test: Option<&Issue>, previous: Option<&LastRun>) -> Value {
    let kind = run_kind(&run.status);
    let prev_kind = previous.map(|p| run_kind(&p.status));
    let change = match (kind, prev_kind) {
        ("fail", Some("pass")) => Some("new_failure"),
        ("pass", Some("fail")) => Some("fixed"),
        _ => None,
    };
    json!({
        "test": run.test,
        "summary": test.map(|t| t.summary.as_str()).unwrap_or_default(),
        "priority": test.map(|t| t.priority.as_str()).unwrap_or_default(),
        "components": test.map(|t| t.components.clone()).unwrap_or_default(),
        "test_status": test.map(|t| t.status.as_str()).unwrap_or_default(),
        "status": run.status,
        "result": kind,
        "previous": previous.map(|p| json!({"status": p.status, "execution": p.execution, "result": run_kind(&p.status)})),
        "change": change,
    })
}

impl Analyzer {
    /// One test execution: its tests with their results, each test's result the time before
    /// and the defects and NCRs linked to the tests.
    pub async fn execution_detail(
        &self,
        project: &str,
        key: &str,
        today: Day,
    ) -> Result<std::result::Result<Value, ExecProblem>> {
        let found = match self.jira.search(&format!("key in ({key})"), 1).await {
            Ok(f) => f,
            // the connection itself fails: that says nothing about the execution
            Err(e) if crate::trouble::of(&e).is_some_and(crate::trouble::Refused::general) => {
                return Err(e)
            }
            Err(e) => {
                return Ok(Err(ExecProblem::NotFound(format!(
                    "{key} could not be read from Jira: {e:#}"
                ))))
            }
        };
        let Some(exec) = found.into_iter().find(|i| i.key.eq_ignore_ascii_case(key)) else {
            return Ok(Err(ExecProblem::NotFound(format!(
                "{key} was not found in Jira"
            ))));
        };
        let (plan_types, exec_types) = self.plan_types_for(project).await;
        if !exec_types.iter().any(|t| norm(t) == norm(&exec.issue_type)) {
            let what = if plan_types.iter().any(|t| norm(t) == norm(&exec.issue_type)) {
                " (open a test execution of this plan instead)"
            } else {
                ""
            };
            return Ok(Err(ExecProblem::NotExecution(format!(
                "{} is a {}, not a test execution{what}",
                exec.key, exec.issue_type
            ))));
        }
        let test_n = norm(&self.s.test_issue_type);
        let linked: Vec<TestRun> = exec
            .links
            .iter()
            .filter(|l| norm(&l.issue_type) == test_n)
            .map(|l| TestRun {
                test: l.key.clone(),
                status: "TODO".into(),
            })
            .collect();
        let (runs, results, note) = match self.jira.execution_runs(&exec.key).await {
            Ok(Some(r)) => (r, true, None),
            Ok(None) => (
                linked,
                false,
                Some("Results are read from Xray (Data Center / Server, or Cloud with an Xray API key in Settings → Jira). Without them the tests linked to the execution are listed.".to_string()),
            ),
            Err(e) => (
                linked,
                false,
                Some(format!("The results could not be read from Xray: {e:#}")),
            ),
        };
        let mut runs = runs;
        runs.truncate(EXEC_TESTS);

        // defects and NCRs are found by these types
        let (ncr_types, _) = self.ncr_types_for(project).await;
        let is_defect =
            |t: &str| ncr_types.iter().any(|n| norm(n) == norm(t)) || crate::bugs::is_bug_name(t);
        // the tests with their defects, and the earlier executions' results: read side by side
        let tests_and_defects = async {
            // the tests themselves, 100 at a time
            let mut tests: HashMap<String, Issue> = HashMap::new();
            let keys: Vec<&str> = runs.iter().map(|r| r.test.as_str()).collect();
            for chunk in keys.chunks(100) {
                match self
                    .jira
                    .search(&format!("key in ({})", chunk.join(", ")), chunk.len())
                    .await
                {
                    Ok(found) => tests.extend(found.into_iter().map(|i| (i.key.clone(), i))),
                    Err(e) => tracing::warn!("tests of {} not read: {e:#}", exec.key),
                }
            }
            // defects and NCRs linked to the tests
            let mut defect_keys: Vec<String> = vec![];
            for t in std::iter::once(&exec).chain(tests.values()) {
                for l in t.all_links().filter(|l| is_defect(&l.issue_type)) {
                    if !defect_keys.contains(&l.key) {
                        defect_keys.push(l.key.clone());
                    }
                }
            }
            defect_keys.truncate(300);
            let mut defects: HashMap<String, Issue> = HashMap::new();
            for chunk in defect_keys.chunks(100) {
                if let Ok(found) = self
                    .jira
                    .search(&format!("key in ({})", chunk.join(", ")), chunk.len())
                    .await
                {
                    defects.extend(found.into_iter().map(|i| (i.key.clone(), i)));
                }
            }
            (tests, defect_keys, defects)
        };
        // each test's result in the executions before this one
        let previous = async {
            if results {
                self.recent_execution_runs(project, &exec.key).await
            } else {
                Default::default()
            }
        };
        let ((tests, defect_keys, defects), recent) = tokio::join!(tests_and_defects, previous);
        let previous = recent.last();
        // the previous results may be older than they should be
        let note = note.or(recent.note);
        let defects_of = |i: &Issue| -> Vec<Value> {
            let mut seen = std::collections::BTreeSet::new();
            let mut rows: Vec<Value> = i
                .all_links()
                .filter(|l| is_defect(&l.issue_type) && defect_keys.contains(&l.key))
                .filter(|l| seen.insert(&l.key))
                .map(|l| {
                    let d = defects.get(&l.key);
                    json!({
                        "key": l.key, "type": l.issue_type,
                        "ncr": !crate::bugs::is_bug_name(&l.issue_type),
                        "summary": d.map(|d| d.summary.as_str()).unwrap_or_default(),
                        "status": d.map(|d| d.status.as_str()).unwrap_or_default(),
                        "done": d.is_some_and(|d| d.done),
                    })
                })
                .collect();
            // open ones first
            rows.sort_by_key(|d| d["done"] == true);
            rows
        };
        let types = self.requirement_types_for(project).await;
        let is_story = |t: &str| types.iter().any(|x| norm(x) == norm(t)) && !is_defect(t);
        let stories_of = |i: &Issue| -> std::collections::BTreeSet<String> {
            let of = i.links.iter().filter(|l| is_story(&l.issue_type));
            of.map(|l| l.key.clone()).collect()
        };
        // tests whose story changed since they were edited: they are checked before they are run
        let report = self.store.latest_report(project)?;
        let stale = report.as_ref().and_then(|r| r["stale_tests"].as_array());
        let stale: HashMap<&str, &Value> = stale
            .into_iter()
            .flatten()
            .filter_map(|s| Some((s["test"].as_str()?, &s["story"])))
            .collect();
        let rows: Vec<Value> = runs
            .iter()
            .map(|r| {
                let t = tests.get(&r.test);
                let mut row = exec_row(r, t, previous.get(&r.test));
                row["defects"] = json!(t.map(defects_of).unwrap_or_default());
                row["stories"] = json!(t.map(stories_of).unwrap_or_default());
                row["check"] = json!(stale.get(r.test.as_str()));
                row
            })
            .collect();
        // linked to the execution itself, each with the tests of the run it is linked to as well
        let mut own_defects = defects_of(&exec);
        for d in &mut own_defects {
            let has = |r: &&Value| {
                let of = r["defects"].as_array().into_iter().flatten();
                of.into_iter().any(|x| x["key"] == d["key"])
            };
            let tests: Vec<Value> = rows.iter().filter(has).map(|r| r["test"].clone()).collect();
            d["tests"] = json!(tests);
        }
        // its date, as in the lists: Jira's due date, a planned end date, the lead's own, the release's
        let versions = self.jira.versions(project).await.unwrap_or_default();
        let release = crate::lead::release_of(&exec, &versions, false);
        let ahead = crate::lead::release_of(&exec, &versions, true);
        let mine = crate::lead::plan_dates(&self.store);
        let target = crate::lead::target_date(
            &exec.due_date,
            &exec.end_date,
            mine.get(&exec.key).map(String::as_str).unwrap_or(""),
            release,
        );
        let due = target
            .as_ref()
            .and_then(|t| crate::lead::days_until(&t.0, today));
        let late = target
            .as_ref()
            .filter(|_| !exec.done)
            .and_then(|t| crate::lead::days_after_release(&t.0, t.1, ahead?.0));
        let unsent = self
            .store
            .unsent_runs(project)?
            .into_iter()
            .find(|(k, _)| k == &exec.key)
            .map_or(0, |(_, n)| n);
        let counts = run_counts(&runs);
        let (pass, total) = (
            counts["pass"].as_u64().unwrap_or(0),
            counts["total"].as_u64().unwrap_or(0),
        );
        let not_run =
            counts["todo"].as_u64().unwrap_or(0) + counts["executing"].as_u64().unwrap_or(0);
        Ok(Ok(json!({
            "project": project,
            "key": exec.key,
            "type": exec.issue_type,
            "summary": exec.summary,
            "description": exec.description.chars().take(800).collect::<String>(),
            "status": exec.status,
            "done": exec.done,
            "assignee": exec.assignee,
            "due_date": target.as_ref().map(|t| t.0.clone()).unwrap_or_default(),
            "due_source": target.as_ref().map(|t| t.1).unwrap_or(""),
            "due_release": target.as_ref().and_then(|t| t.2.clone()),
            "my_date": mine.get(&exec.key),
            "jira_due": exec.due_date,
            "end_date": exec.end_date,
            "release_date": release.map(|r| r.0),
            "release_name": release.map(|r| r.1),
            "next_release_date": ahead.map(|r| r.0),
            "next_release_name": ahead.map(|r| r.1),
            "days_after_release": late,
            "days_to_due": due,
            "overdue": !exec.done && due.is_some_and(|d| d < 0),
            "fix_versions": exec.release_versions(),
            "for": crate::runs_for::said(
                &exec,
                crate::runs_for::planned(&self.store).get(&exec.key),
                &versions,
                today,
            ),
            "results": results,
            "unsent": unsent,
            "note": note,
            "runs": counts,
            "pass_rate": pct(pass, total - not_run),
            "executed_pct": pct(total - not_run, total),
            "new_failures": rows.iter().filter(|r| r["change"] == "new_failure").count(),
            "fixed": rows.iter().filter(|r| r["change"] == "fixed").count(),
            "defects": own_defects,
            "tests": rows,
        })))
    }

    /// Create a test execution that re-runs `tests` of execution `from`, in the same fix versions.
    pub async fn create_retest(
        &self,
        project: &str,
        from: &str,
        summary: &str,
        tests: &[String],
        more: &crate::release::ExecChoices,
    ) -> Result<Value> {
        let _writing = self
            .store
            .begin_write(project, "creating a test execution")?;
        let versions = self
            .jira
            .search(&format!("key in ({from})"), 1)
            .await
            .ok()
            .and_then(|f| f.into_iter().next())
            .map(|e| e.release_versions())
            .unwrap_or_default();
        let description = format!(
            "Re-test of {} test{} from {from}, created by Jira Test Assistant.",
            tests.len(),
            if tests.len() == 1 { "" } else { "s" }
        );
        self.create_execution_in(project, &versions, summary, &description, tests, more)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Day {
        day(s).unwrap()
    }

    fn ncr(key: &str, created: &str, resolved: &str, severity: &str) -> Issue {
        Issue {
            key: key.into(),
            issue_type: "NCR".into(),
            done: !resolved.is_empty(),
            created: created.into(),
            resolved: resolved.into(),
            severity: severity.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_ncr_names_its_story_and_tests() {
        let link = |key: &str, ty: &str| crate::models::Link {
            link_type: "Relates".into(),
            direction: "outward".into(),
            key: key.into(),
            issue_type: ty.into(),
        };
        let mut own = ncr("N-1", "2026-01-01", "2026-01-05", "2");
        own.links = vec![link("S-1", "Story"), link("T-9", "Test")];
        let mut by_story = ncr("N-2", "2026-01-01", "", "2");
        by_story.links = vec![link("S-1", "Story")];
        let report = json!({"requirements": [{"key": "S-1", "summary": "Cart", "linked_tests": ["T-1"],
            "linked_test_info": [{"key": "T-1", "summary": "Add to cart"}]}]});
        let none = HashMap::new();
        let mut v = ncr_stats(&[own, by_story], None, &none, 30, d("2026-01-10"));
        with_story_and_tests(&mut v, Some(&report), "test");
        let (a, b) = (&v["to_verify"][0], &v["open_list"][0]);
        assert_eq!(a["linked"], json!([{"key": "S-1", "summary": "Cart"}]));
        assert_eq!(a["tests"][0]["key"], "T-9");
        // without a test of its own: those of its story
        assert_eq!(
            b["tests"],
            json!([{"key": "T-1", "summary": "Add to cart"}])
        );
    }

    #[test]
    fn result_changes_since_last_time() {
        let run = |s: &str| TestRun {
            test: "T-1".into(),
            status: s.into(),
        };
        let last = |s: &str| LastRun {
            status: s.into(),
            execution: "E-0".into(),
            ..Default::default()
        };
        assert_eq!(
            exec_row(&run("FAIL"), None, Some(&last("PASS")))["change"],
            "new_failure"
        );
        assert_eq!(
            exec_row(&run("PASSED"), None, Some(&last("FAIL")))["change"],
            "fixed"
        );
        assert!(exec_row(&run("FAIL"), None, Some(&last("FAIL")))["change"].is_null());
        assert!(exec_row(&run("TODO"), None, None)["previous"].is_null());
        let r = exec_row(&run("BLOCKED"), None, Some(&last("PASS")));
        assert_eq!(r["result"], "other");
        assert_eq!(r["previous"]["execution"], "E-0");
    }

    #[test]
    fn executions_pass_rate_and_failing() {
        let items = vec![
            json!({"kind": "execution", "key": "E-1", "done": false, "overdue": true,
                   "runs": {"pass": 3, "fail": 1, "todo": 1, "executing": 0, "other": 0, "total": 5,
                            "failed_tests": ["T-1"]}}),
            json!({"kind": "execution", "key": "E-2", "done": true, "overdue": false,
                   "runs": {"pass": 1, "fail": 1, "todo": 0, "executing": 0, "other": 0, "total": 2,
                            "failed_tests": ["T-1"]}}),
            json!({"kind": "execution", "key": "E-3", "done": false, "overdue": false, "runs": null}),
            json!({"kind": "plan", "key": "P-1", "done": false}),
        ];
        let s = execution_stats(&items);
        assert_eq!(s["executions"], 3);
        assert_eq!(s["open"], 2);
        assert_eq!(s["overdue"], 1);
        assert_eq!(s["plans"], 1);
        assert_eq!(s["with_runs"], 2);
        assert_eq!(s["runs"]["pass"], 4);
        // 4 passed of 6 that ran
        assert_eq!(s["pass_rate"], 67);
        // 6 of 7 runs have a result
        assert_eq!(s["executed_pct"], 86);
        assert_eq!(s["failing"][0]["test"], "T-1");
        assert_eq!(s["failing"][0]["executions"], json!(["E-1", "E-2"]));
        // nothing ran: no rate
        assert!(execution_stats(&[])["pass_rate"].is_null());
    }

    #[test]
    fn ncr_figures() {
        let today = d("2026-12-17");
        let ncrs = vec![
            ncr("N-1", "2026-12-10T10:00:00.000+0000", "", "Critical"),
            ncr("N-2", "2026-09-01T10:00:00.000+0000", "", ""),
            ncr(
                "N-3",
                "2026-11-27T10:00:00.000+0000",
                "2026-12-07T10:00:00.000+0000",
                "Major",
            ),
            ncr(
                "N-4",
                "2026-01-01T10:00:00.000+0000",
                "2026-02-01T10:00:00.000+0000",
                "Minor",
            ),
        ];
        let marks = HashMap::from([
            (
                "N-3".to_string(),
                ("ok".to_string(), "2026-12-08T10:00:00Z".to_string()),
            ),
            // a mark on an open NCR does not count
            (
                "N-1".to_string(),
                ("ok".to_string(), "2026-12-11T10:00:00Z".to_string()),
            ),
        ]);
        let v = json!({"checked_at": "2026-12-01T00:00:00Z", "counts": {"no_test": 1},
                       "ncrs": [{"key": "N-4"}]});
        let s = ncr_stats(&ncrs, Some(&v), &marks, 30, today);
        assert_eq!(s["open"], 2);
        assert_eq!(s["resolved"], 2);
        assert_eq!(s["opened"], 2); // N-1, N-3
        assert_eq!(s["closed"], 1); // N-3
        assert_eq!(s["avg_days_to_close"], 10);
        assert_eq!(s["open_by_severity"]["Critical"], 1);
        assert_eq!(s["open_by_severity"]["(not set)"], 1);
        assert_eq!(s["oldest_open"][0]["key"], "N-2");
        assert_eq!(s["verification"]["verified"], 1);
        assert_eq!(s["verification"]["verified_in_period"], 1);
        assert_eq!(s["verification"]["verified_pct"], 50);
        // N-3 was resolved after the last check
        assert_eq!(s["verification"]["not_checked"], 1);
        let trend = s["trend"].as_array().unwrap();
        assert_eq!(trend.len(), 5);
        assert_eq!(trend.last().unwrap()["end"], "2026-12-17");
        let opened: u64 = trend.iter().map(|w| w["opened"].as_u64().unwrap()).sum();
        assert_eq!(opened, 2);
        // no verification run yet
        let s = ncr_stats(&ncrs, None, &HashMap::new(), 30, today);
        assert!(s["verification"]["counts"].is_null());
        assert_eq!(s["verification"]["not_checked"], 2);
    }
}
