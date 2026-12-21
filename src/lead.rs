//! Test lead view: the state of many projects at a glance.
//!
//! - project health, from the stored analyses (no Jira or AI calls);
//! - releases coming up in Jira, with how much of each is tested;
//! - test plans and executions across projects, with who has them, when they are due and (with
//!   Xray Server / Data Center) how far the runs are;
//! - a status report (Markdown / Excel) built from the three.
use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use chrono::NaiveDate;
use futures::{stream, StreamExt};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::models::{Issue, TestRun};
use crate::types::{jql_list, match_types};

/// A project analysed longer ago than this is "stale".
pub const STALE_DAYS: i64 = 7;
/// Share of stories with at least one test: below `COVERAGE_RISK` = risk, below `COVERAGE_WATCH`
/// = watch.
pub const COVERAGE_RISK: f64 = 60.0;
pub const COVERAGE_WATCH: f64 = 80.0;
/// A drop of this many percentage points since the previous analysis is worth a look.
pub const COVERAGE_DROP: f64 = 5.0;
/// Releases this close (days) with untested stories or open bugs are a risk.
pub const RELEASE_RISK_DAYS: i64 = 7;
/// Releases this close without a test execution are worth a look.
pub const RELEASE_EXEC_DAYS: i64 = 14;

pub(crate) fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Issue types that look like test plans (English and Turkish names).
pub fn detect_plan_types(known: &[String]) -> Vec<String> {
    known
        .iter()
        .filter(|k| {
            let n = norm(k);
            n.contains("testplan")
        })
        .cloned()
        .collect()
}

/// Issue types that look like test executions, runs or cycles.
pub fn detect_execution_types(known: &[String]) -> Vec<String> {
    known
        .iter()
        .filter(|k| {
            let n = norm(k);
            [
                "testexecution",
                "testrun",
                "testcycle",
                "testkoşum",
                "testkosum",
                "testyürütme",
            ]
            .iter()
            .any(|w| n.contains(w))
        })
        .cloned()
        .collect()
}

fn level_of(risk: bool, reasons: &[String]) -> &'static str {
    if risk {
        "risk"
    } else if reasons.is_empty() {
        "good"
    } else {
        "watch"
    }
}

/// Health of a project from its latest analysis summary (`latest`, from the history), the one
/// before (`previous`), what waits in it (`attention`, see the overview), how many resolved NCRs
/// came back (`recurred`) and how many days ago it was analysed.
pub fn project_health(
    latest: Option<&Value>,
    previous: Option<&Value>,
    attention: &Value,
    recurred: u64,
    age_days: Option<i64>,
) -> Value {
    let Some(latest) = latest else {
        return json!({"level": "unknown", "reasons": ["Not analysed yet"]});
    };
    let mut reasons = Vec::new();
    let mut risk = false;
    let t = &latest["totals"];
    let pct = t["coverage_pct"].as_f64().unwrap_or(0.0);
    let reqs = t["requirements"].as_u64().unwrap_or(0);
    let uncovered = t["uncovered"].as_u64().unwrap_or(0);
    if reqs > 0 && pct < COVERAGE_RISK {
        risk = true;
        reasons.push(format!(
            "Only {pct:.0}% of stories have a test ({uncovered} without)"
        ));
    } else if reqs > 0 && pct < COVERAGE_WATCH {
        reasons.push(format!(
            "{pct:.0}% of stories have a test ({uncovered} without)"
        ));
    }
    if let Some(before) = previous.and_then(|p| p["totals"]["coverage_pct"].as_f64()) {
        if before - pct >= COVERAGE_DROP {
            reasons.push(format!("Coverage dropped from {before:.0}% to {pct:.0}%"));
        }
    }
    if recurred > 0 {
        risk = true;
        reasons.push(format!(
            "{recurred} resolved NCR{} came back",
            if recurred == 1 { "" } else { "s" }
        ));
    }
    let open_ncrs = attention["open_ncrs"].as_u64().unwrap_or(0);
    if open_ncrs > 0 {
        reasons.push(format!(
            "{open_ncrs} open NCR{}",
            if open_ncrs == 1 { "" } else { "s" }
        ));
    }
    let stale = attention["tests_to_update"].as_u64().unwrap_or(0);
    if stale > 0 {
        reasons.push(format!(
            "{stale} test{} may need updating",
            if stale == 1 { "" } else { "s" }
        ));
    }
    if let Some(d) = age_days.filter(|d| *d > STALE_DAYS) {
        reasons.push(format!("Last analysed {d} days ago"));
    }
    json!({"level": level_of(risk, &reasons), "reasons": reasons})
}

