//! Planning a test run: what is known of the tests that were picked, the tests divided between
//! several people, and the executions created for them.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::models::{JiraUser, Sprint};
use crate::release::ExecChoices;

/// People a run is divided between, at most.
pub const MOST_PEOPLE: usize = 12;

/// The tests as `parts` lists of about the same length. The tests of a story stay together; a test
/// of two stories holds them together too, as long as that is no more than a fair share.
pub fn divide(
    tests: &[String],
    stories: &BTreeMap<String, Vec<String>>,
    parts: usize,
) -> Vec<Vec<String>> {
    let parts = parts.clamp(1, MOST_PEOPLE);
    let fair = tests.len().div_ceil(parts);
    let none: Vec<String> = vec![];
    let of = |t: &String| stories.get(t).unwrap_or(&none);
    // stories with a common test belong to the same group: each points to the group's first one
    let mut group: BTreeMap<&String, &String> = BTreeMap::new();
    fn first<'a>(group: &BTreeMap<&'a String, &'a String>, s: &'a String) -> &'a String {
        let mut s = s;
        while let Some(up) = group.get(s).filter(|up| **up != s) {
            s = up;
        }
        s
    }
    for t in tests {
        let mut its = of(t).iter();
        let Some(one) = its.next() else { continue };
        let top = first(&group, one);
        group.insert(top, top);
        for s in its {
            let other = first(&group, s);
            group.insert(other, first(&group, one));
        }
    }
    let mut together: BTreeMap<&String, Vec<&String>> = BTreeMap::new();
    for t in tests {
        // a test without a story stands alone
        let of = of(t).first().map_or(t, |s| first(&group, s));
        together.entry(of).or_default().push(t);
    }
    let mut piles: Vec<Vec<&String>> = vec![];
    for (_, l) in together {
        if l.len() <= fair {
            piles.push(l);
            continue;
        }
        // too many for one person: by the first story of each test
        let mut by: BTreeMap<&String, Vec<&String>> = BTreeMap::new();
        for t in l {
            by.entry(of(t).first().unwrap_or(t)).or_default().push(t);
        }
        piles.extend(by.into_values());
    }
    // the biggest first, always to who has the least
    piles.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut out: Vec<BTreeSet<&String>> = vec![BTreeSet::new(); parts];
    for p in piles {
        if let Some(least) = out.iter_mut().min_by_key(|o| o.len()) {
            least.extend(p);
        }
    }
    let in_order = |l: BTreeSet<&String>| -> Vec<String> {
        tests.iter().filter(|t| l.contains(*t)).cloned().collect()
    };
    out.into_iter()
        .map(in_order)
        .filter(|l| !l.is_empty())
        .collect()
}

/// One execution of a plan.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct One {
    pub summary: String,
    pub tests: Vec<String>,
    pub assignee: Option<JiraUser>,
}

/// A test run as it was planned.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Plan {
    /// One execution per person
    pub runs: Vec<One>,
    /// The fix version ("": none), the test plan ("": none) and the day it is due ("": not said)
    pub version: String,
    pub plan: String,
    pub due: String,
    /// The sprint it is for; the app remembers it
    pub sprint: Option<Sprint>,
    /// Why these tests: a sentence for the description
    pub about: String,
}

impl Analyzer {
    /// What a plan shows of these tests: title, stories, last result, and whether the story
    /// changed after the test was edited.
    pub async fn picked_tests(&self, project: &str, tests: &[String]) -> Result<Value> {
        let mut read = BTreeMap::new();
        let issues = self.read_keys(tests.iter().cloned().collect(), &mut read);
        let ((), (last, note), stories) = tokio::join!(
            issues,
            self.last_results(project, tests),
            self.stories_of(project, tests)
        );
        let report = self.store.latest_report(project)?;
        let stale = report.as_ref().and_then(|r| r["stale_tests"].as_array());
        let stale: BTreeSet<&str> = stale
            .into_iter()
            .flatten()
            .filter_map(|s| s["test"].as_str())
            .collect();
        let rows: Vec<Value> = tests
            .iter()
            .map(|t| {
                let run = last.get(t);
                json!({
                    "key": t, "summary": read.get(t).map(|i| i.summary.as_str()).unwrap_or(""),
                    "stories": stories.get(t).cloned().unwrap_or_default(),
                    "needs_update": stale.contains(t.as_str()),
                    "last_run": run.map(|l| json!({"status": l.status,
                        "result": crate::run_status::kind(&l.status), "execution": l.execution})),
                })
            })
            .collect();
        Ok(json!({"tests": rows, "note": note}))
    }

