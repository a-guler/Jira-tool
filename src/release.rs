//! Regression set for a release: which existing tests to run for a fix version, and why.
//!
//! No AI: tests of the stories in the release must run; tests of other stories in the same
//! components follow, ordered by risk (story priority, NCRs in the component, earlier problems).
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::{coverage_map, Analyzer};
use crate::jira::NewIssue;
use crate::lead::run_kind;
use crate::models::{Issue, TestRun};

fn priority_weight(p: &str) -> u32 {
    match p.to_lowercase().as_str() {
        "highest" | "blocker" | "critical" => 4,
        "high" | "major" => 3,
        "medium" => 2,
        "low" | "minor" => 1,
        _ => 1,
    }
}

fn severity_weight(s: &str) -> u32 {
    match s.to_lowercase().as_str() {
        "critical" | "blocker" => 4,
        "major" | "high" => 3,
        "minor" | "medium" => 2,
        _ => 1,
    }
}

/// One test in the set.
struct Pick {
    tier: u8, // 0 must, 1 should, 2 could
    score: u32,
    reasons: Vec<String>,
    stories: BTreeSet<String>,
}

/// A test's latest result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LastRun {
    pub status: String,
    /// Empty: only the result itself is known (see [`Analyzer::last_results`])
    pub execution: String,
    /// The day it was run (YYYY-MM-DD), where that was read
    pub day: String,
}

pub use crate::run_status::is_result;

/// The results of the project's recent test executions, newest first.
#[derive(Clone, Default)]
pub struct RecentRuns {
    pub runs: Vec<(String, Vec<crate::models::TestRun>)>,
    /// The day a test was run in an execution (execution, test), for tests with different results
    pub days: HashMap<(String, String), String>,
    /// What could not be read, for the page: results may be missing or older than they should be.
    pub note: Option<String>,
    /// Executions that are finished: tests without a result in them wait no longer
    pub done: std::collections::BTreeSet<String>,
    /// When each execution was created
    pub created: BTreeMap<String, String>,
}

/// "The results of P-20 and P-21 could not be read…", for a page that shows results.
pub fn unread_note(keys: &[String]) -> Option<String> {
    let list = match keys {
        [] => return None,
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    };
    Some(format!(
        "The results of {list} could not be read from Xray, so they are missing here."
    ))
}

/// The test showed a failure. A blocked or aborted run shows nothing: it is no failure, and it has
/// not passed either.
pub fn failed(status: &str) -> bool {
    run_kind(status) == "fail"
}

pub fn passed(status: &str) -> bool {
    run_kind(status) == "pass"
}

impl RecentRuns {
    /// The newest open execution in which this test still has to be run.
    pub fn waiting_in(&self, test: &str) -> Option<&str> {
        let open = self.runs.iter().filter(|(e, _)| !self.done.contains(e));
        let mut has = open.filter(|(_, l)| {
            let mine = l.iter().find(|r| r.test == test);
            mine.is_some_and(|r| !is_result(&r.status))
        });
        has.next().map(|(e, _)| e.as_str())
    }

    /// Latest result per test: the one of the last day it was run, where that is known, else of
    /// the newest execution.
    pub fn last(&self) -> BTreeMap<String, LastRun> {
        let day = |exec: &str, test: &str| self.days.get(&(exec.to_string(), test.to_string()));
        let mut out: BTreeMap<String, LastRun> = BTreeMap::new();
        for (exec, runs) in &self.runs {
            for r in runs.iter().filter(|r| is_result(&r.status)) {
                let after = |l: &LastRun| {
                    let (new, old) = (day(exec, &r.test), day(&l.execution, &r.test));
                    new.zip(old).is_some_and(|(new, old)| new > old)
                };
                if out.get(&r.test).is_none_or(after) {
                    let l = LastRun {
                        status: r.status.clone(),
                        execution: exec.clone(),
                        day: day(exec, &r.test).cloned().unwrap_or_default(),
                    };
                    out.insert(r.test.clone(), l);
                }
            }
        }
        out
    }

