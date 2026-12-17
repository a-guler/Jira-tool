//! Regression set for a release: which existing tests to run for a fix version, and why.
//!
//! No AI: tests of the stories in the release must run; tests of other stories in the same
//! components follow, ordered by risk (story priority, NCRs in the component, earlier problems).
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::{json, Value};

use crate::analyzer::{coverage_map, Analyzer};
use crate::models::Issue;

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

/// Build the regression set. `in_release`: keys of the stories in the release; `reqs`: all
/// requirements of the project (any status); `stale`: tests flagged as needing an update.
pub fn regression_set(
    version: &str,
    in_release: &BTreeSet<String>,
    reqs: &[Issue],
    tests: &[Issue],
    ncrs: &[Issue],
    stale: &BTreeSet<String>,
) -> Value {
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
        let mut why = format!("Same component ({}) as the release", shared.join(", "));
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
        "stories": release.iter().map(|r| json!({"key": r.key, "summary": r.summary, "status": r.status})).collect::<Vec<_>>(),
        "components": comps,
        "counts": {
            "must": keys(&["must"]).len(), "should": keys(&["should"]).len(), "could": keys(&["could"]).len(),
        },
        "jql_must": jql(keys(&["must"])),
        "jql_must_should": jql(keys(&["must", "should"])),
        "jql_all": jql(keys(&["must", "should", "could"])),
        "untested_stories": untested,
        "tests": rows,
    })
}

/// The regression set as CSV (Excel opens it).
pub fn to_csv(set: &Value) -> String {
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut out = vec!["Tier,Test,Summary,Stories,Why,Needs update".to_string()];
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
            ]
            .join(","),
        );
    }
    out.join("\r\n") + "\r\n"
}

impl Analyzer {
    /// The regression set for `version` of `project`.
    pub async fn regression_for(&self, project: &str, version: &str) -> Result<Value> {
        let types = crate::types::jql_list(&self.requirement_types_for(project).await);
        let v = version.replace('"', "\\\"");
        let q_release = format!("project = \"{project}\" AND fixVersion = \"{v}\" ORDER BY key");
        // every status: closed stories are what regression testing protects
        let q_reqs = format!("project = \"{project}\" AND issuetype in ({types}) ORDER BY key");
        let q_tests = format!(
            "project = \"{project}\" AND issuetype = \"{}\" ORDER BY key",
            self.s.test_issue_type
        );
        let (in_release, reqs, tests, ncrs) = tokio::try_join!(
            self.jira.search(&q_release, 2000),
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
        let in_release: BTreeSet<String> = in_release.into_iter().map(|r| r.key).collect();
        let stale: BTreeSet<String> = self
            .store
            .latest_report(project)?
            .and_then(|r| r["stale_tests"].as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|s| s["test"].as_str().map(String::from))
            .collect();
        Ok(regression_set(
            version,
            &in_release,
            &reqs,
            &tests,
            &ncrs,
            &stale,
        ))
    }
}
