//! Execution tracking for the test engineer: how a project's test executions are going (pass and
//! fail rate, failing tests, what is left to run) and how its NCRs move (opened, closed,
//! verified, how long they stay open).
use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use chrono::NaiveDate;
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::models::Issue;

/// Longest period the tab covers (days).
pub const MAX_DAYS: i64 = 365;
/// Open NCRs listed, oldest first.
const OLDEST_OPEN: usize = 8;
/// Failing tests listed.
const FAILING: usize = 50;

/// The date part of a Jira time or date ("2026-12-10T14:00:17.000+0300", "2026-12-10").
fn day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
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
    let (pass, fail, total) = (totals["pass"], totals["fail"], totals["total"]);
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
        "pass_rate": pct(pass, pass + fail),
        // of all runs, how many have a result
        "executed_pct": pct(total - not_run, total),
        "failing": failing
            .into_iter()
            .map(|(test, execs)| json!({"test": test, "executions": execs}))
            .collect::<Vec<_>>(),
    })
}

/// NCR figures over the last `days`: opened, closed and verified, a weekly trend, open ones by
/// severity and the oldest open ones, and the state of the last verification check.
pub fn ncr_stats(
    ncrs: &[Issue],
    verification: Option<&Value>,
    marks: &HashMap<String, (String, String)>,
    days: i64,
    today: NaiveDate,
) -> Value {
    let since = today - chrono::Duration::days(days);
    let created = |n: &Issue| day(&n.created);
    let resolved = |n: &Issue| if n.done { day(&n.resolved) } else { None };
    let in_period = |d: Option<NaiveDate>| d.is_some_and(|d| d > since && d <= today);

    let open: Vec<&Issue> = ncrs.iter().filter(|n| !n.done).collect();
    let opened = ncrs.iter().filter(|n| in_period(created(n))).count();
    let closed: Vec<&Issue> = ncrs.iter().filter(|n| in_period(resolved(n))).collect();
    // days from opened to closed, for those closed in the period
    let close_days: Vec<i64> = closed
        .iter()
        .filter_map(|n| Some((resolved(n)? - created(n)?).num_days().max(0)))
        .collect();
    let avg_days_to_close = (!close_days.is_empty())
        .then(|| (close_days.iter().sum::<i64>() as f64 / close_days.len() as f64).round() as i64);

    // weekly trend, the last week ending today
    let weeks = weeks_for(days);
    let trend: Vec<Value> = (0..weeks)
        .map(|w| {
            let end = today - chrono::Duration::days(7 * (weeks - 1 - w));
            let start = end - chrono::Duration::days(6);
            let within = |d: Option<NaiveDate>| d.is_some_and(|d| d >= start && d <= end);
            json!({
                "start": start.format("%Y-%m-%d").to_string(),
                "end": end.format("%Y-%m-%d").to_string(),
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
    let age = |n: &Issue| created(n).map(|c| (today - c).num_days());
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
        today: NaiveDate,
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
        let mut exec = execution_stats(&items);
        // names of the failing tests
        let keys: Vec<String> = exec["failing"]
            .as_array()
            .into_iter()
            .flatten()
            .take(FAILING)
            .filter_map(|f| f["test"].as_str().map(String::from))
            .collect();
        if !keys.is_empty() {
            let found = self
                .jira
                .search(
                    &format!("key in ({}) ORDER BY key", keys.join(", ")),
                    FAILING,
                )
                .await
                .unwrap_or_default();
            let names: HashMap<&str, &str> = found
                .iter()
                .map(|i| (i.key.as_str(), i.summary.as_str()))
                .collect();
            if let Some(rows) = exec["failing"].as_array_mut() {
                rows.truncate(FAILING);
                for r in rows {
                    let name = r["test"].as_str().and_then(|k| names.get(k)).copied();
                    r["summary"] = json!(name.unwrap_or_default());
                }
            }
        }
        let (ncrs, ncr_note) = ncrs?;
        let verification = self.last_verification(project)?;
        let marks = self.store.ncr_marks(project)?;
        Ok(json!({
            "project": project,
            "days": days,
            "version": version,
            "today": today.format("%Y-%m-%d").to_string(),
            "execution": exec,
            "items": items,
            "ncrs": ncr_stats(&ncrs, verification.as_ref(), &marks, days, today),
            "ncr_note": ncr_note,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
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