/// Days from `today` to a Jira date (YYYY-MM-DD, or a timestamp starting with one).
pub fn days_until(date: &str, today: NaiveDate) -> Option<i64> {
    let d = NaiveDate::parse_from_str(date.get(..10)?, "%Y-%m-%d").ok()?;
    Some((d - today).num_days())
}

fn brief(i: &Issue) -> Value {
    json!({"key": i.key, "summary": i.summary, "status": i.status, "done": i.done,
           "assignee": i.assignee, "due_date": i.due_date, "type": i.issue_type})
}

/// Readiness of one release: its stories, how many have tests, open bugs, test executions.
/// `rows` are the requirement rows of the project's latest analysis (key -> row), if any.
#[allow(clippy::too_many_arguments)]
pub fn release_status(
    project: &str,
    version: &crate::models::Version,
    issues: &[Issue],
    test_type: &str,
    plan_types: &[String],
    exec_types: &[String],
    set_type: &str,
    rows: Option<&BTreeMap<String, Value>>,
    today: NaiveDate,
) -> Value {
    let is = |i: &Issue, types: &[String]| types.iter().any(|t| norm(t) == norm(&i.issue_type));
    let test_n = norm(test_type);
    let mut stories = Vec::new();
    let (mut tests, mut plans, mut execs) = (0usize, vec![], vec![]);
    let is_bug = |i: &Issue| ["bug", "defect", "hata"].contains(&norm(&i.issue_type).as_str());
    let mut found = vec![];
    for i in issues {
        let n = norm(&i.issue_type);
        if n == test_n {
            tests += 1;
        } else if is(i, plan_types) {
            plans.push(brief(i));
        } else if is(i, exec_types) {
            execs.push(brief(i));
        } else if !set_type.is_empty() && n == norm(set_type) {
            // test sets are not work to test
        } else if !i.affects_only(&version.name) {
            stories.push(i);
        } else if is_bug(i) && !i.done {
            // found in the release (Affects Version/s), fixed in a later one or not yet planned
            found.push(i);
        }
    }
    let mut without = vec![];
    let mut weak = vec![];
    let mut open_bugs = vec![];
    let mut with_tests = 0;
    let mut done = 0;
    for s in &stories {
        if s.done {
            done += 1;
        }
        let row = rows.and_then(|r| r.get(&s.key));
        let cat = row.and_then(|r| r["category"].as_str()).unwrap_or("");
        let linked = s.links.iter().any(|l| norm(&l.issue_type) == test_n);
        let has = match cat {
            "" | "not_analysed" => linked,
            c => c != "no_tests" && c != "unlinked",
        };
        if has {
            with_tests += 1;
        } else {
            without.push(json!({"key": s.key, "summary": s.summary, "status": s.status}));
        }
        if cat == "weak" {
            weak.push(json!({"key": s.key, "summary": s.summary,
                             "coverage_score": row.map(|r| r["coverage_score"].clone())}));
        }
        if is_bug(s) && !s.done {
            open_bugs.push(
                json!({"key": s.key, "summary": s.summary, "status": s.status,
                                  "priority": s.priority}),
            );
        }
    }
    for b in found {
        open_bugs.push(
            json!({"key": b.key, "summary": b.summary, "status": b.status,
                              "priority": b.priority}),
        );
    }
    let days_left = days_until(&version.release_date, today);
    let mut reasons = Vec::new();
    let mut risk = false;
    if let Some(d) = days_left.filter(|d| *d < 0) {
        risk = true;
        reasons.push(format!(
            "Release date passed {} day{} ago and it is not released",
            -d,
            if d == -1 { "" } else { "s" }
        ));
    }
    let close = days_left.is_some_and(|d| d <= RELEASE_RISK_DAYS);
    if !without.is_empty() {
        let share = without.len() as f64 / stories.len().max(1) as f64;
        if close || share > 0.3 {
            risk = true;
        }
        reasons.push(format!(
            "{} of {} stories have no test",
            without.len(),
            stories.len()
        ));
    }
    if !weak.is_empty() {
        reasons.push(format!("{} covered weakly", weak.len()));
    }
    if !open_bugs.is_empty() {
        if close {
            risk = true;
        }
        reasons.push(format!(
            "{} open bug{}",
            open_bugs.len(),
            if open_bugs.len() == 1 { "" } else { "s" }
        ));
    }
    if !exec_types.is_empty()
        && execs.is_empty()
        && days_left.is_some_and(|d| d <= RELEASE_EXEC_DAYS)
    {
        reasons.push("No test execution for it yet".into());
    }
    if rows.is_none() {
        reasons.push("Project not analysed: test coverage from links only".into());
    }
    json!({
        "project": project,
        "version": version.name,
        "release_date": version.release_date,
        "days_left": days_left,
        "stories": stories.len(),
        "done": done,
        "with_tests": with_tests,
        "without_tests": without,
        "weak": weak,
        "open_bugs": open_bugs,
        "tests": tests,
        "plans": plans,
        "executions": execs,
        "level": level_of(risk, &reasons),
        "reasons": reasons,
    })
}

