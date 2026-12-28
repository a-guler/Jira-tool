//! Test lead view: the state of many projects at a glance.
//!
//! - project health, from the stored analyses (no Jira or AI calls);
//! - releases coming up in Jira, with how much of each is tested;
//! - test plans and executions across projects, with who has them, when they are due and (with
//!   Xray Server / Data Center) how far the runs are;
//! - a status report (Markdown / Excel) built from the three.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::dates::{days_between, Day};
use anyhow::{bail, Result};
use futures::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::models::{Issue, TestRun, Version};
use crate::release::RecentRuns;
use crate::store::Store;
use crate::types::{jql_list, match_types};

/// Unreleased versions without a date that are read per project.
const MOST_UNDATED: usize = 3;

/// A project analysed longer ago than this is "stale".
pub const STALE_DAYS: i64 = 7;
/// Share of stories with at least one test: below `COVERAGE_RISK` = risk, below `COVERAGE_WATCH`
/// = watch.
pub const COVERAGE_RISK: f64 = 60.0;
pub const COVERAGE_WATCH: f64 = 80.0;
/// A drop of this many percentage points since the previous analysis is worth a look.
pub const COVERAGE_DROP: f64 = 5.0;
/// Share of the tests run last that failed: from here on = risk, below it = watch.
pub const FAILED_RISK: f64 = 10.0;
pub const FAILED_WATCH: f64 = 5.0;
/// Open NCRs from which a project is to be watched: nearly every project has a few.
pub const NCRS_WATCH: usize = 5;
/// At most this many issues of a release are read.
pub const MAX_RELEASE_ISSUES: usize = 3000;
/// Releases this close (days) with untested stories or open bugs are a risk.
pub const RELEASE_RISK_DAYS: i64 = 7;
/// Releases this close without a test execution are worth a look.
pub const RELEASE_EXEC_DAYS: i64 = 14;

/// From where on a project is to be watched or at risk; can be changed on the page.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    /// Stories with a test, in %: below it
    pub coverage_risk: f64,
    pub coverage_watch: f64,
    /// Failed tests, in %: from it on
    pub failed_risk: f64,
    pub failed_watch: f64,
    /// Open NCRs and bugs of the highest severity that are a risk; 0: their severity does not count
    pub critical_risk: usize,
    /// Open NCRs, of any severity
    pub ncrs_watch: usize,
    pub stale_days: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            coverage_risk: COVERAGE_RISK,
            coverage_watch: COVERAGE_WATCH,
            failed_risk: FAILED_RISK,
            failed_watch: FAILED_WATCH,
            critical_risk: 1,
            ncrs_watch: NCRS_WATCH,
            stale_days: STALE_DAYS,
        }
    }
}

const LIMITS_KEY: &str = "status_limits";

pub fn limits(store: &Store) -> Result<Limits> {
    let v = store.get_setting(LIMITS_KEY)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

pub fn save_limits(store: &Store, l: Limits) -> Result<()> {
    let share = |v: f64| (0.0..=100.0).contains(&v);
    let shares = [
        l.coverage_risk,
        l.coverage_watch,
        l.failed_risk,
        l.failed_watch,
    ];
    if !shares.into_iter().all(share) {
        bail!("enter 0 to 100 percent");
    }
    if l.coverage_risk > l.coverage_watch || l.failed_risk < l.failed_watch {
        bail!("the limit for \"At risk\" has to be stricter than the one for \"Watch\"");
    }
    if l.critical_risk > 9999 || !(1..=9999).contains(&l.ncrs_watch) {
        bail!("enter a number up to 9999");
    }
    if !(1..=365).contains(&l.stale_days) {
        bail!("enter 1 to 365 days");
    }
    store.put_setting(LIMITS_KEY, &json!(l))
}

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

fn level_of(risk: bool, watch: bool) -> &'static str {
    match (risk, watch) {
        (true, _) => "risk",
        (_, true) => "watch",
        _ => "good",
    }
}

/// What was read of a product or project from Jira that says how it stands. No analysis with the AI
/// is needed for it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Facts {
    pub stories: usize,
    pub with_test: usize,
    /// Tests with a result, and those whose last result is a failure
    pub ran: usize,
    pub failed: usize,
    pub open_ncrs: usize,
    pub open_bugs: usize,
    /// Open NCRs and bugs of the highest severity
    pub critical: usize,
    pub read_at: String,
}

impl Facts {
    /// Of the latest analysis, for a project that was not read for the Portfolio yet.
    pub fn of_analysis(
        latest: Option<&Value>,
        attention: &Value,
        analysed_at: &str,
    ) -> Option<Self> {
        let t = &latest?["totals"];
        let n = |v: &Value| v.as_u64().unwrap_or(0) as usize;
        // an analysis of an earlier version counted bugs as stories
        let old = t["stories"].is_null();
        let of = |new: &str, before: &str| n(&t[if old { before } else { new }]);
        Some(Facts {
            stories: of("stories", "requirements"),
            with_test: of("stories_covered", "covered"),
            open_ncrs: n(&attention["open_ncrs"]),
            read_at: analysed_at.to_string(),
            ..Default::default()
        })
    }
}

