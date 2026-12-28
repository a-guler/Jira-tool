//! What a test execution is for: a sprint or a release. The app is told when it plans one; else
//! the execution's own sprint or version says it, else the stories of its tests, where they all
//! agree. When that is not clear nothing is guessed.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::dates::Day;
use crate::models::{Issue, Sprint, Version};
use crate::store::Store;

/// Where the app keeps what its executions were planned for.
const KEPT: &str = "run_for";
const MOST_KEPT: usize = 5000;
/// Executions, and tests of them, that are looked at for their stories.
const MOST_UNCLEAR: usize = 40;
const MOST_TESTS: usize = 600;

/// The sprint an issue is in: the active one, else the next, else the last it was in.
pub fn sprint_of(i: &Issue) -> Option<&Sprint> {
    let of = |state: &'static str| i.sprints.iter().filter(move |s| s.state == state);
    let next = || of("future").min_by_key(|s| (s.start.clone(), s.id));
    let last = || i.sprints.iter().max_by_key(|s| (s.end.clone(), s.id));
    of("active").next_back().or_else(next).or_else(last)
}

fn over(s: &Sprint) -> bool {
    s.state == "closed"
}

fn of_sprint(s: &Sprint, today: Day) -> Value {
    json!({
        "kind": "sprint", "id": s.id, "name": s.name, "state": s.state, "end": s.end,
        "days_left": crate::lead::days_until(&s.end, today),
    })
}

fn of_release(name: &str, versions: &[Version], today: Day) -> Value {
    let v = versions.iter().find(|v| v.name == name);
    let date = v.map(|v| v.release_date.as_str()).unwrap_or("");
    let released = v.is_some_and(|v| v.released);
    json!({
        "kind": "release", "id": name, "name": name, "end": date,
        "state": if released { "closed" } else { "active" },
        "days_left": crate::lead::days_until(date, today),
    })
}

/// Of several versions the one that is worked on: the first that is not released, else the last.
fn version_of<'a>(names: &'a [String], versions: &[Version]) -> Option<&'a String> {
    let open = |n: &&String| versions.iter().any(|v| &v.name == *n && !v.released);
    names.iter().find(open).or(names.last())
}

/// What the execution itself says, or what it was planned for in the app (`planned`).
pub fn said(i: &Issue, planned: Option<&Value>, versions: &[Version], today: Day) -> Option<Value> {
    let sprint = sprint_of(i);
    if let Some(s) = sprint.filter(|s| !over(s)) {
        return Some(of_sprint(s, today));
    }
    if let Some(p) = planned {
        let s = serde_json::from_value::<Sprint>(p.clone()).unwrap_or_default();
        // the end of the sprint can have moved: what Jira says now is newer
        let now = i.sprints.iter().find(|x| x.id == s.id);
        return Some(of_sprint(now.unwrap_or(&s), today));
    }
    let names = i.release_versions();
    let release = version_of(&names, versions).map(|v| of_release(v, versions, today));
    release.or_else(|| sprint.map(|s| of_sprint(s, today)))
}

/// What the stories of its tests say: the sprint all of them are in, else the release all of them
/// are for.
pub fn of_stories(stories: &[&Issue], versions: &[Version], today: Day) -> Option<Value> {
    let first = stories.first()?;
    let open = |i: &Issue| sprint_of(i).filter(|s| !over(s)).map(|s| s.id);
    if let Some(s) = sprint_of(first).filter(|s| !over(s)) {
        if stories.iter().all(|i| open(i) == Some(s.id)) {
            return Some(of_sprint(s, today));
        }
    }
    let version = |i: &Issue| version_of(&i.fix_versions, versions).cloned();
    let v = version(first)?;
    let agree = stories.iter().all(|i| version(i).as_ref() == Some(&v));
    agree.then(|| of_release(&v, versions, today))
}