/// The kind of a run status: pass, fail, todo, executing or other.
pub fn run_kind(status: &str) -> &'static str {
    match status {
        "PASS" | "PASSED" => "pass",
        "FAIL" | "FAILED" => "fail",
        "TODO" | "NOT_EXECUTED" | "UNEXECUTED" => "todo",
        "EXECUTING" | "IN_PROGRESS" => "executing",
        _ => "other",
    }
}

/// Counts of run statuses (pass, fail, todo, executing, other, total) and the failed tests.
pub fn run_counts(runs: &[TestRun]) -> Value {
    let mut c = BTreeMap::from([
        ("pass", 0u64),
        ("fail", 0),
        ("todo", 0),
        ("executing", 0),
        ("other", 0),
    ]);
    for r in runs {
        *c.get_mut(run_kind(&r.status)).unwrap() += 1;
    }
    let mut v = json!(c);
    v["total"] = json!(runs.len());
    v["failed_tests"] = json!(runs
        .iter()
        .filter(|r| run_kind(&r.status) == "fail" && !r.test.is_empty())
        .map(|r| &r.test)
        .collect::<Vec<_>>());
    v
}

impl Analyzer {
    /// The project's test plan and test execution issue types: the settings where they exist,
    /// else types named like them.
    pub async fn plan_types_for(&self, project: &str) -> (Vec<String>, Vec<String>) {
        let known = self.issue_type_names(project).await;
        if known.is_empty() {
            return (
                self.s.test_plan_types.clone(),
                self.s.test_execution_types.clone(),
            );
        }
        let pick = |wanted: &[String], detect: fn(&[String]) -> Vec<String>| {
            let found = match_types(wanted, &known);
            if found.is_empty() {
                detect(&known)
            } else {
                found
            }
        };
        (
            pick(&self.s.test_plan_types, detect_plan_types),
            pick(&self.s.test_execution_types, detect_execution_types),
        )
    }

    /// Unreleased versions of the project due within `days` (or overdue), with their readiness.
    /// Versions without a release date are included when they have work in them (at most 3).
    pub async fn upcoming_releases(
        &self,
        project: &str,
        days: i64,
        today: NaiveDate,
    ) -> Result<Vec<Value>> {
        let versions = self.jira.versions(project).await?;
        let rows: Option<BTreeMap<String, Value>> = self.store.latest_report(project)?.map(|r| {
            r["requirements"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| Some((x["key"].as_str()?.to_string(), x.clone())))
                .collect()
        });
        let (plan_types, exec_types) = self.plan_types_for(project).await;
        let (set_type, _) = self.test_set_type_for(project).await;
        let set_type = set_type.unwrap_or_default();
        let mut out = Vec::new();
        let mut undated = 0;
        for v in versions.iter().filter(|v| !v.released) {
            match days_until(&v.release_date, today) {
                Some(d) if d > days => continue,
                None if undated >= 3 => continue,
                _ => {}
            }
            let issues = self
                .jira
                .search(&crate::models::release_jql(project, &v.name), 1000)
                .await?;
            if v.release_date.is_empty() {
                if issues.is_empty() {
                    continue;
                }
                undated += 1;
            }
            out.push(release_status(
                project,
                v,
                &issues,
                &self.s.test_issue_type,
                &plan_types,
                &exec_types,
                &set_type,
                rows.as_ref(),
                today,
            ));
        }
        Ok(out)
    }

    /// Open test plans and executions of the project, and those updated in the last 30 days.
    /// Executions get run counts where the test tool offers them.
    pub async fn test_plans(&self, project: &str, today: NaiveDate) -> Result<Vec<Value>> {
        self.test_plans_since(project, today, 30).await
    }