/// How a product or project stands: from what was read of it (`facts`), and where it was analysed
/// also from the latest analysis summary and the one before (`latest`, `previous`, from the
/// history), what waits in it (`attention`, see the overview) and how many resolved NCRs recurred.
pub fn project_health(
    facts: Option<&Facts>,
    latest: Option<&Value>,
    previous: Option<&Value>,
    attention: &Value,
    recurred: u64,
    limits: &Limits,
) -> Value {
    let Some(f) = facts else {
        return json!({"level": "unknown", "reasons": ["Not read yet"]});
    };
    let s = |n: usize| if n == 1 { "" } else { "s" };
    // what decides the level comes first, then what is only worth knowing
    let (mut risk, mut watch, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    let (pct, without) = (
        100.0 * f.with_test as f64 / f.stories.max(1) as f64,
        f.stories - f.with_test.min(f.stories),
    );
    if f.stories > 0 && pct < limits.coverage_risk {
        risk.push(format!(
            "Only {pct:.0}% of stories have a test ({without} without)"
        ));
    } else if f.stories > 0 && pct < limits.coverage_watch {
        watch.push(format!(
            "{pct:.0}% of stories have a test ({without} without)"
        ));
    }
    if recurred > 0 {
        let n = s(recurred as usize);
        risk.push(format!("{recurred} resolved NCR{n} recurred"));
    }
    if limits.critical_risk > 0 && f.critical > 0 {
        let to = match f.critical >= limits.critical_risk {
            true => &mut risk,
            false => &mut watch,
        };
        let (n, s) = (f.critical, s(f.critical));
        to.push(format!("{n} open issue{s} of the highest severity"));
    }
    if f.failed > 0 {
        let share = 100.0 * f.failed as f64 / f.ran.max(1) as f64;
        let to = if share >= limits.failed_risk {
            &mut risk
        } else if share >= limits.failed_watch {
            &mut watch
        } else {
            &mut notes
        };
        to.push(format!("{} of {} tests failed", f.failed, f.ran));
    }
    if f.open_ncrs > 0 {
        let to = if f.open_ncrs >= limits.ncrs_watch {
            &mut watch
        } else {
            &mut notes
        };
        to.push(format!("{} open NCR{}", f.open_ncrs, s(f.open_ncrs)));
    }
    let before = |v: Option<&Value>| v.and_then(|p| p["totals"]["coverage_pct"].as_f64());
    if let (Some(before), Some(now)) = (before(previous), before(latest)) {
        if before - now >= COVERAGE_DROP {
            watch.push(format!("Coverage dropped from {before:.0}% to {now:.0}%"));
        }
    }
    let age = crate::dates::time(&f.read_at).map(|d| crate::dates::since(d).as_hours() / 24);
    if let Some(d) = age.filter(|d| *d > limits.stale_days) {
        watch.push(format!("Last read {d} days ago"));
    }
    let stale = attention["tests_to_update"].as_u64().unwrap_or(0);
    if stale > 0 {
        let n = s(stale as usize);
        notes.push(format!("{stale} test{n} may need updating"));
    }
    let level = level_of(!risk.is_empty(), !watch.is_empty());
    let reasons = [risk, watch, notes].concat();
    json!({"level": level, "reasons": reasons})
}

/// Days from `today` to a Jira date (YYYY-MM-DD, or a timestamp starting with one).
pub fn days_until(date: &str, today: Day) -> Option<i64> {
    Some(days_between(today, crate::dates::day(date)?))
}

fn brief(i: &Issue) -> Value {
    json!({"key": i.key, "summary": i.summary, "status": i.status, "done": i.done,
           "assignee": i.assignee, "due_date": i.due_date, "type": i.issue_type})
}

/// What the issue types of a project are.
#[derive(Clone, Debug, Default)]
pub struct Kinds {
    pub test: String,
    /// The types that count as stories; empty: all that are nothing else
    pub stories: Vec<String>,
    pub plans: Vec<String>,
    pub executions: Vec<String>,
    pub set: String,
    pub bugs: Vec<String>,
    pub ncrs: Vec<String>,
}

/// The open NCRs and bugs of a release.
fn open_troubles(r: &Value) -> usize {
    let n = |k: &str| r[k].as_array().map_or(0, Vec::len);
    n("open_ncrs") + n("open_bugs")
}

fn is_type(i: &Issue, types: &[String]) -> bool {
    types.iter().any(|t| norm(t) == norm(&i.issue_type))
}

/// Does a story have a test: linked in Jira now, or by the category of the latest analysis. A test
/// linked since that analysis counts.
pub fn has_test(linked: bool, category: &str) -> bool {
    linked || !matches!(category, "" | "not_analysed" | "no_tests" | "unlinked")
}

/// Readiness of one release: its stories, how many have tests, open NCRs and bugs, test executions.
/// `rows` are the requirement rows of the project's latest analysis (key -> row), if any.
pub fn release_status(
    project: &str,
    version: &crate::models::Version,
    issues: &[Issue],
    kinds: &Kinds,
    rows: Option<&BTreeMap<String, Value>>,
    today: Day,
) -> Value {
    let test_n = norm(&kinds.test);
    let mut stories = Vec::new();
    let (mut tests, mut plans, mut execs) = (0usize, vec![], vec![]);
    let (mut open_bugs, mut open_ncrs) = (vec![], vec![]);
    for i in issues {
        let n = norm(&i.issue_type);
        let trouble = || {
            json!({"key": i.key, "summary": i.summary, "status": i.status,
                   "priority": i.priority})
        };
        if n == test_n {
            tests += 1;
        } else if is_type(i, &kinds.plans) {
            plans.push(brief(i));
        } else if is_type(i, &kinds.executions) {
            execs.push(brief(i));
        } else if !kinds.set.is_empty() && n == norm(&kinds.set) {
            // test sets are not work to test
        } else if is_type(i, &kinds.ncrs) {
            // in the release, or found in it (Affects Version/s) and not fixed yet
            open_ncrs.extend((!i.done).then(trouble));
        } else if is_type(i, &kinds.bugs) || ["bug", "defect", "hata"].contains(&n.as_str()) {
            open_bugs.extend((!i.done).then(trouble));
        } else if (kinds.stories.is_empty() || is_type(i, &kinds.stories))
            && !i.affects_only(&version.name)
        {
            stories.push(i);
        }
    }
    let mut without = vec![];
    let mut weak = vec![];
    let mut with_tests = 0;
    let mut done = 0;
    for s in &stories {
        if s.done {
            done += 1;
        }
        let row = rows.and_then(|r| r.get(&s.key));
        let cat = row.and_then(|r| r["category"].as_str()).unwrap_or("");
        let linked = s.links.iter().any(|l| norm(&l.issue_type) == test_n);
        if has_test(linked, cat) {
            with_tests += 1;
        } else {
            without.push(json!({"key": s.key, "summary": s.summary, "status": s.status}));
        }
        if cat == "weak" {
            weak.push(json!({"key": s.key, "summary": s.summary,
                             "coverage_score": row.map(|r| r["coverage_score"].clone())}));
        }
    }
    let days_left = days_until(&version.release_date, today);
    // everything still open is told; long before the release only a lot of it decides the level
    let mut reasons = Vec::new();
    let (mut risk, mut watch) = (false, false);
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
        risk |= close || share > 0.3;
        watch |= share > 0.1;
        reasons.push(format!(
            "{} of {} stories have no test",
            without.len(),
            stories.len()
        ));
    }
    if !weak.is_empty() {
        watch = true;
        reasons.push(format!("{} covered weakly", weak.len()));
    }
    for (l, what) in [(&open_ncrs, "NCR"), (&open_bugs, "bug")] {
        if !l.is_empty() {
            risk |= close;
            watch |= l.len() >= NCRS_WATCH;
            let s = if l.len() == 1 { "" } else { "s" };
            reasons.push(format!("{} open {what}{s}", l.len()));
        }
    }
    if !kinds.executions.is_empty()
        && execs.is_empty()
        && days_left.is_some_and(|d| d <= RELEASE_EXEC_DAYS)
    {
        watch = true;
        reasons.push("No test execution for it yet".into());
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
        "open_ncrs": open_ncrs,
        // else only the links in Jira say which stories have a test
        "analysed": rows.is_some(),
        "tests": tests,
        "plans": plans,
        "executions": execs,
        "level": level_of(risk, watch),
        "reasons": reasons,
    })
}

/// The kind of a run status: pass, fail, todo, executing or other.
pub fn run_kind(status: &str) -> &'static str {
    crate::run_status::kind(status)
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

/// Add the results of a release: each execution gets the counts of its runs, the release those of
/// its tests (`runs`, null when none could be read). A test counts once, with its last result: a
/// failure that passed its retest is none. Failed tests are a reason to watch, and a risk when the
/// release is close; tests not run yet when it is close are worth a look.
pub fn with_runs(release: &mut Value, recent: &RecentRuns, planned: &[String]) {
    let mut read = false;
    for e in release["executions"].as_array_mut().into_iter().flatten() {
        let Some(r) = recent.runs.iter().find(|r| e["key"] == *r.0) else {
            continue;
        };
        read = true;
        e["runs"] = run_counts(&r.1);
    }
    let sum = crate::release::count_tests(&recent.tests(planned));
    if !read || sum["total"] == 0 {
        release["runs"] = Value::Null;
        return;
    }
    let n = |k: &str| sum[k].as_u64().unwrap_or(0);
    let close = release["days_left"]
        .as_i64()
        .is_some_and(|d| d <= RELEASE_RISK_DAYS);
    let (total, fail, open) = (n("total"), n("fail"), n("todo") + n("executing"));
    let mut risk = release["level"] == "risk";
    let mut watch = release["level"] == "watch";
    let mut more = Vec::new();
    if fail > 0 {
        risk |= close;
        watch |= 100.0 * fail as f64 / total as f64 >= FAILED_WATCH;
        more.push(format!(
            "{fail} of {total} test{} failed",
            if total == 1 { "" } else { "s" }
        ));
    }
    if close && open > 0 {
        watch = true;
        more.push(format!("{open} of {total} tests not run yet"));
    }
    if !release["reasons"].is_array() {
        release["reasons"] = json!([]);
    }
    if let Some(list) = release["reasons"].as_array_mut() {
        list.extend(more.into_iter().map(Value::from));
    }
    release["runs"] = sum;
    release["level"] = json!(level_of(risk, watch));
}

