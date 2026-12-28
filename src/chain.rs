//! The whole chain of one story: the story, its tests with their last result, the NCRs and bugs
//! found on the way, and the release it belongs to. Read from Jira when it is asked for; no AI.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::dates::Day;
use crate::models::{Issue, Version};
use crate::release::LastRun;
use crate::repository::obsolete;

/// Issues of one search.
const CHUNK: usize = 100;

/// Whether an issue type is a test, and whether it is an NCR or bug.
type Kinds<'a> = (&'a dyn Fn(&str) -> bool, &'a dyn Fn(&str) -> bool);

/// The issues linked with `i` whose type fits, once each.
fn linked(i: &Issue, fits: impl Fn(&str) -> bool) -> BTreeSet<String> {
    let fit = i.links.iter().filter(|l| fits(&l.issue_type));
    fit.map(|l| l.key.clone()).collect()
}

/// The chain from what was read. `issues`: the tests, NCRs and bugs by key; `is_test`, `is_problem`
/// tell the types; `unlinked`: tests look like they cover the story, but none is linked.
fn chain_of(
    story: &Issue,
    issues: &BTreeMap<String, Issue>,
    last: &BTreeMap<String, LastRun>,
    versions: &[Version],
    unlinked: bool,
    today: Day,
    kinds: Kinds,
) -> Value {
    let (is_test, is_problem) = kinds;
    let title = |k: &str| issues.get(k).map(|i| i.summary.as_str()).unwrap_or("");
    let keys = linked(story, is_test);
    let (mut pass, mut fail) = (0, 0);
    let tests: Vec<Value> = keys
        .iter()
        .map(|k| {
            let run = last.get(k);
            let result = run.map_or("", |r| crate::run_status::kind(&r.status));
            pass += (result == "pass") as usize;
            fail += (result == "fail") as usize;
            json!({"key": k, "summary": title(k), "result": result,
                "status": run.map(|r| &r.status), "execution": run.map(|r| &r.execution), "day": run.map(|r| &r.day)})
        })
        .collect();
    // a problem belongs to the story, or to one of its tests
    let mut found: BTreeMap<String, Option<&str>> = BTreeMap::new();
    for t in keys.iter().filter_map(|k| issues.get(k)) {
        for p in linked(t, is_problem) {
            found.entry(p).or_insert(Some(&t.key));
        }
    }
    for p in linked(story, is_problem) {
        found.insert(p, None);
    }
    found.remove(&story.key);
    let mut problems: Vec<(bool, Value)> = found
        .iter()
        .map(|(k, by)| {
            let i = issues.get(k);
            let done = i.is_some_and(|i| i.done);
            let of = |f: fn(&Issue) -> &String| i.map(f);
            (done, json!({"key": k, "summary": title(k), "type": of(|i| &i.issue_type), "status": of(|i| &i.status),
                "severity": of(|i| &i.severity), "done": done, "by": by}))
        })
        .collect();
    problems.sort_by_key(|(done, _)| *done);
    let open = problems.iter().filter(|(done, _)| !done).count();
    let releases: Vec<Value> = story
        .fix_versions
        .iter()
        .map(|name| {
            let v = versions.iter().find(|v| &v.name == name);
            let date = v.map(|v| v.release_date.as_str()).unwrap_or("");
            json!({"name": name, "date": date, "released": v.is_some_and(|v| v.released),
                "days_left": crate::lead::days_until(date, today)})
        })
        .collect();
    json!({
        "key": story.key, "summary": story.summary, "status": story.status, "done": story.done,
        "state": crate::sprints::test_state(tests.len(), unlinked, pass, fail),
        "tests": tests, "problems": problems.into_iter().map(|(_, p)| p).collect::<Vec<_>>(),
        "open_problems": open, "releases": releases,
    })
}

impl Analyzer {
    /// Read these issues, where they were not read before.
    pub(crate) async fn read_keys(
        &self,
        keys: BTreeSet<String>,
        into: &mut BTreeMap<String, Issue>,
    ) {
        let keys: Vec<String> = keys.into_iter().filter(|k| !into.contains_key(k)).collect();
        for part in keys.chunks(CHUNK) {
            let q = format!("key in ({})", part.join(", "));
            match self.jira.search(&q, part.len()).await {
                Ok(l) => into.extend(l.into_iter().map(|i| (i.key.clone(), i))),
                Err(e) => tracing::warn!("linked issues not read: {e:#}"),
            }
        }
    }