    /// Open test plans and executions, and those updated in the last `days`.
    pub async fn test_plans_since(
        &self,
        project: &str,
        today: NaiveDate,
        days: i64,
    ) -> Result<Vec<Value>> {
        let (plan_types, exec_types) = self.plan_types_for(project).await;
        let all: Vec<String> = plan_types.iter().chain(&exec_types).cloned().collect();
        if all.is_empty() {
            return Ok(vec![]);
        }
        let q = format!(
            "project = \"{project}\" AND issuetype in ({}) AND (statusCategory != Done OR updated >= -{days}d) ORDER BY created DESC, key DESC",
            jql_list(&all)
        );
        let (issues, versions) =
            tokio::join!(self.jira.search(&q, 500), self.jira.versions(project));
        let issues = issues?;
        // release dates, for plans and executions with no date of their own
        let release_dates: HashMap<String, String> = versions
            .unwrap_or_default()
            .into_iter()
            .filter(|v| !v.release_date.is_empty())
            .map(|v| (v.name, v.release_date))
            .collect();
        let mine = plan_dates(&self.store);
        let test_n = norm(&self.s.test_issue_type);
        let is_exec = |i: &Issue| exec_types.iter().any(|t| norm(t) == norm(&i.issue_type));
        // run counts of open executions (and recently finished ones), a few at a time
        let keys: Vec<String> = issues
            .iter()
            .filter(|i| is_exec(i))
            .take(60)
            .map(|i| i.key.clone())
            .collect();
        let jira = self.jira.clone();
        let runs: BTreeMap<String, Value> = stream::iter(keys)
            .map(|k| {
                let jira = jira.clone();
                async move {
                    let r = jira.execution_runs(&k).await.ok().flatten();
                    (k, r)
                }
            })
            .buffer_unordered(6)
            .filter_map(|(k, r)| async move { r.map(|r| (k, run_counts(&r))) })
            .collect()
            .await;
        let mut items: Vec<Value> = issues
            .iter()
            .map(|i| {
                // the earliest release date of its releases (Fix or Affects Version/s)
                let release = i
                    .release_versions()
                    .iter()
                    .filter_map(|v| release_dates.get(v).map(|d| (d.clone(), v.clone())))
                    .min();
                let mut item = json!({
                    "project": project,
                    "key": i.key,
                    "kind": if is_exec(i) { "execution" } else { "plan" },
                    "type": i.issue_type,
                    "summary": i.summary,
                    "status": i.status,
                    "done": i.done,
                    "assignee": i.assignee,
                    "assignee_id": i.assignee_id,
                    "jira_due": i.due_date,
                    "end_date": i.end_date,
                    "release_date": release.as_ref().map(|r| r.0.clone()),
                    "release_name": release.as_ref().map(|r| r.1.clone()),
                    "created": i.created,
                    "fix_versions": i.release_versions(),
                    "tests": i.links.iter().filter(|l| norm(&l.issue_type) == test_n).count(),
                    "runs": runs.get(&i.key),
                });
                retarget(&mut item, mine.get(&i.key).map(String::as_str), today);
                item
            })
            .collect();
        newest_first(&mut items);
        Ok(items)
    }
}