/// Executions of a release whose results could not be read: each is marked (`runs_error`), and
/// the release is worth a look even when everything that was read is fine.
pub fn with_unread(release: &mut Value, unread: &BTreeSet<String>) {
    let mut keys = vec![];
    for e in release["executions"].as_array_mut().into_iter().flatten() {
        let k = e["key"].as_str().unwrap_or_default().to_string();
        if unread.contains(&k) {
            e["runs_error"] = json!(true);
            keys.push(k);
        }
    }
    if keys.is_empty() {
        return;
    }
    let reason = format!("Test results not read: {}", keys.join(", "));
    match release["reasons"].as_array_mut() {
        Some(list) => list.push(json!(reason)),
        None => release["reasons"] = json!([reason]),
    }
    if release["level"] != "risk" {
        release["level"] = json!("watch");
    }
    release["runs_error"] = json!(true);
}

impl Analyzer {
    /// The runs of executions, a few read at a time, and those whose results could not be read
    /// (executions without a test tool are in neither).
    async fn runs_of(
        &self,
        keys: Vec<String>,
    ) -> (BTreeMap<String, Vec<TestRun>>, BTreeSet<String>) {
        let read: Vec<(String, Result<Option<Vec<TestRun>>>)> = stream::iter(keys)
            .map(|k| async move {
                let r = self.jira.execution_runs(&k).await;
                (k, r)
            })
            .buffer_unordered(6)
            .collect()
            .await;
        let (mut runs, mut unread) = (BTreeMap::new(), BTreeSet::new());
        for (k, r) in read {
            match r {
                Ok(Some(r)) => {
                    runs.insert(k, r);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!("run results of {k} not read: {e:#}");
                    unread.insert(k);
                }
            }
        }
        (runs, unread)
    }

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
        today: Day,
    ) -> Result<Vec<Value>> {
        let versions = self.jira.versions(project).await?;
        let list = self.in_order(project, &versions).await;
        self.read_releases(project, list, Some(days), today).await
    }

    /// The released versions of the project, the newest first, with their figures as they are now:
    /// `most` of them. The second list has the names and dates of the others.
    pub async fn finished_releases(
        &self,
        project: &str,
        most: usize,
        today: Day,
    ) -> Result<(Vec<Value>, Vec<Value>)> {
        let versions = self.jira.versions(project).await?;
        let mut done: Vec<&Version> = versions.iter().filter(|v| v.released).collect();
        // Jira lists its versions in their order: of two without a date the later one is newer
        done.reverse();
        done.sort_by(|a, b| b.release_date.cmp(&a.release_date));
        let rest = done.split_off(done.len().min(most));
        let rest = rest.iter();
        let rest = rest.map(|v| json!({"name": v.name, "date": v.release_date}));
        let rest = rest.collect();
        Ok((self.read_releases(project, done, None, today).await?, rest))
    }

    /// These versions with their figures: those due within `days` and a few without a date, or
    /// (without `days`) all of them.
    async fn read_releases(
        &self,
        project: &str,
        list: Vec<&Version>,
        days: Option<i64>,
        today: Day,
    ) -> Result<Vec<Value>> {
        let rows: Option<BTreeMap<String, Value>> = self.store.latest_report(project)?.map(|r| {
            r["requirements"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| Some((x["key"].as_str()?.to_string(), x.clone())))
                .collect()
        });
        let (plans, executions) = self.plan_types_for(project).await;
        let kinds = Kinds {
            test: self.s.test_issue_type.clone(),
            stories: self.requirement_types_for(project).await,
            plans,
            executions,
            set: (self.test_set_type_for(project).await.0).unwrap_or_default(),
            bugs: crate::bugs::bug_types(&self.issue_type_names(project).await),
            ncrs: self.ncr_types_for(project).await.0,
        };
        let mine = plan_dates(&self.store);
        let mut out = Vec::new();
        let mut undated = 0;
        let mut planned: Vec<Vec<String>> = Vec::new();
        for v in list {
            match (days_until(&v.release_date, today), days) {
                (Some(d), Some(days)) if d > days => continue,
                (None, Some(_)) if undated >= MOST_UNDATED => continue,
                _ => {}
            }
            let mut issues = self
                .jira
                .search(
                    &crate::models::release_jql(project, &v.name),
                    MAX_RELEASE_ISSUES,
                )
                .await?;
            self.unlink_obsolete(project, &mut issues).await;
            if v.release_date.is_empty() && days.is_some() {
                if issues.is_empty() {
                    continue;
                }
                undated += 1;
            }
            // what the release's test plans hold, and their executions without a version
            let is_exec = |i: &Issue| is_type(i, &kinds.executions);
            let mut execs: Vec<Issue> = issues.iter().filter(|i| is_exec(i)).cloned().collect();
            let plans: Vec<&Issue> = issues.iter().filter(|i| is_type(i, &kinds.plans)).collect();
            planned.push(self.planned(&plans, &v.name, &mut execs).await);
            // the newest execution first: where the day of a run is not known, it is the last one
            execs.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.key.cmp(&a.key)));
            issues.retain(|i| !is_exec(i));
            issues.extend(execs);
            let mut r = release_status(project, v, &issues, &kinds, rows.as_ref(), today);
            r["changed_at"] = json!(issues.iter().map(|i| &i.updated).max());
            let trouble = |i: &&Issue| {
                let bug = is_type(i, &kinds.bugs) || crate::bugs::is_bug_name(&i.issue_type);
                !i.done && (bug || is_type(i, &kinds.ncrs))
            };
            let worst = |i: &&Issue| crate::notices::is_critical(i, &self.s.critical_severities);
            r["critical"] = json!(issues.iter().filter(trouble).filter(worst).count());
            let late: Vec<String> = issues
                .iter()
                .filter(|i| is_exec(i) && !i.done)
                .filter(|i| {
                    let own = mine.get(&i.key).map_or("", String::as_str);
                    target_date(&i.due_date, &i.end_date, own, None)
                        .is_some_and(|t| days_after_release(&t.0, t.1, &v.release_date).is_some())
                })
                .map(|i| i.key.clone())
                .collect();
            with_late(&mut r, &late);
            out.push(r);
        }
        // the test runs of their executions, a few at a time (the same reads as the test plans)
        let keys: Vec<String> = out
            .iter()
            .flat_map(|r| r["executions"].as_array().cloned().unwrap_or_default())
            .filter_map(|e| e["key"].as_str().map(String::from))
            .take(60)
            .collect();
        let (runs, unread) = self.runs_of(keys).await;
        for (r, planned) in out.iter_mut().zip(&planned) {
            let of = r["executions"].as_array().into_iter().flatten();
            let of = of.filter_map(|e| e["key"].as_str());
            let of = of.filter_map(|k| Some((k.to_string(), runs.get(k)?.clone())));
            let recent = RecentRuns {
                runs: of.collect(),
                ..Default::default()
            };
            with_runs(r, &self.with_days(recent).await, planned);
            with_unread(r, &unread);
        }
        Ok(out)
    }

    /// The unreleased versions. Of those without a date only a few are read: where there are
    /// more, the ones something changed in lately come first.
    async fn in_order<'a>(&self, project: &str, all: &'a [Version]) -> Vec<&'a Version> {
        let mut open: Vec<&Version> = all.iter().filter(|v| !v.released).collect();
        if open.iter().filter(|v| v.release_date.is_empty()).count() <= MOST_UNDATED {
            return open;
        }
        let q = format!(
            "project = \"{project}\" AND fixVersion in unreleasedVersions(\"{project}\") AND updated >= -30d ORDER BY updated DESC"
        );
        let recent = self.jira.search(&q, 100).await.unwrap_or_else(|e| {
            tracing::warn!("recent changes in the versions of {project} not read: {e:#}");
            vec![]
        });
        let place = |v: &&Version| {
            let its = |i: &Issue| i.fix_versions.contains(&v.name);
            recent.iter().position(its).unwrap_or(usize::MAX)
        };
        open.sort_by_cached_key(place);
        open
    }

    /// The run counts of these executions. A failed test that passed in a later run is not among
    /// the failing ones any more (`failed_tests`); the counts stay those of the execution.
    async fn without_retested(
        &self,
        issues: &[Issue],
        runs: BTreeMap<String, Vec<TestRun>>,
    ) -> BTreeMap<String, Value> {
        let mut newest: Vec<&Issue> = issues.iter().collect();
        newest.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.key.cmp(&a.key)));
        let of = newest.iter().map(|i| &i.key);
        let of = of.filter_map(|k| Some((k.clone(), runs.get(k)?.clone())));
        let done = issues.iter().filter(|i| i.done).map(|i| i.key.clone());
        let recent = RecentRuns {
            runs: of.collect(),
            done: done.collect(),
            ..Default::default()
        };
        let recent = self.with_days(recent).await;
        let last = recent.last();
        let still = |t: &Value| {
            let l = t.as_str().and_then(|t| last.get(t));
            l.is_none_or(|l| !crate::release::passed(&l.status))
        };
        let counts = |(k, r): (String, Vec<TestRun>)| {
            let mut c = run_counts(&r);
            if let Some(l) = c["failed_tests"].as_array_mut() {
                l.retain(still);
                // those that are to be run again in an open execution already
                let again = l.iter().filter_map(|t| {
                    let t = t.as_str()?;
                    Some((t.to_string(), json!(recent.waiting_in(t)?)))
                });
                let again: serde_json::Map<String, Value> = again.collect();
                c["again_in"] = json!(again);
            }
            (k, c)
        };
        runs.into_iter().map(counts).collect()
    }

    /// Open test plans and executions of the project, and those updated in the last 30 days.
    /// Executions get run counts where the test tool offers them.
    pub async fn test_plans(&self, project: &str, today: Day) -> Result<Vec<Value>> {
        self.test_plans_since(project, today, 30).await
    }

    /// Open test plans and executions, and those updated in the last `days`.
    pub async fn test_plans_since(
        &self,
        project: &str,
        today: Day,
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
        let versions = versions.unwrap_or_default();
        let mine = plan_dates(&self.store);
        let planned = crate::runs_for::planned(&self.store);
        let test_n = norm(&self.s.test_issue_type);
        let is_exec = |i: &Issue| exec_types.iter().any(|t| norm(t) == norm(&i.issue_type));
        // run counts of open executions (and recently finished ones), a few at a time
        let keys: Vec<String> = issues
            .iter()
            .filter(|i| is_exec(i))
            .take(60)
            .map(|i| i.key.clone())
            .collect();
        let (runs, unread) = self.runs_of(keys).await;
        let runs = self.without_retested(&issues, runs).await;
        let mut items: Vec<Value> = issues
            .iter()
            .map(|i| {
                let release = release_of(i, &versions, false);
                let ahead = release_of(i, &versions, true);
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
                    "release_date": release.map(|r| r.0),
                    "release_name": release.map(|r| r.1),
                    "next_release_date": ahead.map(|r| r.0),
                    "next_release_name": ahead.map(|r| r.1),
                    "created": i.created,
                    "fix_versions": i.release_versions(),
                    "tests": i.links.iter().filter(|l| norm(&l.issue_type) == test_n).count(),
                    "runs": runs.get(&i.key),
                    "runs_error": unread.contains(&i.key),
                    // the sprint or release it is for, where it says so itself
                    "for": crate::runs_for::said(i, planned.get(&i.key), &versions, today),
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

/// Set (or with "" remove) the own date of a plan or execution. False: too many are kept.
pub fn keep_date(store: &crate::store::Store, issue: &str, date: &str) -> Result<bool> {
    let mut kept = true;
    store.change_setting("plan_dates", |old| {
        let mut dates = match old {
            Some(Value::Object(m)) => m,
            _ => Default::default(),
        };
        if date.is_empty() {
            dates.remove(issue);
        } else if !dates.contains_key(issue) && dates.len() >= 5000 {
            kept = false;
        } else {
            dates.insert(issue.to_string(), json!(date));
        }
        Ok(Value::Object(dates))
    })?;
    Ok(kept)
}

/// Days before its date that a release is named among what waits.
const RELEASE_NEAR: i64 = 14;

/// What waits in a project's test runs and releases: the tests that failed and have not passed
/// since, the open executions past their date, and the next release when it is near, late or at
/// risk.
pub fn waiting(plans: &[Value], releases: &[Value]) -> Value {
    let execs = || plans.iter().filter(|i| i["kind"] == "execution");
    let keys = |l: Vec<&Value>| -> Vec<Value> { l.iter().map(|i| i["key"].clone()).collect() };
    let failed = |e: &Value| -> BTreeSet<String> {
        let l = e["runs"]["failed_tests"].as_array().into_iter().flatten();
        l.filter_map(|t| t.as_str().map(String::from)).collect()
    };
    let tests: BTreeSet<String> = execs().flat_map(failed).collect();
    let of = execs().filter(|e| !failed(e).is_empty()).collect();
    let late = execs().filter(|e| e["overdue"] == true).collect();
    let next = releases.iter().find(|r| {
        let near = r["days_left"].as_i64().is_some_and(|d| d <= RELEASE_NEAR);
        near || r["level"] == "risk"
    });
    json!({
        "failed_tests": tests.len(),
        "failed_in": keys(of),
        "overdue": keys(late),
        "open": execs().filter(|e| e["done"] != true)
            .map(|e| json!({"key": e["key"], "summary": e["summary"]}))
            .collect::<Vec<_>>(),
        "release": next.map(|r| json!({
            "name": r["version"], "days_left": r["days_left"], "level": r["level"],
            "reason": r["reasons"][0],
        })),
    })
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

/// The release a plan or execution belongs to, as (date, name): the earliest dated one of its
/// Fix and Affects Version/s. `ahead`: only of those not released yet.
pub fn release_of<'a>(
    i: &Issue,
    versions: &'a [crate::models::Version],
    ahead: bool,
) -> Option<(&'a str, &'a str)> {
    i.release_versions()
        .iter()
        .filter_map(|n| versions.iter().find(|v| &v.name == n))
        .filter(|v| !v.release_date.is_empty() && !(ahead && v.released))
        .map(|v| (v.release_date.as_str(), v.name.as_str()))
        .min()
}

/// Days a plan or execution ends after its release: only for a date of its own, not one taken
/// from the release.
pub fn days_after_release(target: &str, source: &str, release: &str) -> Option<i64> {
    let (end, release) = (crate::dates::day(target)?, crate::dates::day(release)?);
    Some(days_between(release, end)).filter(|d| *d > 0 && source != "release")
}

/// Add to a release what is still being tested after its date: `late` are the keys of its open
/// executions that end later.
pub fn with_late(release: &mut Value, late: &[String]) {
    if late.is_empty() {
        return;
    }
    let (what, end) = if late.len() == 1 {
        ("test execution", "ends")
    } else {
        ("test executions", "end")
    };
    let mut why = format!(
        "{} {what} {end} after the release date: {}",
        late.len(),
        late.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
    );
    if late.len() > 3 {
        why += ", …";
    }
    if let Some(r) = release["reasons"].as_array_mut() {
        r.push(json!(why));
    }
    if release["level"] != "risk" {
        release["level"] = json!("watch");
    }
}

/// Set an item's date (`due_date`, `due_source`, `due_release`, `days_to_due`, `overdue`) from
/// its Jira due date, planned end date, the lead's own date `mine` and its release date.
pub fn retarget(item: &mut Value, mine: Option<&str>, today: Day) {
    let s = |k: &str| item[k].as_str().unwrap_or("").to_string();
    let (due, end, release, release_name, ahead) = (
        s("jira_due"),
        s("end_date"),
        s("release_date"),
        s("release_name"),
        s("next_release_date"),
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
    item["days_after_release"] = json!(target
        .as_ref()
        .filter(|_| item["done"] != true)
        .and_then(|t| days_after_release(&t.0, t.1, &ahead)));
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
        _ => "⚪ Not read",
    }
}

/// "in 3 days", "today", "tomorrow", "2 days overdue".
fn when_words(days: i64) -> String {
    match days {
        d if d < 0 => format!("{} day{} overdue", -d, if d == -1 { "" } else { "s" }),
        0 => "today".into(),
        1 => "tomorrow".into(),
        d => format!("in {d} days"),
    }
}

fn joined(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("; ")
}

/// The test runs of a release in a few words: "3 of 6 run, 1 failed".
pub fn release_runs_words(r: &Value) -> String {
    let runs = &r["runs"];
    let execs = r["executions"].as_array().map_or(0, Vec::len);
    if runs.is_object() {
        let n = |k: &str| runs[k].as_u64().unwrap_or(0);
        format!(
            "{} of {} run, {} failed",
            n("total") - n("todo") - n("executing"),
            n("total"),
            n("fail")
        ) + if r["runs_error"] == true {
            " (some results not read)"
        } else {
            ""
        }
    } else if execs > 0 {
        format!(
            "{execs} execution{}, no results read",
            if execs == 1 { "" } else { "s" }
        )
    } else {
        "no test execution".into()
    }
}

/// So many releases at risk, and projects per line, are named in the short status report.
const MOST_IN_BRIEF: usize = 8;

/// How many of the open test executions each project has: "SHOP 2, PAY 1"; with `runs`, how many
/// of their test runs: "SHOP 1 of 4".
fn per_project(of: &[&Value], runs: Option<&str>, name: &dyn Fn(&Value) -> String) -> String {
    let mut by: Vec<(&str, u64, u64)> = Vec::new();
    for i in of {
        let p = i["project"].as_str().unwrap_or("");
        let n = |k: &str| i["runs"][k].as_u64().unwrap_or(0);
        let (a, b) = runs.map_or((1, 0), |k| (n(k), n("total")));
        match by.iter_mut().find(|x| x.0 == p) {
            Some(x) => (x.1, x.2) = (x.1 + a, x.2 + b),
            None => by.push((p, a, b)),
        }
    }
    by.sort_by_key(|x| (std::cmp::Reverse(x.1), x.0));
    let word = |(p, a, b): &(&str, u64, u64)| match (name(&json!(p)), runs) {
        (p, Some(_)) => format!("{p} {a} of {b}"),
        (p, None) => format!("{p} {a}"),
    };
    let mut out: Vec<String> = by.iter().take(MOST_IN_BRIEF).map(word).collect();
    if by.len() > MOST_IN_BRIEF {
        out.push(format!("and {} more", by.len() - MOST_IN_BRIEF));
    }
    out.join(", ")
}

/// Leave in the data of the status report only the items `ids`, and the releases and test plans of
/// their Jira projects.
pub fn narrow(
    portfolio: &mut Value,
    releases: &mut Value,
    plans: &mut Value,
    ids: &std::collections::BTreeSet<String>,
) {
    let has = |v: &Value| v.as_str().is_some_and(|id| ids.contains(id));
    let mut projects: Vec<Value> = vec![];
    if let Some(all) = portfolio["projects"].as_array_mut() {
        all.retain(|p| has(&p["id"]));
        projects.extend(all.iter().map(|p| p["key"].clone()));
    }
    for (v, lists) in [
        (releases, ["releases", "errors", "stale"]),
        (&mut *plans, ["items", "errors", "stale"]),
    ] {
        for l in lists {
            if let Some(all) = v[l].as_array_mut() {
                all.retain(|x| projects.contains(&x["project"]));
            }
        }
    }
    let items = plans["items"].as_array().cloned().unwrap_or_default();
    plans["workload"] = json!(workload(&items));
}

/// What the status report says besides the projects, releases and test plans.
#[derive(Default)]
pub struct ReportParts {
    /// What it is about ("Customer: Alfa"); none: everything
    pub scope: Option<String>,
    /// The lines about products and projects (`crate::portfolio::export::markdown`)
    pub products: Vec<String>,
    /// What changed since last month (`crate::portfolio::trend::line`), and its figures
    pub trend: Option<String>,
    pub changes: Value,
    /// The general picture, with counts per project in place of single test executions
    pub brief: bool,
}

/// The status report as Markdown (for email, Confluence or Teams): a summary and what needs
/// attention first, then projects, releases, test plans and the workload.
pub fn status_markdown(
    portfolio: &Value,
    releases: &Value,
    plans: &Value,
    more: &ReportParts,
    today: Day,
) -> String {
    let brief = more.brief;
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut out = vec![format!("# Test status — {}", today), String::new()];
    if let Some(scope) = &more.scope {
        out.extend([scope.replace(['\n', '\r'], " "), String::new()]);
    }
    let all = portfolio["projects"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let (made, projects): (Vec<Value>, Vec<Value>) =
        all.iter().cloned().partition(|p| p["kind"] == "product");
    let named = |key: &Value| {
        let item = all.iter().find(|p| p["key"] == *key);
        item.map_or_else(|| s(key), |p| s(&p["name"]))
    };
    let rels = releases["releases"].as_array().cloned().unwrap_or_default();
    let items = plans["items"].as_array().cloned().unwrap_or_default();
    let open: Vec<&Value> = items.iter().filter(|i| i["done"] != true).collect();
    let standing = |of: &[Value], what: &str| {
        let count = |l: &str| of.iter().filter(|p| p["health"]["level"] == l).count();
        format!(
            "- {} {what}{}: {} on track, {} to watch, {} at risk{}.",
            of.len(),
            if of.len() == 1 { "" } else { "s" },
            count("good"),
            count("watch"),
            count("risk"),
            match count("unknown") {
                0 => String::new(),
                n => format!(", {n} not read"),
            }
        )
    };

    // ---- summary
    out.push("## Summary".into());
    if !projects.is_empty() || made.is_empty() {
        out.push(standing(&projects, "project"));
    }
    if !made.is_empty() {
        out.push(standing(&made, "product"));
    }
    let total = |k: &str| -> u64 {
        let of = all.iter().map(|p| p["facts"][k].as_u64().unwrap_or(0));
        of.sum()
    };
    let (reqs, covered) = (total("stories"), total("with_test"));
    if reqs > 0 {
        out.push(format!(
            "- Stories with a test: {:.0}% ({covered} of {reqs}).",
            100.0 * covered as f64 / reqs as f64
        ));
    }
    let soon: Vec<&Value> = rels
        .iter()
        .filter(|r| r["days_left"].as_i64().is_some_and(|d| d <= 14))
        .collect();
    let ahead = |r: &&&Value| r["days_left"].as_i64().is_some_and(|d| d >= 0);
    let next: Vec<&&Value> = soon.iter().filter(ahead).collect();
    let next_risk = next.iter().filter(|r| r["level"] == "risk").count();
    out.push(if next.is_empty() {
        "- No releases due in the next 14 days.".into()
    } else {
        format!(
            "- Releases in the next 14 days: {}, {next_risk} at risk.",
            next.len()
        )
    });
    if soon.len() > next.len() {
        out.push(format!("- Overdue releases: {}.", soon.len() - next.len()));
    }
    let mut runs = (0u64, 0u64, 0u64);
    for i in open.iter().filter(|i| i["runs"].is_object()) {
        let n = |k: &str| i["runs"][k].as_u64().unwrap_or(0);
        runs.0 += n("total");
        runs.1 += n("total") - n("todo") - n("executing");
        runs.2 += n("fail");
    }
    if runs.0 > 0 {
        out.push(format!(
            "- Test runs in open executions: {} of {} run, {} failed.",
            runs.1, runs.0, runs.2
        ));
    }
    let overdue: Vec<&Value> = open
        .iter()
        .copied()
        .filter(|i| i["overdue"] == true)
        .collect();
    if !overdue.is_empty() {
        out.push(format!(
            "- Overdue test plans and executions: {}.",
            overdue.len()
        ));
    }
    let ncrs = total("open_ncrs");
    if ncrs > 0 {
        out.push(format!("- Open NCRs: {ncrs}."));
    }
    out.extend(more.trend.clone());

    // ---- what needs attention, most urgent first
    out.push(String::new());
    out.push("## Needs attention".into());
    let mut att = Vec::new();
    let risky: Vec<&&Value> = soon.iter().filter(|r| r["level"] == "risk").collect();
    let shown = if brief { MOST_IN_BRIEF } else { risky.len() };
    for r in risky.iter().take(shown) {
        att.push(format!(
            "- {} {} release on {} ({}): {}",
            named(&r["project"]),
            s(&r["version"]),
            s(&r["release_date"]),
            when_words(r["days_left"].as_i64().unwrap_or(0)),
            joined(&r["reasons"])
        ));
    }
    if risky.len() > shown {
        att.push(format!("- {} more releases at risk", risky.len() - shown));
    }
    let late = |i: &&Value| i["overdue"] != true && i["days_after_release"].is_i64();
    let fails = |i: &&Value| i["runs"]["fail"].as_u64().unwrap_or(0) > 0;
    if brief {
        let late: Vec<&Value> = open.iter().copied().filter(late).collect();
        let bad: Vec<&Value> = open.iter().copied().filter(fails).collect();
        for (what, of, n) in [
            ("Overdue test plans and executions", &overdue, None),
            ("Test executions that end after the release", &late, None),
            ("Failed test runs", &bad, Some("fail")),
        ] {
            if !of.is_empty() {
                att.push(format!("- {what}: {}", per_project(of, n, &named)));
            }
        }
    } else {
        for i in &overdue {
            att.push(format!(
                "- {} {}: {} ({})",
                s(&i["key"]),
                md_cell(&s(&i["summary"])),
                when_words(i["days_to_due"].as_i64().unwrap_or(-1)),
                i["assignee"]
                    .as_str()
                    .filter(|a| !a.is_empty())
                    .unwrap_or("unassigned")
            ));
        }
        for i in open.iter().filter(|i| i["overdue"] != true) {
            if let Some(d) = i["days_after_release"].as_i64() {
                att.push(format!(
                    "- {} {}: ends {d} day{} after the release {}",
                    s(&i["key"]),
                    md_cell(&s(&i["summary"])),
                    if d == 1 { "" } else { "s" },
                    s(&i["next_release_name"])
                ));
            }
        }
        for i in open
            .iter()
            .filter(|i| i["runs"]["fail"].as_u64().unwrap_or(0) > 0)
        {
            att.push(format!(
                "- {} {}: {} of {} test runs failed",
                s(&i["key"]),
                md_cell(&s(&i["summary"])),
                i["runs"]["fail"],
                i["runs"]["total"]
            ));
        }
    }
    let at_risk = |p: &&Value| p["health"]["level"] == "risk";
    for p in projects.iter().chain(&made).filter(at_risk) {
        att.push(format!(
            "- {}: {}",
            md_cell(&s(&p["name"])),
            joined(&p["health"]["reasons"])
        ));
    }
    if att.is_empty() {
        out.push("Nothing needs attention right now.".into());
    } else {
        out.extend(att);
    }

    // ---- projects
    out.extend_from_slice(&more.products);
    for (title, head, of) in [
        ("## Projects", "Project", &projects),
        ("## Products", "Product", &made),
    ] {
        if of.is_empty() {
            continue;
        }
        out.extend([
            String::new(),
            title.into(),
            format!("| {head} | Status | Stories with a test | Open NCRs | Notes |"),
            "|---|---|---|---|---|".into(),
        ]);
        for p in of {
            let n = |k: &str| p["facts"][k].as_u64().unwrap_or(0);
            let (stories, tested) = (n("stories"), n("with_test"));
            out.push(format!(
                "| {} | {} | {} | {} | {} |",
                md_cell(&s(&p["name"])),
                level_word(&p["health"]["level"]),
                match stories {
                    0 => "–".into(),
                    _ => format!(
                        "{:.0}% ({tested} of {stories})",
                        100.0 * tested as f64 / stories as f64
                    ),
                },
                n("open_ncrs"),
                md_cell(&joined(&p["health"]["reasons"])),
            ));
        }
    }

    // ---- releases
    out.push(String::new());
    out.push("## Releases coming up".into());
    if rels.is_empty() {
        out.push("No unreleased versions due in this period.".into());
    } else {
        out.push("| Release | Date | Status | Stories done | With a test | Test runs | Open NCRs and bugs | Notes |".into());
        out.push("|---|---|---|---|---|---|---|---|".into());
        for r in &rels {
            let when = match r["days_left"].as_i64() {
                Some(d) if d < 0 => format!("{} (overdue {} d)", s(&r["release_date"]), -d),
                Some(d) => format!("{} (in {d} d)", s(&r["release_date"])),
                None => "no date".into(),
            };
            out.push(format!(
                "| {} {} | {} | {} | {} / {} | {} / {} | {} | {} | {} |",
                md_cell(&named(&r["project"])),
                md_cell(&s(&r["version"])),
                when,
                level_word(&r["level"]),
                r["done"],
                r["stories"],
                r["with_tests"],
                r["stories"],
                release_runs_words(r),
                open_troubles(r),
                md_cell(&joined(&r["reasons"])),
            ));
        }
    }

    // ---- test plans and executions
    if !brief {
        out.push(String::new());
        out.push("## Test plans and executions".into());
        if open.is_empty() {
            out.push("None open.".into());
        } else {
            out.push("| Key | Type | Summary | Status | Assignee | Due | Runs |".into());
            out.push("|---|---|---|---|---|---|---|".into());
            for i in &open {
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
                    s(&i["key"]),
                    md_cell(&s(&i["type"])),
                    md_cell(&s(&i["summary"])),
                    md_cell(&s(&i["status"])),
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
    }

    // ---- workload
    let wl = plans["workload"].as_array().cloned().unwrap_or_default();
    if !wl.is_empty() {
        out.push(String::new());
        out.push("## Workload".into());
        out.push("| Person | Open | Overdue | Due within a week |".into());
        out.push("|---|---|---|---|".into());
        for w in wl {
            out.push(format!(
                "| {} | {} | {} | {} |",
                md_cell(
                    w["assignee"]
                        .as_str()
                        .filter(|a| !a.is_empty())
                        .unwrap_or("Unassigned")
                ),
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
            let f = &p["facts"];
            let stories = f["stories"].as_f64().filter(|n| *n > 0.0);
            let share = stories.zip(f["with_test"].as_f64()).map(|(all, n)| n / all);
            vec![
                s(&p["name"]),
                text(match p["kind"].as_str() {
                    Some("product") => "Product",
                    _ => "Project",
                }),
                s(&p["customer"]),
                s(&p["family"]),
                s(&p["key"]),
                s(&p["health"]["level"]),
                n(&f["stories"]),
                n(&f["with_test"]),
                share.map_or(text(""), |x| Cell::Num((100.0 * x).round())),
                n(&f["ran"]),
                n(&f["failed"]),
                n(&f["open_ncrs"]),
                n(&f["open_bugs"]),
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
            ("Name", 28.0),
            ("Type", 10.0),
            ("Customer", 20.0),
            ("Family", 20.0),
            ("Jira project", 12.0),
            ("Status", 10.0),
            ("Stories", 9.0),
            ("With a test", 11.0),
            ("With a test %", 12.0),
            ("Tests run", 10.0),
            ("Failed", 9.0),
            ("Open NCRs", 10.0),
            ("Open bugs", 10.0),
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
                Cell::Num(open_troubles(r) as f64),
                Cell::Num(r["executions"].as_array().map_or(0, Vec::len) as f64),
                n(&r["runs"]["total"]),
                n(&r["runs"]["pass"]),
                n(&r["runs"]["fail"]),
                r["runs"]["total"]
                    .as_u64()
                    .map(|t| {
                        let rest = r["runs"]["todo"].as_u64().unwrap_or(0)
                            + r["runs"]["executing"].as_u64().unwrap_or(0);
                        Cell::Num(rest.min(t) as f64)
                    })
                    .unwrap_or(Cell::Text(String::new())),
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
            ("Open NCRs and bugs", 12.0),
            ("Executions", 11.0),
            ("Test runs", 10.0),
            ("Passed", 8.0),
            ("Failed", 8.0),
            ("Not run", 9.0),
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
    fn what_waits_in_the_runs() {
        let exec = |key: &str, failed: &[&str], overdue: bool| json!({"key": key, "kind": "execution", "overdue": overdue, "runs": {"failed_tests": failed}});
        let plans = [
            exec("E-1", &["T-1", "T-2"], true),
            exec("E-2", &["T-1"], false),
            exec("E-3", &[], false),
            json!({"key": "P-1", "kind": "plan", "overdue": true}),
        ];
        let release = |name: &str, days: i64, level: &str| json!({"version": name, "days_left": days, "level": level, "reasons": ["why"]});
        let far = release("3.0", 60, "ok");
        let w = waiting(&plans, &[far.clone(), release("2.4", 3, "watch")]);
        assert_eq!(w["failed_tests"], 2);
        assert_eq!(w["failed_in"], json!(["E-1", "E-2"]));
        assert_eq!(w["overdue"], json!(["E-1"]));
        assert_eq!(w["release"]["name"], "2.4");
        // a release that is far away and well is not something that waits
        assert_eq!(waiting(&[], &[far])["release"], Value::Null);
    }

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

    fn day(s: &str) -> Day {
        crate::dates::day(s).unwrap()
    }

    #[test]
    fn a_line_of_the_short_report_names_only_the_first_projects() {
        let runs = |p: String, n: u64| json!({"project": p, "runs": {"fail": n, "total": 20}});
        let of: Vec<Value> = (1..=10).map(|n| runs(format!("P{n}"), n)).collect();
        let of: Vec<&Value> = of.iter().collect();
        let name = |v: &Value| format!("{} X", v.as_str().unwrap_or(""));
        let line = per_project(&of, Some("fail"), &name);
        assert!(line.starts_with("P10 X 10 of 20, P9 X 9 of 20, "), "{line}");
        assert!(line.ends_with(", P3 X 3 of 20, and 2 more"), "{line}");
        assert_eq!(per_project(&of[..1], None, &name), "P1 X 1");
    }

    #[test]
    fn a_status_needs_no_analysis() {
        let att = json!({"tests_to_update": 0});
        let usual = Limits::default();
        let level = |f: &Facts, recurred| {
            let h = project_health(Some(f), None, None, &att, recurred, &usual);
            let reasons = h["reasons"].as_array().unwrap().len();
            (h["level"].as_str().unwrap().to_string(), reasons)
        };
        let nothing = project_health(None, None, None, &att, 0, &usual);
        assert_eq!(nothing["level"], "unknown");
        let good = Facts {
            stories: 10,
            with_test: 9,
            ran: 40,
            ..Default::default()
        };
        assert_eq!(level(&good, 0), ("good".into(), 0));
        // a recurred NCR, too few tests or many failed ones are a risk
        assert_eq!(level(&good, 1), ("risk".into(), 1));
        let few = Facts {
            with_test: 4,
            ..good.clone()
        };
        assert_eq!(level(&few, 0), ("risk".into(), 1));
        let failed = |failed| Facts {
            failed,
            ..good.clone()
        };
        assert_eq!(level(&failed(4), 0), ("risk".into(), 1));
        assert_eq!(level(&failed(3), 0), ("watch".into(), 1));
        // a few failed tests and open NCRs are told, but every project has some
        assert_eq!(level(&failed(2), 0), ("watch".into(), 1));
        assert_eq!(level(&failed(1), 0), ("good".into(), 1));
        let ncrs = |open_ncrs| Facts {
            open_ncrs,
            ..good.clone()
        };
        assert_eq!(level(&ncrs(4), 0), ("good".into(), 1));
        assert_eq!(level(&ncrs(5), 0), ("watch".into(), 1));
        // read long ago; what decides the level comes first
        let old = Facts {
            open_ncrs: 1,
            read_at: "2020-01-01T00:00:00Z".into(),
            ..good.clone()
        };
        assert_eq!(level(&old, 0), ("watch".into(), 2));
        let h = project_health(Some(&old), None, None, &att, 0, &usual);
        assert_eq!(h["reasons"][1], "1 open NCR");
        // the analyses tell that the coverage fell
        let of =
            |pct: f64| json!({"totals": {"coverage_pct": pct, "requirements": 10, "covered": 9}});
        let h = project_health(
            Some(&good),
            Some(&of(82.0)),
            Some(&of(90.0)),
            &att,
            0,
            &usual,
        );
        assert_eq!(h["reasons"], json!(["Coverage dropped from 90% to 82%"]));
        // one open issue of the highest severity outweighs many others
        let critical = Facts {
            critical: 1,
            open_bugs: 1,
            ..good.clone()
        };
        assert_eq!(level(&critical, 0), ("risk".into(), 1));
        // the limits can be changed
        let own = |f: &Facts, l: Limits| {
            let h = project_health(Some(f), None, None, &att, 0, &l);
            h["level"].as_str().unwrap().to_string()
        };
        let mut l = usual;
        l.critical_risk = 0;
        assert_eq!(own(&critical, l), "good");
        l.critical_risk = 2;
        assert_eq!(own(&critical, l), "watch");
        l.coverage_risk = 30.0;
        assert_eq!(own(&few, l), "watch");
        l.coverage_watch = 40.0;
        assert_eq!(own(&few, l), "good");
        // not read for the Portfolio yet: the figures of the analysis
        let f = Facts::of_analysis(Some(&of(90.0)), &json!({"open_ncrs": 2}), "").unwrap();
        assert_eq!((f.stories, f.with_test, f.open_ncrs), (10, 9, 2));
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
            story("A-7", true),
            Issue {
                key: "A-3".into(),
                issue_type: "Bug".into(),
                links: story("x", true).links,
                ..Default::default()
            },
            // neither is a story without a test
            Issue {
                key: "A-5".into(),
                issue_type: "NCR".into(),
                ..Default::default()
            },
            Issue {
                key: "A-6".into(),
                issue_type: "Epic".into(),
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
            ..Default::default()
        };
        let kinds = Kinds {
            test: "Test".into(),
            stories: vec!["Story".into(), "Bug".into()],
            plans: vec!["Test Plan".into()],
            executions: vec!["Test Execution".into()],
            ncrs: vec!["NCR".into()],
            ..Default::default()
        };
        // far away: an untested story is something to watch
        let r = release_status("A", &v, &issues, &kinds, None, day("2025-12-01"));
        assert_eq!(r["stories"], 4);
        assert_eq!(r["with_tests"], 3);
        assert_eq!(r["open_bugs"].as_array().unwrap().len(), 1);
        assert_eq!(r["open_ncrs"].as_array().unwrap().len(), 1);
        assert_eq!(r["executions"].as_array().unwrap().len(), 1);
        assert_eq!(r["level"], "watch", "{r}");
        // five days before: the untested story and the open bug are a risk
        let r = release_status("A", &v, &issues, &kinds, None, day("2026-01-05"));
        assert_eq!(r["level"], "risk");
        // overdue
        let r = release_status("A", &v, &issues, &kinds, None, day("2026-01-12"));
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
        let r = release_status("A", &v, &issues, &kinds, Some(&rows), day("2025-12-01"));
        assert_eq!(r["with_tests"], 4);
        assert_eq!(r["weak"].as_array().unwrap().len(), 1);
        // every story has a test, nothing is open: on track, analysed or not
        let r = release_status("A", &v, &issues[..1], &kinds, None, day("2025-12-01"));
        assert_eq!(r["level"], "good", "{r}");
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
    fn release_test_runs() {
        let release = |days: i64| {
            json!({"days_left": days, "level": "good", "reasons": [],
                   "executions": [{"key": "A-9"}, {"key": "A-10"}]})
        };
        let of = |exec: &str, runs: &[(&str, &str)]| {
            let run = |(test, status): &(&str, &str)| TestRun {
                test: test.to_string(),
                status: status.to_string(),
            };
            (exec.to_string(), runs.iter().map(run).collect::<Vec<_>>())
        };
        let read = |runs: Vec<(String, Vec<TestRun>)>| RecentRuns {
            runs,
            ..Default::default()
        };
        let first = [("T-1", "PASS"), ("T-2", "PASS"), ("T-3", "FAIL")];
        let runs = read(vec![of("A-9", &first)]);
        // T-4 is in the release's test plan and in no execution
        let planned = ["T-3".to_string(), "T-4".to_string()];
        // far away: a failed test is worth a look
        let mut r = release(30);
        with_runs(&mut r, &runs, &planned);
        assert_eq!(r["runs"]["total"], 4);
        assert_eq!(r["executions"][0]["runs"]["fail"], 1);
        assert!(r["executions"][1]["runs"].is_null());
        assert_eq!(r["level"], "watch");
        assert_eq!(r["reasons"], json!(["1 of 4 tests failed"]));
        assert_eq!(release_runs_words(&r), "3 of 4 run, 1 failed");
        // it passed its retest: each test counts once, with its last result
        let mut r = release(30);
        let retest = of("A-10", &[("T-3", "PASS"), ("T-1", "TODO")]);
        with_runs(&mut r, &read(vec![retest, of("A-9", &first)]), &[]);
        assert_eq!(r["reasons"], json!([]));
        assert_eq!(r["runs"]["pass"], 3);
        assert_eq!(r["runs"]["total"], 3);
        assert_eq!(r["executions"][0]["runs"]["fail"], 1);
        // a few failed ones are told, but do not change the status yet
        let names: Vec<String> = (0..100).map(|n| format!("T-{n}")).collect();
        let status = |n: usize| if n < 3 { "FAIL" } else { "PASS" };
        let few = names.iter().enumerate();
        let few: Vec<(&str, &str)> = few.map(|(n, t)| (t.as_str(), status(n))).collect();
        let mut r = release(30);
        with_runs(&mut r, &read(vec![of("A-9", &few)]), &[]);
        assert_eq!(r["level"], "good");
        assert_eq!(r["reasons"], json!(["3 of 100 tests failed"]));
        // close: a risk, and the tests not run yet are named
        let mut r = release(3);
        with_runs(&mut r, &runs, &planned);
        assert_eq!(r["level"], "risk");
        assert_eq!(
            r["reasons"],
            json!(["1 of 4 tests failed", "1 of 4 tests not run yet"])
        );
        // no results read: nothing changes
        let mut r = release(3);
        with_runs(&mut r, &RecentRuns::default(), &planned);
        assert!(r["runs"].is_null());
        assert_eq!(r["level"], "good");
        assert_eq!(release_runs_words(&r), "2 executions, no results read");
    }

    fn in_brief() -> ReportParts {
        ReportParts {
            brief: true,
            ..Default::default()
        }
    }

    #[test]
    fn status_report_starts_with_a_summary() {
        let portfolio = json!({"projects": [
            {"key": "A", "name": "Alpha", "health": {"level": "risk", "reasons": ["1 resolved NCR recurred"]},
             "facts": {"stories": 4, "with_test": 2, "open_ncrs": 2}},
            {"key": "B", "name": "Beta", "health": {"level": "good", "reasons": []},
             "facts": {"stories": 6, "with_test": 6, "open_ncrs": 0}},
            {"key": "C", "name": "Core", "kind": "product", "health": {"level": "unknown", "reasons": ["Not read yet"]},
             "facts": null}]});
        let releases = json!({"releases": [
            {"project": "A", "version": "1.0", "release_date": "2026-01-05", "days_left": 4,
             "level": "risk", "reasons": ["1 of 4 tests failed"], "stories": 4, "done": 1,
             "with_tests": 2, "open_bugs": [], "executions": [{"key": "A-9"}],
             "runs": {"pass": 2, "fail": 1, "todo": 1, "executing": 0, "total": 4}}]});
        let plans = json!({"items": [
            {"key": "A-9", "project": "A", "summary": "1.0 regression", "type": "Test Execution", "status": "In Progress",
             "assignee": "", "due_date": "2025-12-30", "days_to_due": -2, "overdue": true, "done": false,
             "runs": {"pass": 2, "fail": 1, "todo": 1, "executing": 0, "total": 4}}],
            "workload": [{"assignee": "", "open": 1, "overdue": 1, "due_soon": 0}]});
        let md = status_markdown(
            &portfolio,
            &releases,
            &plans,
            &ReportParts::default(),
            day("2026-01-01"),
        );
        let summary = md.find("## Summary").unwrap();
        let attention = md.find("## Needs attention").unwrap();
        assert!(summary < attention && attention < md.find("## Projects").unwrap());
        for line in [
            "- 2 projects: 1 on track, 0 to watch, 1 at risk.",
            "- 1 product: 0 on track, 0 to watch, 0 at risk, 1 not read.",
            "- Stories with a test: 80% (8 of 10).",
            "- Releases in the next 14 days: 1, 1 at risk.",
            "- Test runs in open executions: 3 of 4 run, 1 failed.",
            "- Overdue test plans and executions: 1.",
            "- Open NCRs: 2.",
            "- Alpha 1.0 release on 2026-01-05 (in 4 days): 1 of 4 tests failed",
            "- A-9 1.0 regression: 2 days overdue (unassigned)",
            "- A-9 1.0 regression: 1 of 4 test runs failed",
            "- Alpha: 1 resolved NCR recurred",
            "| Alpha | 🔴 At risk | 50% (2 of 4) | 2 | 1 resolved NCR recurred |",
            "| Core | ⚪ Not read | – | 0 | Not read yet |",
            "| Project | Status | Stories with a test | Open NCRs | Notes |",
            "| Alpha 1.0 | 2026-01-05 (in 4 d) | 🔴 At risk | 1 / 4 | 2 / 4 | 3 of 4 run, 1 failed | 0 |",
            "| Unassigned | 1 | 1 | 0 |",
        ] {
            assert!(md.contains(line), "{line}\n{md}");
        }
        // in short: the same figures, test plans and executions counted per project
        let md = status_markdown(
            &portfolio,
            &releases,
            &plans,
            &in_brief(),
            day("2026-01-01"),
        );
        for line in [
            "- 2 projects: 1 on track, 0 to watch, 1 at risk.",
            "- Overdue test plans and executions: Alpha 1",
            "- Failed test runs: Alpha 1 of 4",
            "| Unassigned | 1 | 1 | 0 |",
        ] {
            assert!(md.contains(line), "{line}\n{md}");
        }
        assert!(!md.contains("A-9"), "{md}");

        // many releases: some past their date, which are not among the next 14 days
        let many: Vec<Value> = (0..12)
            .map(|n| {
                json!({"project": format!("P{n}"), "version": "1.0", "release_date": "2025-12-30",
                    "days_left": if n < 10 { -2 } else { 3 }, "level": "risk", "reasons": ["late"],
                    "stories": 1, "done": 0, "with_tests": 0, "open_bugs": [], "executions": []})
            })
            .collect();
        let releases = json!({ "releases": many });
        let md = status_markdown(
            &portfolio,
            &releases,
            &plans,
            &in_brief(),
            day("2026-01-01"),
        );
        assert!(md.contains("- Releases in the next 14 days: 2, 2 at risk."));
        assert!(md.contains("- Overdue releases: 10."), "{md}");
        assert!(md.contains("- 4 more releases at risk"), "{md}");
        assert!(!md.contains("- P9 1.0 release on"), "{md}");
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
            ..Default::default()
        };
        let r = release_status(
            "A",
            &v,
            &issues,
            &Kinds {
                test: "Test".into(),
                plans: vec!["Test Plan".into()],
                executions: vec!["Test Execution".into()],
                ..Default::default()
            },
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