    /// Every test of these executions and of `planned` (the tests of a test plan) once: with its
    /// last result, else as it waits in its newest execution, else in none ("").
    pub fn tests(&self, planned: &[String]) -> BTreeMap<String, LastRun> {
        let mut out = self.last();
        for (exec, runs) in &self.runs {
            for r in runs.iter().filter(|r| !is_result(&r.status)) {
                out.entry(r.test.clone()).or_insert_with(|| LastRun {
                    status: r.status.clone(),
                    execution: exec.clone(),
                    ..Default::default()
                });
            }
        }
        for t in planned {
            out.entry(t.clone()).or_insert_with(|| LastRun {
                status: "TODO".into(),
                ..Default::default()
            });
        }
        out
    }

    /// The executions in which a test has another result than in another one.
    fn disagree(&self) -> BTreeSet<&str> {
        let mut of: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
        for (exec, runs) in &self.runs {
            for r in runs.iter().filter(|r| is_result(&r.status)) {
                of.entry(&r.test).or_default().push((exec, &r.status));
            }
        }
        let differ = of.into_values().filter(|l| l.iter().any(|x| x.1 != l[0].1));
        differ.flatten().map(|x| x.0).collect()
    }
}

/// How many of these tests passed, failed and so on, as [`crate::lead::run_counts`] counts runs.
pub fn count_tests(tests: &BTreeMap<String, LastRun>) -> Value {
    let run = |(t, l): (&String, &LastRun)| TestRun {
        test: t.clone(),
        status: l.status.clone(),
    };
    crate::lead::run_counts(&tests.iter().map(run).collect::<Vec<_>>())
}