/// Dates the lead set in the app for plans and executions (issue key → YYYY-MM-DD).
/// Kept in the app only; Jira is not changed.
pub fn plan_dates(store: &crate::store::Store) -> HashMap<String, String> {
    store
        .get_setting("plan_dates")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// The date a plan or execution is judged by, with where it came from: Jira's due date, else a
/// planned end date field, else the lead's own date, else its release's date (with the release).
pub fn target_date(
    due: &str,
    end: &str,
    mine: &str,
    release: Option<(&str, &str)>,
) -> Option<(String, &'static str, Option<String>)> {
    let day = |d: &str| d.get(..10).unwrap_or("").to_string();
    if !due.is_empty() {
        Some((day(due), "jira", None))
    } else if !end.is_empty() {
        Some((day(end), "end", None))
    } else if !mine.is_empty() {
        Some((day(mine), "mine", None))
    } else {
        release.map(|(d, v)| (day(d), "release", Some(v.to_string())))
    }
}

/// Set an item's date (`due_date`, `due_source`, `due_release`, `days_to_due`, `overdue`) from
/// its Jira due date, planned end date, the lead's own date `mine` and its release date.
pub fn retarget(item: &mut Value, mine: Option<&str>, today: NaiveDate) {
    let s = |k: &str| item[k].as_str().unwrap_or("").to_string();
    let (due, end, release, release_name) = (
        s("jira_due"),
        s("end_date"),
        s("release_date"),
        s("release_name"),
    );
    let target = target_date(
        &due,
        &end,
        mine.unwrap_or(""),
        (!release.is_empty()).then_some((release.as_str(), release_name.as_str())),
    );
    let days = target.as_ref().and_then(|t| days_until(&t.0, today));
    item["due_date"] = json!(target.as_ref().map(|t| t.0.clone()).unwrap_or_default());
    item["due_source"] = json!(target.as_ref().map(|t| t.1).unwrap_or(""));
    item["due_release"] = json!(target.as_ref().and_then(|t| t.2.clone()));
    item["my_date"] = json!(mine);
    item["days_to_due"] = json!(days);
    item["overdue"] = json!(item["done"] != true && days.is_some_and(|d| d < 0));
}

/// Newest created first; issues created at the same time by key, highest number first.
pub fn newest_first(items: &mut [Value]) {
    let num = |v: &Value| {
        v["key"]
            .as_str()
            .and_then(|k| k.rsplit('-').next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
    };
    items.sort_by(|a, b| {
        let c = |v: &Value| {
            v["created"]
                .as_str()
                .unwrap_or("")
                .get(..19)
                .unwrap_or("")
                .to_string()
        };
        c(b).cmp(&c(a)).then_with(|| num(b).cmp(&num(a)))
    });
}

/// Open plans and executions per assignee: open, overdue, due within 7 days.
pub fn workload(items: &[Value]) -> Vec<Value> {
    let mut by: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    for i in items.iter().filter(|i| i["done"] != true) {
        let who = i["assignee"]
            .as_str()
            .filter(|a| !a.is_empty())
            .unwrap_or("");
        let e = by.entry(who.to_string()).or_default();
        e.0 += 1;
        if i["overdue"] == true {
            e.1 += 1;
        }
        if i["days_to_due"]
            .as_i64()
            .is_some_and(|d| (0..=7).contains(&d))
        {
            e.2 += 1;
        }
    }
    let mut out: Vec<Value> = by
        .into_iter()
        .map(|(who, (open, overdue, soon))| {
            json!({"assignee": who, "open": open, "overdue": overdue, "due_soon": soon})
        })
        .collect();
    out.sort_by_key(|v| std::cmp::Reverse(v["open"].as_u64().unwrap_or(0)));
    out
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn level_word(l: &Value) -> &'static str {
    match l.as_str().unwrap_or("") {
        "risk" => "🔴 At risk",
        "watch" => "🟠 Watch",
        "good" => "🟢 On track",
        _ => "⚪ Unknown",
    }
}

/// The status report as Markdown (for email, Confluence or Teams).
pub fn status_markdown(
    portfolio: &Value,
    releases: &Value,
    plans: &Value,
    today: NaiveDate,
) -> String {
    let mut out = vec![
        format!("# Test status — {}", today.format("%Y-%m-%d")),
        String::new(),
    ];
    let projects = portfolio["projects"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let count = |l: &str| {
        projects
            .iter()
            .filter(|p| p["health"]["level"] == l)
            .count()
    };
    out.push(format!(
        "{} projects: {} on track, {} to watch, {} at risk{}.",
        projects.len(),
        count("good"),
        count("watch"),
        count("risk"),
        match count("unknown") {
            0 => String::new(),
            n => format!(", {n} not analysed"),
        }
    ));
    out.push(String::new());
    out.push("## Projects".into());
    out.push("| Project | Status | Stories with a test | Avg. score | Open NCRs | Drafts to review | Notes |".into());
    out.push("|---|---|---|---|---|---|---|".into());
    for p in &projects {
        let t = &p["latest"]["totals"];
        out.push(format!(
            "| {} {} | {} | {} | {} | {} | {} | {} |",
            p["key"].as_str().unwrap_or(""),
            md_cell(p["name"].as_str().unwrap_or("")),
            level_word(&p["health"]["level"]),
            t["coverage_pct"]
                .as_f64()
                .map(|x| format!("{x:.0}% ({} of {})", t["covered"], t["requirements"]))
                .unwrap_or("–".into()),
            t["avg_coverage_score"]
                .as_f64()
                .map(|x| format!("{x:.0}"))
                .unwrap_or("–".into()),
            p["attention"]["open_ncrs"].as_u64().unwrap_or(0),
            p["drafts_pending"].as_u64().unwrap_or(0),
            md_cell(
                &p["health"]["reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        ));
    }
    out.push(String::new());
    out.push("## Releases coming up".into());
    let rels = releases["releases"].as_array().cloned().unwrap_or_default();
    if rels.is_empty() {
        out.push("No unreleased versions due in this period.".into());
    } else {
        out.push("| Release | Date | Status | Stories done | With a test | Open bugs | Executions | Notes |".into());
        out.push("|---|---|---|---|---|---|---|---|".into());
        for r in &rels {
            let when = match r["days_left"].as_i64() {
                Some(d) if d < 0 => format!(
                    "{} (overdue {} d)",
                    r["release_date"].as_str().unwrap_or(""),
                    -d
                ),
                Some(d) => format!("{} (in {d} d)", r["release_date"].as_str().unwrap_or("")),
                None => "no date".into(),
            };
            out.push(format!(
                "| {} {} | {} | {} | {} / {} | {} / {} | {} | {} | {} |",
                r["project"].as_str().unwrap_or(""),
                md_cell(r["version"].as_str().unwrap_or("")),
                when,
                level_word(&r["level"]),
                r["done"],
                r["stories"],
                r["with_tests"],
                r["stories"],
                r["open_bugs"].as_array().map_or(0, Vec::len),
                r["executions"].as_array().map_or(0, Vec::len),
                md_cell(
                    &r["reasons"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            ));
        }
    }
    out.push(String::new());
    out.push("## Test plans and executions".into());
    let items = plans["items"].as_array().cloned().unwrap_or_default();
    let open: Vec<&Value> = items.iter().filter(|i| i["done"] != true).collect();
    if open.is_empty() {
        out.push("None open.".into());
    } else {
        out.push("| Key | Type | Summary | Status | Assignee | Due | Runs |".into());
        out.push("|---|---|---|---|---|---|---|".into());
        for i in open {
            let runs = &i["runs"];
            let runs = if runs.is_object() {
                format!(
                    "{} pass, {} fail, {} to do of {}",
                    runs["pass"], runs["fail"], runs["todo"], runs["total"]
                )
            } else {
                "–".into()
            };
            out.push(format!(
                "| {} | {} | {} | {} | {} | {}{} | {} |",
                i["key"].as_str().unwrap_or(""),
                md_cell(i["type"].as_str().unwrap_or("")),
                md_cell(i["summary"].as_str().unwrap_or("")),
                md_cell(i["status"].as_str().unwrap_or("")),
                md_cell(
                    i["assignee"]
                        .as_str()
                        .filter(|a| !a.is_empty())
                        .unwrap_or("unassigned")
                ),
                i["due_date"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .unwrap_or("–"),
                if i["overdue"] == true {
                    " ⚠ overdue"
                } else {
                    ""
                },
                runs,
            ));
        }
    }
    let wl = plans["workload"].as_array().cloned().unwrap_or_default();
    if !wl.is_empty() {
        out.push(String::new());
        out.push("### Workload".into());
        for w in wl {
            out.push(format!(
                "- {}: {} open, {} overdue, {} due within a week",
                w["assignee"]
                    .as_str()
                    .filter(|a| !a.is_empty())
                    .unwrap_or("Unassigned"),
                w["open"],
                w["overdue"],
                w["due_soon"]
            ));
        }
    }
    let errors: Vec<String> = [releases, plans]
        .iter()
        .flat_map(|v| v["errors"].as_array().cloned().unwrap_or_default())
        .filter_map(|e| {
            Some(format!(
                "- {}: {}",
                e["project"].as_str()?,
                e["error"].as_str()?
            ))
        })
        .collect();
    if !errors.is_empty() {
        out.push(String::new());
        out.push("## Could not read".into());
        out.extend(errors);
    }
    out.push(String::new());
    out.join("\n")
}

/// The status report as an Excel workbook: Projects, Releases, Test plans.
/// `browse`: the Jira address, to link the keys.
pub fn status_xlsx(
    portfolio: &Value,
    releases: &Value,
    plans: &Value,
    browse: Option<&str>,
) -> Result<Vec<u8>> {
    use crate::traceability::{sheet, text, Cell};
    let key = |v: &Value| -> Cell { Cell::Key(v.as_str().unwrap_or("").to_string()) };
    use rust_xlsxwriter::Workbook;
    let s = |v: &Value| -> Cell { text(v.as_str().unwrap_or("")) };
    let n = |v: &Value| -> Cell {
        v.as_f64()
            .map(Cell::Num)
            .unwrap_or(Cell::Text(String::new()))
    };
    let join = |v: &Value| -> Cell {
        text(
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; "),
        )
    };
    let mut wb = Workbook::new();
    let rows: Vec<Vec<Cell>> = portfolio["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let t = &p["latest"]["totals"];
            vec![
                s(&p["key"]),
                s(&p["name"]),
                s(&p["health"]["level"]),
                n(&t["requirements"]),
                n(&t["covered"]),
                n(&t["coverage_pct"]),
                n(&t["avg_coverage_score"]),
                n(&p["attention"]["open_ncrs"]),
                n(&p["drafts_pending"]),
                n(&p["attention"]["tests_to_update"]),
                s(&p["last_analysed"]),
                join(&p["health"]["reasons"]),
            ]
        })
        .collect();
    sheet(
        &mut wb,
        "Projects",
        &[
            ("Project", 10.0),
            ("Name", 28.0),
            ("Status", 10.0),
            ("Stories", 9.0),
            ("With a test", 11.0),
            ("With a test %", 12.0),
            ("Avg. score", 10.0),
            ("Open NCRs", 10.0),
            ("Drafts to review", 14.0),
            ("Tests to update", 14.0),
            ("Last analysed", 20.0),
            ("Notes", 60.0),
        ],
        &rows,
        browse,
    )?;
    let rows: Vec<Vec<Cell>> = releases["releases"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            vec![
                s(&r["project"]),
                s(&r["version"]),
                s(&r["release_date"]),
                n(&r["days_left"]),
                s(&r["level"]),
                n(&r["stories"]),
                n(&r["done"]),
                n(&r["with_tests"]),
                Cell::Num(r["open_bugs"].as_array().map_or(0, Vec::len) as f64),
                Cell::Num(r["executions"].as_array().map_or(0, Vec::len) as f64),
                join(&r["reasons"]),
            ]
        })
        .collect();
    sheet(
        &mut wb,
        "Releases",
        &[
            ("Project", 10.0),
            ("Release", 14.0),
            ("Date", 12.0),
            ("Days left", 10.0),
            ("Status", 10.0),
            ("Stories", 9.0),
            ("Done", 8.0),
            ("With a test", 11.0),
            ("Open bugs", 10.0),
            ("Executions", 11.0),
            ("Notes", 60.0),
        ],
        &rows,
        browse,
    )?;
    let rows: Vec<Vec<Cell>> = plans["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            vec![
                s(&i["project"]),
                key(&i["key"]),
                s(&i["type"]),
                s(&i["summary"]),
                s(&i["status"]),
                s(&i["assignee"]),
                s(&i["due_date"]),
                text(if i["overdue"] == true { "yes" } else { "" }),
                n(&i["tests"]),
                n(&i["runs"]["pass"]),
                n(&i["runs"]["fail"]),
                n(&i["runs"]["todo"]),
            ]
        })
        .collect();
    sheet(
        &mut wb,
        "Test plans",
        &[
            ("Project", 10.0),
            ("Key", 12.0),
            ("Type", 16.0),
            ("Summary", 50.0),
            ("Status", 14.0),
            ("Assignee", 20.0),
            ("Due", 12.0),
            ("Overdue", 9.0),
            ("Tests", 8.0),
            ("Pass", 8.0),
            ("Fail", 8.0),
            ("To do", 8.0),
        ],
        &rows,
        browse,
    )?;
    Ok(wb.save_to_buffer()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Link, Version};

    #[test]
    fn newest_created_first() {
        let mut v = vec![
            json!({"key": "P-9", "created": "2026-11-01T10:00:00.000+0000"}),
            json!({"key": "P-10", "created": "2026-11-01T10:00:00.000+0000"}),
            json!({"key": "P-2", "created": "2026-12-01T08:00:00.000+0000"}),
            json!({"key": "P-1", "created": ""}),
        ];
        newest_first(&mut v);
        let keys: Vec<&str> = v.iter().map(|i| i["key"].as_str().unwrap()).collect();
        assert_eq!(keys, ["P-2", "P-10", "P-9", "P-1"]);
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn health_levels() {
        let att = json!({"open_ncrs": 0, "tests_to_update": 0});
        assert_eq!(
            project_health(None, None, &att, 0, None)["level"],
            "unknown"
        );
        let good = json!({"totals": {"coverage_pct": 90.0, "requirements": 10, "uncovered": 1}});
        assert_eq!(
            project_health(Some(&good), None, &att, 0, Some(1))["level"],
            "good"
        );
        // stale, and coverage fell from 90 to 82
        let later = json!({"totals": {"coverage_pct": 82.0, "requirements": 10, "uncovered": 2}});
        let h = project_health(Some(&later), Some(&good), &att, 0, Some(9));
        assert_eq!(h["level"], "watch");
        assert_eq!(h["reasons"].as_array().unwrap().len(), 2, "{h}");
        let low = json!({"totals": {"coverage_pct": 40.0, "requirements": 10, "uncovered": 6}});
        assert_eq!(
            project_health(Some(&low), None, &att, 0, Some(0))["level"],
            "risk"
        );
        assert_eq!(
            project_health(Some(&good), None, &att, 1, Some(0))["level"],
            "risk"
        );
    }

    #[test]
    fn types_found_by_name() {
        let known: Vec<String> = ["Story", "Test", "Test Plan", "Test Execution", "Test Set"]
            .map(String::from)
            .to_vec();
        assert_eq!(detect_plan_types(&known), ["Test Plan"]);
        assert_eq!(detect_execution_types(&known), ["Test Execution"]);
        assert_eq!(
            detect_execution_types(&["Test Koşumu".to_string(), "Test Run".to_string()]),
            ["Test Koşumu", "Test Run"]
        );
    }

    #[test]
    fn release_readiness() {
        let story = |k: &str, tested: bool| Issue {
            key: k.into(),
            issue_type: "Story".into(),
            links: if tested {
                vec![Link {
                    link_type: "Tests".into(),
                    direction: "inward".into(),
                    key: "T-1".into(),
                    issue_type: "Test".into(),
                }]
            } else {
                vec![]
            },
            ..Default::default()
        };
        let issues = vec![
            story("A-1", true),
            story("A-2", false),
            story("A-4", true),
            Issue {
                key: "A-3".into(),
                issue_type: "Bug".into(),
                links: story("x", true).links,
                ..Default::default()
            },
            Issue {
                key: "A-9".into(),
                issue_type: "Test Execution".into(),
                ..Default::default()
            },
        ];
        let v = Version {
            name: "1.0".into(),
            released: false,
            release_date: "2026-01-10".into(),
        };
        let plans: Vec<String> = vec!["Test Plan".into()];
        let execs: Vec<String> = vec!["Test Execution".into()];
        // far away: an untested story is something to watch
        let r = release_status(
            "A",
            &v,
            &issues,
            "Test",
            &plans,
            &execs,
            "",
            None,
            day("2025-12-01"),
        );
        assert_eq!(r["stories"], 4);
        assert_eq!(r["with_tests"], 3);
        assert_eq!(r["open_bugs"].as_array().unwrap().len(), 1);
        assert_eq!(r["executions"].as_array().unwrap().len(), 1);
        assert_eq!(r["level"], "watch", "{r}");
        // five days before: the untested story and the open bug are a risk
        let r = release_status(
            "A",
            &v,
            &issues,
            "Test",
            &plans,
            &execs,
            "",
            None,
            day("2026-01-05"),
        );
        assert_eq!(r["level"], "risk");
        // overdue
        let r = release_status(
            "A",
            &v,
            &issues,
            "Test",
            &plans,
            &execs,
            "",
            None,
            day("2026-01-12"),
        );
        assert_eq!(r["days_left"], -2);
        assert!(r["reasons"][0]
            .as_str()
            .unwrap()
            .contains("passed 2 days ago"));
        // the latest analysis says A-2 is covered (linked since), A-1 weak
        let rows = BTreeMap::from([
            (
                "A-1".to_string(),
                json!({"category": "weak", "coverage_score": 30}),
            ),
            ("A-2".to_string(), json!({"category": "good"})),
        ]);
        let r = release_status(
            "A",
            &v,
            &issues,
            "Test",
            &plans,
            &execs,
            "",
            Some(&rows),
            day("2025-12-01"),
        );
        assert_eq!(r["with_tests"], 4);
        assert_eq!(r["weak"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn runs_and_workload() {
        let run = |test: &str, status: &str| TestRun {
            test: test.into(),
            status: status.into(),
        };
        let r = run_counts(&[
            run("T-1", "PASS"),
            run("T-2", "FAIL"),
            run("T-3", "TODO"),
            run("T-4", "PASSED"),
        ]);
        assert_eq!(r["pass"], 2);
        assert_eq!(r["failed_tests"], json!(["T-2"]));
        assert_eq!(r["total"], 4);
        let items = vec![
            json!({"assignee": "Ayşe", "done": false, "overdue": true, "days_to_due": -1}),
            json!({"assignee": "Ayşe", "done": false, "overdue": false, "days_to_due": 3}),
            json!({"assignee": "", "done": false, "overdue": false, "days_to_due": null}),
            json!({"assignee": "Mehmet", "done": true, "overdue": false, "days_to_due": 1}),
        ];
        let w = workload(&items);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0]["assignee"], "Ayşe");
        assert_eq!(w[0]["open"], 2);
        assert_eq!(w[0]["overdue"], 1);
        assert_eq!(w[0]["due_soon"], 1);
    }

    #[test]
    fn affects_version_alone() {
        // in 1.0 by Affects Version/s only: the execution counts, the open bug found in it is
        // listed, the story is not the release's work
        let only = |key: &str, t: &str| Issue {
            key: key.into(),
            issue_type: t.into(),
            affects_versions: vec!["1.0".into()],
            ..Default::default()
        };
        let issues = vec![
            Issue {
                fix_versions: vec!["1.0".into()],
                ..only("A-1", "Story")
            },
            only("A-2", "Story"),
            only("A-3", "Bug"),
            Issue {
                done: true,
                ..only("A-4", "Bug")
            },
            only("A-9", "Test Execution"),
            only("A-8", "Test Plan"),
        ];
        let v = Version {
            name: "1.0".into(),
            released: false,
            release_date: "2026-01-10".into(),
        };
        let r = release_status(
            "A",
            &v,
            &issues,
            "Test",
            &["Test Plan".into()],
            &["Test Execution".into()],
            "",
            None,
            day("2025-12-01"),
        );
        assert_eq!(r["stories"], 1, "{r}");
        let bugs: Vec<&str> = r["open_bugs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["key"].as_str())
            .collect();
        assert_eq!(bugs, ["A-3"]);
        assert_eq!(r["executions"].as_array().unwrap().len(), 1);
        assert_eq!(r["plans"].as_array().unwrap().len(), 1);
        assert_eq!(
            crate::models::release_jql("A", "1.0"),
            r#"project = "A" AND (fixVersion = "1.0" OR affectedVersion = "1.0") ORDER BY key"#
        );
    }
}