    /// The chain of one story of a project.
    pub async fn chain(&self, project: &str, story: &str, today: Day) -> Result<Value> {
        let found = self.jira.search(&format!("key = {story}"), 1).await?;
        let story = found.into_iter().find(|i| i.key == story);
        let story = story.ok_or_else(|| anyhow!("The story was not found in Jira."))?;
        let test_type = self.s.test_issue_type.to_lowercase();
        let (ncr_types, _) = self.ncr_types_for(project).await;
        let is_test = |t: &str| t.to_lowercase() == test_type;
        let is_problem = |t: &str| {
            crate::bugs::is_bug_name(t) || ncr_types.iter().any(|n| n.eq_ignore_ascii_case(t))
        };
        let tests = linked(&story, is_test);
        let wanted: Vec<String> = tests.iter().cloned().collect();
        let issues = async {
            let mut issues = BTreeMap::new();
            let mut first = tests.clone();
            first.extend(linked(&story, is_problem));
            self.read_keys(first, &mut issues).await;
            let of_tests = tests.iter().filter_map(|k| issues.get(k));
            let more: BTreeSet<String> = of_tests.flat_map(|t| linked(t, is_problem)).collect();
            self.read_keys(more, &mut issues).await;
            issues
        };
        let results = async {
            match wanted.is_empty() {
                true => Default::default(),
                false => self.last_results(project, &wanted).await,
            }
        };
        let versions = self.jira.versions(project);
        let mut story = story.clone();
        let (issues, (last, note), versions) = tokio::join!(issues, results, versions);
        // a test that is no longer used does not test the story
        let old = |k: &str| issues.get(k).is_some_and(|t| obsolete(&t.labels));
        story
            .links
            .retain(|l| !(is_test(&l.issue_type) && old(&l.key)));
        let report = self.store.latest_report(project)?;
        let rows = report.as_ref().and_then(|r| r["requirements"].as_array());
        let row = rows.and_then(|l| l.iter().find(|r| r["key"] == story.key.as_str()));
        let unlinked = row.is_some_and(|r| r["category"] == "unlinked");
        let mut out = chain_of(
            &story,
            &issues,
            &last,
            &versions.unwrap_or_default(),
            unlinked,
            today,
            (&is_test, &is_problem),
        );
        out["note"] = json!(note);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Link;

    fn issue(key: &str, ty: &str, links: &[(&str, &str)]) -> Issue {
        let link = |(key, ty): &(&str, &str)| Link {
            link_type: "Relates".into(),
            direction: "outward".into(),
            key: key.to_string(),
            issue_type: ty.to_string(),
        };
        Issue {
            key: key.into(),
            issue_type: ty.into(),
            summary: format!("Title of {key}"),
            links: links.iter().map(link).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn from_the_story_to_the_release() {
        let mut story = issue(
            "A-1",
            "Story",
            &[("A-2", "Test"), ("A-3", "Test"), ("A-9", "NCR")],
        );
        story.fix_versions = vec!["2.4".into(), "unknown".into()];
        let mut closed = issue("A-9", "NCR", &[]);
        closed.done = true;
        let all = [
            issue("A-2", "Test", &[("A-1", "Story"), ("A-8", "Bug")]),
            issue("A-3", "Test", &[("A-9", "NCR")]),
            issue("A-8", "Bug", &[]),
            closed,
        ];
        let issues = all.into_iter().map(|i| (i.key.clone(), i)).collect();
        let run = LastRun {
            status: "FAIL".into(),
            execution: "A-20".into(),
            day: "2026-05-01".into(),
        };
        let last = BTreeMap::from([("A-2".to_string(), run)]);
        let version = Version {
            name: "2.4".into(),
            release_date: "2026-05-10".into(),
            ..Default::default()
        };
        let today = crate::dates::day("2026-05-07").unwrap();
        let (is_test, is_problem) = (|t: &str| t == "Test", |t: &str| t == "NCR" || t == "Bug");
        let kinds: Kinds = (&is_test, &is_problem);
        let c = chain_of(&story, &issues, &last, &[version], false, today, kinds);
        assert_eq!(c["state"], "failing");
        assert_eq!(c["tests"][0]["execution"], "A-20");
        assert_eq!(c["tests"][1]["result"], "", "not run yet");
        // open ones first; the bug was found by a test, the NCR is linked with the story itself
        assert_eq!(c["problems"][0]["key"], "A-8");
        assert_eq!(c["problems"][0]["by"], "A-2");
        assert_eq!(c["problems"][1]["by"], Value::Null);
        assert_eq!(c["open_problems"], 1);
        assert_eq!(c["releases"][0]["days_left"], 3);
        assert_eq!(c["releases"][1]["days_left"], Value::Null);

        let bare = issue("A-5", "Story", &[]);
        let c = chain_of(&bare, &issues, &last, &[], true, today, kinds);
        assert_eq!(c["state"], "unlinked");
        assert!(c["releases"].as_array().unwrap().is_empty());
    }
}