/// Build the regression set. `in_release`: keys of the stories in the release; `reqs`: all
/// requirements of the project (any status); `stale`: tests flagged as needing an update;
/// `last`: each test's latest result (a test that failed last time must run).
pub fn regression_set(
    scope: &Scope,
    in_release: &BTreeSet<String>,
    reqs: &[Issue],
    tests: &[Issue],
    ncrs: &[Issue],
    stale: &BTreeSet<String>,
    last: &BTreeMap<String, LastRun>,
) -> Value {
    let (version, what) = scope.words();
    let cov = coverage_map(reqs, tests);
    let release: Vec<&Issue> = reqs
        .iter()
        .filter(|r| in_release.contains(&r.key))
        .collect();
    let comps: BTreeSet<&str> = release
        .iter()
        .flat_map(|r| r.components.iter().map(String::as_str))
        .collect();
    // NCR weight per component (open ones count double)
    let mut ncr_weight: BTreeMap<&str, u32> = BTreeMap::new();
    for n in ncrs {
        for c in &n.components {
            *ncr_weight.entry(c.as_str()).or_default() +=
                severity_weight(&n.severity) * if n.done { 1 } else { 2 };
        }
    }

    let mut picks: BTreeMap<String, Pick> = BTreeMap::new();
    let mut add = |test: &str, tier: u8, score: u32, reason: String, story: Option<&str>| {
        let p = picks.entry(test.to_string()).or_insert(Pick {
            tier,
            score: 0,
            reasons: vec![],
            stories: BTreeSet::new(),
        });
        p.tier = p.tier.min(tier);
        p.score = p.score.max(score);
        if !p.reasons.contains(&reason) {
            p.reasons.push(reason);
        }
        if let Some(s) = story {
            p.stories.insert(s.to_string());
        }
    };

    // 1. tests of the stories in the release
    for r in &release {
        for t in cov.get(&r.key).into_iter().flatten() {
            add(
                &t.key,
                0,
                100 + priority_weight(&r.priority) * 10,
                format!("Tests {} (in {version})", r.key),
                Some(&r.key),
            );
        }
    }
    // 2./3. tests of other stories in the same components
    for r in reqs.iter().filter(|r| !in_release.contains(&r.key)) {
        let shared: Vec<&str> = r
            .components
            .iter()
            .map(String::as_str)
            .filter(|c| comps.contains(c))
            .collect();
        if shared.is_empty() {
            continue;
        }
        let ncr = shared
            .iter()
            .map(|c| ncr_weight.get(c).copied().unwrap_or(0))
            .max()
            .unwrap_or(0);
        let prio = priority_weight(&r.priority);
        let score = prio * 5 + ncr.min(40);
        let tier = if prio >= 3 || ncr >= 4 { 1 } else { 2 };
        let mut why = format!("Same component ({}) as the {what}", shared.join(", "));
        if ncr > 0 {
            why.push_str(", which has non-conformance reports");
        }
        if prio >= 3 {
            why.push_str(&format!("; {} is {} priority", r.key, r.priority));
        }
        for t in cov.get(&r.key).into_iter().flatten() {
            add(&t.key, tier, score, why.clone(), Some(&r.key));
        }
    }
    // tests written for an NCR in the release's components
    for t in tests {
        for l in &t.links {
            if let Some(n) = ncrs.iter().find(|n| n.key == l.key) {
                if n.components.iter().any(|c| comps.contains(c.as_str())) {
                    add(
                        &t.key,
                        1,
                        30 + severity_weight(&n.severity) * 5,
                        format!("Regression test for {} ({})", n.key, n.summary),
                        None,
                    );
                }
            }
        }
    }

    // tests that failed in their last run must run again, whatever they cover
    for t in tests {
        if let Some(l) = last.get(&t.key).filter(|l| !passed(&l.status)) {
            let how = match l.status.as_str() {
                s if failed(s) => "Failed",
                "BLOCKED" => "Blocked",
                _ => "Not passed",
            };
            let why = match l.execution.as_str() {
                "" => format!("{how} in its last run"),
                e => format!("{how} in its last run ({e})"),
            };
            add(&t.key, 0, 150, why, None);
        }
    }

    let summary = |k: &str| {
        tests
            .iter()
            .find(|t| t.key == k)
            .map(|t| t.summary.clone())
            .unwrap_or_default()
    };
    let mut rows: Vec<(u8, u32, Value)> = picks
        .into_iter()
        .map(|(k, p)| {
            let tier = ["must", "should", "could"][p.tier as usize];
            let row = json!({
                "key": k, "summary": summary(&k),
                "tier": tier,
                "reasons": p.reasons, "stories": p.stories,
                "needs_update": stale.contains(&k),
                "last_run": last.get(&k).map(|l| json!({"status": l.status, "result": run_kind(&l.status), "execution": l.execution})),
            });
            (p.tier, p.score, row)
        })
        .collect();
    rows.sort_by_key(|(tier, score, row)| {
        (
            *tier,
            std::cmp::Reverse(*score),
            row["key"].as_str().unwrap_or_default().to_string(),
        )
    });
    let rows: Vec<Value> = rows.into_iter().map(|(_, _, r)| r).collect();
    let keys = |tiers: &[&str]| -> Vec<String> {
        rows.iter()
            .filter(|r| tiers.iter().any(|t| r["tier"] == *t))
            .filter_map(|r| r["key"].as_str().map(String::from))
            .collect()
    };
    let jql = |k: Vec<String>| {
        if k.is_empty() {
            String::new()
        } else {
            format!("key in ({})", k.join(", "))
        }
    };
    let untested: Vec<Value> = release
        .iter()
        .filter(|r| cov.get(&r.key).is_none_or(Vec::is_empty))
        .map(|r| json!({"key": r.key, "summary": r.summary, "type": r.issue_type, "priority": r.priority}))
        .collect();
    json!({
        "version": version,
        "sprint": matches!(scope, Scope::Sprint(..)),
        "stories": release.iter().map(|r| json!({"key": r.key, "summary": r.summary, "status": r.status, "fix_versions": r.fix_versions})).collect::<Vec<_>>(),
        "components": comps,
        "counts": {
            "must": keys(&["must"]).len(), "should": keys(&["should"]).len(), "could": keys(&["could"]).len(),
        },
        "jql_must": jql(keys(&["must"])),
        "jql_must_should": jql(keys(&["must", "should"])),
        "jql_all": jql(keys(&["must", "should", "could"])),
        "untested_stories": untested,
        "failed_last_time": rows.iter().filter(|r| r["last_run"]["status"].as_str().is_some_and(|s| !passed(s))).count(),
        "runs_read": !last.is_empty(),
        "tests": rows,
    })
}