/// The sprints that executions were planned for in the app, by execution.
pub fn planned(store: &Store) -> BTreeMap<String, Value> {
    let kept = store.get_setting(KEPT).ok().flatten();
    kept.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Remember the sprint an execution was planned for. Jira is not changed.
pub fn plan_for(store: &Store, execution: &str, sprint: &Sprint) -> Result<()> {
    store.change_setting(KEPT, |old| {
        let mut all = match old {
            Some(Value::Object(m)) => m,
            _ => Default::default(),
        };
        while all.len() >= MOST_KEPT {
            // the oldest key is as good as any: only open executions are looked at
            let Some(k) = all.keys().next().cloned() else {
                break;
            };
            all.remove(&k);
        }
        all.insert(execution.to_string(), json!(sprint));
        Ok(Value::Object(all))
    })?;
    Ok(())
}

impl Analyzer {
    /// The stories each of these tests is linked with: from the last analysis, and for tests it
    /// does not know from Jira.
    pub async fn stories_of(
        &self,
        project: &str,
        tests: &[String],
    ) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let wanted: BTreeSet<&str> = tests.iter().map(String::as_str).collect();
        let report = self.store.latest_report(project).ok().flatten();
        let rows = report.as_ref().and_then(|r| r["requirements"].as_array());
        for r in rows.into_iter().flatten() {
            let story = r["key"].as_str().unwrap_or_default();
            let linked = r["linked_tests"].as_array().into_iter().flatten();
            for t in linked.filter_map(Value::as_str) {
                if wanted.contains(t) {
                    out.entry(t.to_string()).or_default().push(story.into());
                }
            }
        }
        let unknown: BTreeSet<String> = tests
            .iter()
            .filter(|t| !out.contains_key(*t))
            .take(MOST_TESTS)
            .cloned()
            .collect();
        if unknown.is_empty() {
            return out;
        }
        let types = self.requirement_types_for(project).await;
        let is_story = |t: &str| {
            types.iter().any(|x| x.eq_ignore_ascii_case(t)) && !crate::bugs::is_bug_name(t)
        };
        let mut read = BTreeMap::new();
        self.read_keys(unknown, &mut read).await;
        for (k, i) in &read {
            let stories = i.links.iter().filter(|l| is_story(&l.issue_type));
            let stories: BTreeSet<&String> = stories.map(|l| &l.key).collect();
            out.insert(k.clone(), stories.into_iter().cloned().collect());
        }
        out
    }

    /// Say of the executions among `items` that say it neither themselves nor in the app what they
    /// are for, by the stories of their tests (`for`).
    pub async fn say_what_for(&self, project: &str, items: &mut [Value], today: Day) {
        let unclear = |i: &Value| i["kind"] == "execution" && i["for"].is_null();
        let keys: Vec<String> = items
            .iter()
            .filter(|i| unclear(i) && i["runs"]["total"].as_u64().unwrap_or(0) > 0)
            .filter_map(|i| i["key"].as_str().map(String::from))
            .take(MOST_UNCLEAR)
            .collect();
        if keys.is_empty() {
            return;
        }
        let read = keys.iter().map(|k| self.jira.execution_runs(k));
        let read = futures::future::join_all(read).await;
        let of: BTreeMap<&String, Vec<String>> = keys
            .iter()
            .zip(read)
            .filter_map(|(k, r)| Some((k, r.ok()??.into_iter().map(|r| r.test).collect())))
            .collect();
        let tests: BTreeSet<String> = of.values().flatten().cloned().collect();
        let tests: Vec<String> = tests.into_iter().take(MOST_TESTS).collect();
        let by_test = self.stories_of(project, &tests).await;
        let mut stories = BTreeMap::new();
        let all: BTreeSet<String> = by_test.values().flatten().cloned().collect();
        self.read_keys(all, &mut stories).await;
        let versions = self.jira.versions(project).await.unwrap_or_default();
        for i in items.iter_mut().filter(|i| unclear(i)) {
            let mine = i["key"].as_str().map(String::from);
            let Some(l) = mine.and_then(|k| of.get(&k)) else {
                continue;
            };
            let s: BTreeSet<&String> = l.iter().filter_map(|t| by_test.get(t)).flatten().collect();
            let s: Vec<&Issue> = s.into_iter().filter_map(|k| stories.get(k)).collect();
            i["for"] = json!(of_stories(&s, &versions, today));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> Day {
        crate::dates::day("2026-12-28").unwrap()
    }
    fn sprint(id: u64, state: &str, end: &str) -> Sprint {
        Sprint {
            id,
            name: format!("Sprint {id}"),
            state: state.into(),
            end: end.into(),
            ..Default::default()
        }
    }
    fn issue(sprints: Vec<Sprint>, versions: &[&str]) -> Issue {
        Issue {
            sprints,
            fix_versions: versions.iter().map(|v| v.to_string()).collect(),
            ..Default::default()
        }
    }
    fn versions() -> Vec<Version> {
        let v = |name: &str, released, date: &str| Version {
            name: name.into(),
            released,
            release_date: date.into(),
            ..Default::default()
        };
        vec![v("5.1", true, "2026-10-01"), v("5.2", false, "2027-01-15")]
    }

    /// Jira Data Center gives the sprints of an issue as texts, Cloud and newer versions as objects.
    #[test]
    fn the_sprints_of_an_issue_are_read_in_both_forms() {
        let text = "com.atlassian.greenhopper.service.sprint.Sprint@1f2e[id=42,rapidViewId=7,\
            state=ACTIVE,name=Sprint 42, maps,startDate=2026-12-21T09:00:00.000+03:00,\
            endDate=2027-01-03T18:00:00.000+03:00,completeDate=<null>,sequence=42,goal=Areas, done=yes]";
        let field = json!([text, {"id": 43, "name": "Sprint 43", "state": "future", "boardId": 7,
            "startDate": "2027-01-04T06:00:00.000Z", "endDate": "2027-01-18T06:00:00.000Z"}, "nonsense"]);
        let l = crate::jira::sprints_in(&field);
        assert_eq!(l.len(), 2, "{l:?}");
        let s = &l[0];
        assert_eq!(
            (s.id, s.name.as_str(), s.state.as_str()),
            (42, "Sprint 42, maps", "active")
        );
        assert_eq!(
            (s.end.as_str(), s.goal.as_str()),
            ("2027-01-03", "Areas, done=yes")
        );
        assert_eq!((l[1].id, l[1].end.as_str()), (43, "2027-01-18"));
        assert!(crate::jira::sprints_in(&Value::Null).is_empty());
    }

    #[test]
    fn an_execution_says_itself_what_it_is_for() {
        let of = |i: &Issue, p: Option<&Value>| said(i, p, &versions(), today());
        let i = issue(
            vec![
                sprint(41, "closed", "2026-12-15"),
                sprint(42, "active", "2027-01-03"),
            ],
            &["5.2"],
        );
        let f = of(&i, None).unwrap();
        assert_eq!(
            (&f["kind"], &f["name"]),
            (&json!("sprint"), &json!("Sprint 42"))
        );
        assert_eq!(f["days_left"], 6);
        // a sprint that ended says less than the release
        let i = issue(vec![sprint(41, "closed", "2026-12-15")], &["5.1", "5.2"]);
        let f = of(&i, None).unwrap();
        assert_eq!((&f["kind"], &f["name"]), (&json!("release"), &json!("5.2")));
        assert_eq!(f["days_left"], 18);
        // and more than nothing
        let f = of(&issue(vec![sprint(41, "closed", "2026-12-15")], &[]), None);
        assert_eq!(f.unwrap()["id"], 41);
        assert!(of(&issue(vec![], &[]), None).is_none());
        // planned in the app for a sprint
        let p = json!(sprint(43, "future", "2027-01-20"));
        let f = of(&issue(vec![], &["5.2"]), Some(&p)).unwrap();
        assert_eq!((&f["kind"], &f["id"]), (&json!("sprint"), &json!(43)));
    }

    #[test]
    fn the_stories_say_it_where_they_agree() {
        let of = |l: &[&Issue]| of_stories(l, &versions(), today());
        let a = issue(vec![sprint(42, "active", "2027-01-03")], &["5.2"]);
        let b = issue(vec![sprint(42, "active", "2027-01-03")], &[]);
        assert_eq!(of(&[&a, &b]).unwrap()["id"], 42);
        // one of them is in another sprint: the release they share
        let c = issue(vec![sprint(43, "active", "2027-01-05")], &["5.2"]);
        assert_eq!(of(&[&a, &c]).unwrap()["name"], "5.2");
        // no common one: nothing is guessed
        assert!(of(&[&b, &c]).is_none());
        assert!(of(&[&a, &issue(vec![], &["5.1"])]).is_none());
        assert!(of(&[]).is_none());
    }

    #[test]
    fn a_plan_is_remembered() {
        let store = Store::open(":memory:").unwrap();
        plan_for(&store, "P-9", &sprint(43, "active", "2027-01-20")).unwrap();
        plan_for(&store, "P-10", &sprint(44, "active", "2027-01-20")).unwrap();
        let all = planned(&store);
        assert_eq!((all.len(), &all["P-9"]["id"]), (2, &json!(43)));
    }
}