    /// Create the executions of a plan, one after the other. What was created before an error is
    /// told with it; an error of the first one is returned.
    pub async fn create_plan(&self, project: &str, p: &Plan) -> Result<Value> {
        let versions: Vec<String> = match p.version.trim() {
            "" => vec![],
            v => vec![v.to_string()],
        };
        let mut made: Vec<Value> = vec![];
        let mut error = Value::Null;
        for one in &p.runs {
            let n = one.tests.len();
            let description = format!(
                "Test execution with {n} test{}, planned with Jira Test Assistant.{}{}",
                if n == 1 { "" } else { "s" },
                if p.about.is_empty() { "" } else { "\n" },
                p.about,
            );
            let more = ExecChoices {
                plan: p.plan.clone(),
                assignee: one.assignee.clone(),
                due: p.due.clone(),
            };
            let r = self
                .create_execution_in(
                    project,
                    &versions,
                    &one.summary,
                    &description,
                    &one.tests,
                    &more,
                )
                .await;
            let mut r = match r {
                Ok(r) => r,
                Err(e) if made.is_empty() => return Err(e),
                Err(e) => {
                    error = json!({"summary": one.summary, "why": crate::trouble::text(&e),
                        "left": p.runs.len() - made.len()});
                    break;
                }
            };
            if let (Some(s), Some(key)) = (&p.sprint, r["key"].as_str()) {
                crate::runs_for::plan_for(&self.store, key, s)?;
            }
            r["summary"] = json!(one.summary);
            r["assignee"] = json!(one.assignee.as_ref().map(|u| &u.name));
            made.push(r);
        }
        Ok(json!({"dry_run": self.s.dry_run, "created": made, "error": error}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(l: &[&str]) -> Vec<String> {
        l.iter().map(|k| k.to_string()).collect()
    }
    fn stories(l: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        l.iter().map(|(t, s)| (t.to_string(), keys(s))).collect()
    }

    #[test]
    fn the_tests_of_a_story_stay_together() {
        let tests = keys(&["T-1", "T-2", "T-3", "T-4", "T-5", "T-6"]);
        let of = stories(&[
            ("T-1", &["S-1"]),
            ("T-2", &["S-2"]),
            ("T-3", &["S-1"]),
            ("T-4", &["S-3"]),
            ("T-5", &["S-1"]),
            ("T-6", &["S-2"]),
        ]);
        let two = divide(&tests, &of, 2);
        assert_eq!(
            two,
            [keys(&["T-1", "T-3", "T-5"]), keys(&["T-2", "T-4", "T-6"])]
        );
        assert_eq!(divide(&tests, &of, 1), std::slice::from_ref(&tests));
        // a story is not torn apart, also when that is uneven
        let one = stories(&[("T-1", &["S-1"]), ("T-2", &["S-1"]), ("T-3", &["S-1"])]);
        let l = divide(&keys(&["T-1", "T-2", "T-3"]), &one, 2);
        assert_eq!(l, [keys(&["T-1", "T-2", "T-3"])]);
    }

    #[test]
    fn a_test_of_two_stories_holds_them_together_when_that_is_fair() {
        let of = stories(&[
            ("T-1", &["S-1"]),
            ("T-2", &["S-1", "S-2"]),
            ("T-3", &["S-2"]),
        ]);
        let tests = keys(&["T-1", "T-2", "T-3", "T-4", "T-5", "T-6"]);
        let two = divide(&tests, &of, 2);
        assert_eq!(
            two,
            [keys(&["T-1", "T-2", "T-3"]), keys(&["T-4", "T-5", "T-6"])]
        );
        // three people: all three together would be too many for one of them
        let three = divide(&tests, &of, 3);
        assert_eq!(three.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 2]);
        assert!(three.contains(&keys(&["T-1", "T-2"])), "{three:?}");
    }

    #[test]
    fn tests_without_a_story_are_shared_out_evenly() {
        let tests: Vec<String> = (1..=10).map(|n| format!("T-{n}")).collect();
        let l = divide(&tests, &BTreeMap::new(), 3);
        assert_eq!(l.iter().map(Vec::len).collect::<Vec<_>>(), [4, 3, 3]);
        let all: BTreeSet<&String> = l.iter().flatten().collect();
        assert_eq!(all.len(), 10);
        // more people than tests
        assert_eq!(divide(&tests[..2], &BTreeMap::new(), 5).len(), 2);
    }
}