/// The regression set as CSV (Excel opens it).
pub fn to_csv(set: &Value) -> String {
    // Excel would run a text that starts like a formula
    let q = |s: &str| {
        let safe = if s.starts_with(['=', '+', '-', '@', '\t']) {
            "'"
        } else {
            ""
        };
        format!("\"{safe}{}\"", s.replace('"', "\"\""))
    };
    let mut out = vec!["Tier,Test,Summary,Stories,Why,Needs update,Last run".to_string()];
    for r in set["tests"].as_array().into_iter().flatten() {
        let list = |k: &str| {
            r[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; ")
        };
        out.push(
            [
                q(r["tier"].as_str().unwrap_or_default()),
                q(r["key"].as_str().unwrap_or_default()),
                q(r["summary"].as_str().unwrap_or_default()),
                q(&list("stories")),
                q(&list("reasons")),
                q(if r["needs_update"] == true { "yes" } else { "" }),
                q(&match (
                    r["last_run"]["status"].as_str(),
                    r["last_run"]["execution"].as_str(),
                ) {
                    (Some(s), None | Some("")) => s.to_string(),
                    (Some(s), Some(e)) => format!("{s} ({e})"),
                    _ => String::new(),
                }),
            ]
            .join(","),
        );
    }
    out.join("\r\n") + "\r\n"
}

/// What is chosen for a new test execution beside its tests.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct ExecChoices {
    /// The test plan it goes into ("": none)
    pub plan: String,
    pub assignee: Option<crate::models::JiraUser>,
    /// When it is due (YYYY-MM-DD, "": not said). Kept in the app, like every date set here.
    pub due: String,
}

/// What the tests are chosen for.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// A release, by its name
    Release(String),
    /// A sprint, by its number and name
    Sprint(u64, String),
}

impl Scope {
    /// Its name, and the word for it.
    fn words(&self) -> (&str, &'static str) {
        match self {
            Scope::Release(name) => (name, "release"),
            Scope::Sprint(_, name) => (name, "sprint"),
        }
    }
}

impl Analyzer {
    /// The regression set for a release or sprint of `project`.
    pub async fn regression_for(&self, project: &str, scope: &Scope) -> Result<Value> {
        let types = crate::types::jql_list(&self.requirement_types_for(project).await);
        let in_scope = async {
            match scope {
                Scope::Release(version) => {
                    let v = version.replace('"', "\\\"");
                    let q =
                        format!("project = \"{project}\" AND fixVersion = \"{v}\" ORDER BY key");
                    self.jira.search(&q, 2000).await
                }
                Scope::Sprint(id, _) => self.sprint_issues(*id).await,
            }
        };
        // every status: closed stories are what regression testing protects
        let q_reqs = format!("project = \"{project}\" AND issuetype in ({types}) ORDER BY key");
        let q_tests = format!(
            "project = \"{project}\" AND issuetype = \"{}\" ORDER BY key",
            self.s.test_issue_type
        );
        let (in_release, reqs, mut tests, ncrs) = tokio::try_join!(
            in_scope,
            self.jira.search(&q_reqs, 5000),
            self.jira.search(&q_tests, 5000),
            self.fetch_ncrs(project),
        )?;
        // test plans, executions and sets in the release are not work to cover
        let (plans, execs) = self.plan_types_for(project).await;
        let (set_type, _) = self.test_set_type_for(project).await;
        let not_work: BTreeSet<String> = plans
            .into_iter()
            .chain(execs)
            .chain(set_type)
            .chain([self.s.test_issue_type.clone()])
            .collect();
        let in_release: Vec<_> = in_release
            .into_iter()
            .filter(|r| !not_work.contains(&r.issue_type))
            .collect();
        let mut reqs = reqs;
        // stories of other types in the release (e.g. tasks) still count
        for r in &in_release {
            if !reqs.iter().any(|x| x.key == r.key) {
                reqs.push(r.clone());
            }
        }
        self.add_linked_tests(&reqs, &mut tests).await;
        let in_release: BTreeSet<String> = in_release.into_iter().map(|r| r.key).collect();
        let stale: BTreeSet<String> = self
            .store
            .latest_report(project)?
            .and_then(|r| r["stale_tests"].as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|s| s["test"].as_str().map(String::from))
            .collect();
        let wanted: BTreeSet<String> = coverage_map(&reqs, &tests)
            .into_iter()
            .filter(|(story, _)| in_release.contains(story))
            .flat_map(|(_, t)| t.into_iter().map(|t| t.key))
            .collect();
        let wanted: Vec<String> = wanted.into_iter().collect();
        let (last, note) = self.last_results(project, &wanted).await;
        let mut set = regression_set(scope, &in_release, &reqs, &tests, &ncrs, &stale, &last);
        set["results_note"] = json!(note);
        // untested stories that already have test drafts waiting (to review or approved)
        let drafts = self.store.list_drafts(project, None)?;
        for u in set["untested_stories"].as_array_mut().into_iter().flatten() {
            let key = u["key"].as_str().unwrap_or("").to_string();
            u["drafts"] = json!(drafts
                .iter()
                .filter(|d| d.covers == key && matches!(d.status.as_str(), "draft" | "approved"))
                .count());
        }
        Ok(set)
    }

    /// The runs of the project's recent test executions (the last 120 days, at most 15, newest
    /// first), leaving out `skip`. Empty when the test tool gives no run results.
    pub async fn recent_execution_runs(&self, project: &str, skip: &str) -> RecentRuns {
        let (_, execs) = self.plan_types_for(project).await;
        if execs.is_empty() {
            return RecentRuns::default();
        }
        let q = format!(
            "project = \"{project}\" AND issuetype in ({}) AND updated >= -120d ORDER BY updated DESC",
            crate::types::jql_list(&execs)
        );
        let list = match self.jira.search(&q, 16).await {
            Ok(mut l) => {
                l.retain(|e| e.key != skip);
                // the newest one first: an old one that was edited last is still old
                l.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.key.cmp(&a.key)));
                l.truncate(15);
                l
            }
            Err(e) => {
                tracing::warn!("reading test executions of {project} failed: {e:#}");
                return RecentRuns {
                    note: Some(
                        "The project's test executions could not be read from Jira, so test results are missing here."
                            .into(),
                    ),
                    ..Default::default()
                };
            }
        };
        let runs =
            futures::future::join_all(list.iter().map(|e| self.jira.execution_runs(&e.key))).await;
        let (mut out, mut unread) = (vec![], vec![]);
        for (e, r) in list.iter().zip(runs) {
            match r {
                Ok(Some(r)) => out.push((e.key.clone(), r)),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("run results of {} not read: {err:#}", e.key);
                    unread.push(e.key.clone());
                }
            }
        }
        let recent = RecentRuns {
            runs: out,
            note: unread_note(&unread),
            done: list
                .iter()
                .filter(|e| e.done)
                .map(|e| e.key.clone())
                .collect(),
            created: list
                .iter()
                .map(|e| (e.key.clone(), e.created.clone()))
                .collect(),
            ..Default::default()
        };
        self.with_days(recent).await
    }

    /// Read the days of the runs where a test has several results: the day of each says which
    /// one is the last.
    pub async fn with_days(&self, mut recent: RecentRuns) -> RecentRuns {
        let asked: Vec<String> = recent.disagree().into_iter().map(String::from).collect();
        let days = futures::future::join_all(asked.iter().map(|e| self.jira.run_dates(e))).await;
        for (exec, days) in asked.into_iter().zip(days) {
            match days {
                Ok(l) => recent.days.extend(
                    l.into_iter()
                        .flatten()
                        .map(|(test, day)| ((exec.clone(), test), day)),
                ),
                Err(e) => tracing::warn!("run dates of {exec} not read: {e:#}"),
            }
        }
        recent
    }

    /// Create a test execution for `version` with `tests` in Jira.
    pub async fn create_execution(
        &self,
        project: &str,
        version: &str,
        summary: &str,
        tests: &[String],
        more: &ExecChoices,
    ) -> Result<Value> {
        let description = format!(
            "Regression tests for {version} ({} tests), chosen by Jira Test Assistant: tests of the stories in the release, \
             tests of related stories in the same components, regression tests for NCRs and tests that failed last time.",
            tests.len()
        );
        self.create_execution_in(
            project,
            &[version.to_string()],
            summary,
            &description,
            tests,
            more,
        )
        .await
    }

    /// Add tests to an open test execution.
    pub async fn add_to_execution(&self, exec: &str, tests: &[String]) -> Result<Value> {
        if self.s.dry_run {
            tracing::info!("[dry-run] would add {} tests to {exec}", tests.len());
            return Ok(json!({"dry_run": true, "tests": tests.len(), "key": exec}));
        }
        let link = &self.s.test_link_type;
        self.jira.add_tests_to_execution(exec, tests, link).await?;
        Ok(json!({"key": exec, "tests": tests.len(), "added": true}))
    }

    /// The project's open test plans, the newest first.
    pub async fn open_plans(&self, project: &str) -> Result<Vec<Value>> {
        let (plans, _) = self.plan_types_for(project).await;
        if plans.is_empty() {
            return Ok(vec![]);
        }
        let jql = format!(
            "project = \"{project}\" AND issuetype in ({}) AND statusCategory != Done ORDER BY created DESC, key DESC",
            crate::types::jql_list(&plans)
        );
        let found = self.jira.search(&jql, 200).await?;
        Ok(found
            .iter()
            .filter(|i| !i.done)
            .map(|i| json!({"key": i.key, "summary": i.summary, "fix_versions": i.release_versions()}))
            .collect())
    }

    /// Put a new execution into a test plan, and those of its tests that the plan lacks.
    async fn put_in_plan(&self, execution: &str, plan: &str, tests: &[String]) -> Result<usize> {
        self.jira.add_to_plan(execution, plan).await?;
        let Some(there) = self.jira.plan_tests(plan).await? else {
            return Ok(0);
        };
        let new: Vec<String> = tests
            .iter()
            .filter(|t| !there.contains(t))
            .cloned()
            .collect();
        if !new.is_empty() {
            self.jira.add_tests_to_plan(plan, &new).await?;
        }
        Ok(new.len())
    }

    /// Create a test execution in the fix `versions` (may be none) with `tests` in Jira, and put
    /// it into the test plan `plan` ("": into none).
    pub async fn create_execution_in(
        &self,
        project: &str,
        versions: &[String],
        summary: &str,
        description: &str,
        tests: &[String],
        more: &ExecChoices,
    ) -> Result<Value> {
        let (_, execs) = self.plan_types_for(project).await;
        let Some(ty) = execs.first().cloned() else {
            anyhow::bail!("this project has no test execution issue type; set it in Settings → Tests and executions");
        };
        if self.s.dry_run {
            tracing::info!(
                "[dry-run] would create a {ty} \"{summary}\" with {} tests",
                tests.len()
            );
            return Ok(json!({"dry_run": true, "tests": tests.len()}));
        }
        let what = format!("{project} {summary} {versions:?} {tests:?}");
        self.store.not_just_made(&what)?;
        let new = NewIssue {
            project: project.into(),
            issue_type: ty.clone(),
            summary: summary.into(),
            description: description.into(),
            labels: self.s.test_labels.clone(),
            fix_versions: versions.to_vec(),
            assignee: more.assignee.clone(),
            ..Default::default()
        };
        let made = self.jira.create(&new).await?;
        let key = made.key.clone();
        self.store.just_made(&what, &key);
        if !more.due.is_empty() {
            crate::lead::keep_date(&self.store, &key, &more.due)?;
        }
        let mut assign_error = Value::Null;
        if let Some(u) = more.assignee.as_ref().filter(|_| !made.assigned) {
            if let Err(e) = self.jira.assign(&key, &u.id, &u.name).await {
                tracing::warn!("{key}: assigning to {} failed: {e:#}", u.name);
                assign_error = json!(crate::trouble::text(&e));
            }
        }
        let plan = more.plan.as_str();
        let how = match self
            .jira
            .add_tests_to_execution(&key, tests, &self.s.test_link_type)
            .await
        {
            Ok(h) => h,
            Err(e) => {
                return Ok(
                    json!({"key": key, "issue_type": ty, "error": format!("{e:#}"), "tests": 0}),
                );
            }
        };
        let (mut planned, mut plan_error) = (Value::Null, Value::Null);
        if !plan.is_empty() {
            match self.put_in_plan(&key, plan, tests).await {
                Ok(added) => planned = json!({"key": plan, "tests_added": added}),
                Err(e) => {
                    tracing::warn!("{key}: not put into test plan {plan}: {e:#}");
                    plan_error = json!(crate::trouble::text(&e));
                }
            }
        }
        Ok(json!({
            "key": key, "issue_type": ty, "how": how, "tests": tests.len(),
            "plan": planned, "plan_error": plan_error, "assign_error": assign_error,
            "fix_version": (!made.lacks("fixVersions") && !versions.is_empty()).then(|| versions.join(", ")),
        }))
    }
}
