//! Jira fields of the tests about to be created: who they are assigned to, the test set they
//! join and their labels and components. The project keeps defaults for the assignee and the
//! test set; suggestions come from the tests that already exist for the same story, the same
//! epic or the same component.
use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::{coverage_map, Analyzer};
use crate::models::{Issue, JiraUser, TestSetRef};
use crate::store::Store;
use crate::testsets::key_order;

/// The project's defaults for new tests.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Defaults {
    /// None or an empty id: nobody.
    #[serde(default)]
    pub assignee: Option<JiraUser>,
    /// None or an empty key: no test set.
    #[serde(default)]
    pub test_set: Option<TestSetRef>,
}

fn defaults_key(project: &str) -> String {
    format!("new-test-defaults:{project}")
}

/// The project's defaults (none when never set).
pub fn defaults(store: &Store, project: &str) -> Result<Defaults> {
    Ok(store
        .get_setting(&defaults_key(project))?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

pub fn put_defaults(store: &Store, project: &str, d: &Defaults) -> Result<()> {
    store.put_setting(&defaults_key(project), &serde_json::to_value(d)?)
}

/// Who a new test is assigned to: its own choice, else the project's default (None: nobody).
pub fn assignee_of<'a>(
    own: &'a Option<JiraUser>,
    default: &'a Option<JiraUser>,
) -> Option<&'a JiraUser> {
    own.as_ref()
        .or(default.as_ref())
        .filter(|u| !u.id.trim().is_empty())
}

/// The test set a new test joins: its own choice, else the project's default (None: none).
pub fn test_set_of<'a>(
    own: &'a Option<TestSetRef>,
    default: &'a Option<TestSetRef>,
) -> Option<&'a TestSetRef> {
    own.as_ref()
        .or(default.as_ref())
        .filter(|s| !s.key.trim().is_empty())
}

/// How close an existing test is to the story a new test covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Near {
    Component = 1,
    Epic = 2,
    Story = 3,
}

impl Near {
    fn weight(self) -> usize {
        self as usize
    }
    /// "3 tests of SHOP-2", "2 tests of the same epic", "4 tests with the same component"
    fn tests(self, n: usize, story: &str) -> String {
        let t = if n == 1 { "test" } else { "tests" };
        match self {
            Near::Story => format!("{n} {t} of {story}"),
            Near::Epic => format!("{n} {t} of the same epic"),
            Near::Component => format!("{n} {t} with the same component"),
        }
    }
}

/// The existing tests close to `story`, each with how close it is.
fn related<'a>(
    story: &Issue,
    reqs: &[Issue],
    tests: &'a [Issue],
    cov: &BTreeMap<String, Vec<Issue>>,
) -> Vec<(&'a Issue, Near)> {
    // the components of a test: those of the stories it tests, else its own
    let mut stories_of: HashMap<&str, Vec<&Issue>> = HashMap::new();
    for r in reqs {
        for t in cov.get(&r.key).into_iter().flatten() {
            stories_of.entry(t.key.as_str()).or_default().push(r);
        }
    }
    let mut out = vec![];
    for t in tests {
        let of = stories_of.get(t.key.as_str()).cloned().unwrap_or_default();
        let near = if of.iter().any(|r| r.key == story.key) {
            Some(Near::Story)
        } else if !story.parent.is_empty() && of.iter().any(|r| r.parent == story.parent) {
            Some(Near::Epic)
        } else {
            let comps: Vec<&String> = if of.iter().any(|r| !r.components.is_empty()) {
                of.iter().flat_map(|r| &r.components).collect()
            } else {
                t.components.iter().collect()
            };
            comps
                .iter()
                .any(|c| story.components.contains(c))
                .then_some(Near::Component)
        };
        if let Some(n) = near {
            out.push((t, n));
        }
    }
    out
}

/// The closest kind among `near` and how many tests of that kind there are.
fn closest(near: &[Near]) -> (Near, usize) {
    let best = near.iter().copied().max().unwrap_or(Near::Component);
    (best, near.iter().filter(|n| **n == best).count())
}

/// Suggested labels, test set, assignee and components for new tests of `story`.
pub fn suggest(
    story: &Issue,
    reqs: &[Issue],
    tests: &[Issue],
    cov: &BTreeMap<String, Vec<Issue>>,
    sets: &[Issue],
    members: &BTreeMap<String, Vec<String>>,
    configured_labels: &[String],
) -> Value {
    let rel = related(story, reqs, tests, cov);
    let same_story = rel.iter().filter(|(_, n)| *n == Near::Story).count();
    let total: usize = rel.iter().map(|(_, n)| n.weight()).sum();
    let skip = |l: &str| {
        configured_labels
            .iter()
            .any(|c| c.trim().replace(' ', "_").eq_ignore_ascii_case(l))
    };

    // labels on the related tests
    let mut by_label: BTreeMap<&str, Vec<Near>> = BTreeMap::new();
    for (t, n) in &rel {
        for l in &t.labels {
            if !skip(l) {
                by_label.entry(l.as_str()).or_default().push(*n);
            }
        }
    }
    let mut labels: Vec<(usize, Value)> = by_label
        .into_iter()
        .filter_map(|(l, near)| {
            let score: usize = near.iter().map(|n| n.weight()).sum();
            let on_story = near.iter().filter(|n| **n == Near::Story).count();
            let ok = (on_story > 0 && on_story * 2 >= same_story)
                || (near.len() >= 2 && score * 10 >= total * 3);
            ok.then(|| {
                let (kind, n) = closest(&near);
                let k = &story.key;
                let why = if kind != Near::Story {
                    format!("on {}", kind.tests(n, k))
                } else if on_story < same_story {
                    format!("on {on_story} of the {same_story} tests of {k}")
                } else if on_story == 1 {
                    format!("on the test of {k}")
                } else if on_story == 2 {
                    format!("on both tests of {k}")
                } else {
                    format!("on all {on_story} tests of {k}")
                };
                (score, json!({"label": l, "why": why}))
            })
        })
        .collect();
    // the story's own labels, when tests in the project use them too
    for l in &story.labels {
        if !skip(l)
            && !labels.iter().any(|(_, v)| v["label"] == l.as_str())
            && tests.iter().any(|t| t.labels.contains(l))
        {
            labels.push((0, json!({"label": l, "why": "the story has this label"})));
        }
    }
    labels.sort_by_key(|l| std::cmp::Reverse(l.0));
    let labels: Vec<Value> = labels.into_iter().take(5).map(|(_, v)| v).collect();

    // the set that holds the related tests (at least half of its tests are related)
    let near_of: HashMap<&str, Near> = rel.iter().map(|(t, n)| (t.key.as_str(), *n)).collect();
    let test_set = sets
        .iter()
        .filter_map(|s| {
            let m = members.get(&s.key)?;
            let near: Vec<Near> = m
                .iter()
                .filter_map(|k| near_of.get(k.as_str()).copied())
                .collect();
            let score: usize = near.iter().map(|n| n.weight()).sum();
            (score >= 3 && near.len() * 2 >= m.len()).then_some((score, near, m.len(), s))
        })
        .max_by(|a, b| {
            (a.0, a.1.len() * 1000 / a.2.max(1)).cmp(&(b.0, b.1.len() * 1000 / b.2.max(1)))
        })
        .map(|(_, near, _, s)| {
            let (kind, n) = closest(&near);
            json!({"key": s.key, "name": s.summary, "why": format!("holds {}", kind.tests(n, &story.key))})
        });

    // who the related tests are assigned to
    let mut by_person: BTreeMap<&str, (String, Vec<Near>)> = BTreeMap::new();
    for (t, n) in &rel {
        if !t.assignee_id.is_empty() {
            by_person
                .entry(t.assignee_id.as_str())
                .or_insert_with(|| (t.assignee.clone(), vec![]))
                .1
                .push(*n);
        }
    }
    let assigned: usize = by_person
        .values()
        .flat_map(|(_, v)| v)
        .map(|n| n.weight())
        .sum();
    let story_assigned = by_person
        .values()
        .flat_map(|(_, v)| v)
        .filter(|n| **n == Near::Story)
        .count();
    let assignee = by_person
        .iter()
        .map(|(id, (name, near))| {
            (
                near.iter().map(|n| n.weight()).sum::<usize>(),
                id,
                name,
                near,
            )
        })
        .filter(|(score, _, _, near)| {
            let on_story = near.iter().filter(|n| **n == Near::Story).count();
            (on_story > 0 && on_story * 2 >= story_assigned)
                || (near.len() >= 2 && score * 10 >= assigned * 4)
        })
        // the people of the story's own tests first
        .max_by_key(|(score, _, _, near)| (closest(near).0, *score))
        .map(|(_, id, name, near)| {
            let (kind, n) = closest(near);
            json!({"id": id, "name": name, "why": format!("has {}", kind.tests(n, &story.key))})
        });

    json!({
        "labels": labels,
        "test_set": test_set,
        "assignee": assignee,
        "components": story.components,
    })
}

impl Analyzer {
    /// Suggestions for new tests of `stories`, with the project's test sets and the people its
    /// tests are assigned to (for choosing by hand).
    pub async fn field_suggestions(&self, project: &str, stories: &[String]) -> Result<Value> {
        let (d, me) = tokio::join!(
            self.load_sets(project, false),
            tokio::time::timeout(std::time::Duration::from_secs(5), self.jira.myself()),
        );
        let d = d?;
        let me = me.ok().and_then(|r| r.ok()).flatten();
        let cov = coverage_map(&d.reqs, &d.tests);
        let mut out = serde_json::Map::new();
        for key in stories {
            if let Some(story) = d.reqs.iter().find(|r| &r.key == key) {
                out.insert(
                    key.clone(),
                    suggest(
                        story,
                        &d.reqs,
                        &d.tests,
                        &cov,
                        &d.sets,
                        &d.members,
                        &self.s.test_labels,
                    ),
                );
            }
        }
        let mut sets: Vec<&Issue> = d.sets.iter().collect();
        sets.sort_by_key(|s| std::cmp::Reverse(key_order(&s.key)));
        let sets: Vec<Value> = sets
            .iter()
            .map(|s| json!({"key": s.key, "name": s.summary, "tests": d.members.get(&s.key).map_or(0, Vec::len)}))
            .collect();
        let mut people: BTreeMap<&str, (&str, usize)> = BTreeMap::new();
        for t in &d.tests {
            if !t.assignee_id.is_empty() {
                people
                    .entry(t.assignee_id.as_str())
                    .or_insert((t.assignee.as_str(), 0))
                    .1 += 1;
            }
        }
        let mut people: Vec<(&str, &str, usize)> =
            people.into_iter().map(|(id, (n, c))| (id, n, c)).collect();
        people.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(b.1)));
        let people: Vec<Value> = people
            .into_iter()
            .take(15)
            .map(|(id, name, n)| json!({"id": id, "name": name, "tests": n}))
            .collect();
        Ok(json!({
            "stories": out,
            "sets": sets,
            "can_use_sets": d.set_type.is_some(),
            "note": d.note,
            "people": people,
            "me": me,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Link;

    fn issue(key: &str, parent: &str, comps: &[&str], labels: &[&str], tests: &[&str]) -> Issue {
        Issue {
            key: key.into(),
            parent: parent.into(),
            components: comps.iter().map(|c| c.to_string()).collect(),
            labels: labels.iter().map(|c| c.to_string()).collect(),
            links: tests
                .iter()
                .map(|t| Link {
                    link_type: "Tests".into(),
                    direction: "inward".into(),
                    key: t.to_string(),
                    issue_type: "Test".into(),
                })
                .collect(),
            ..Default::default()
        }
    }
    fn test(key: &str, labels: &[&str], who: &str) -> Issue {
        Issue {
            assignee_id: who.to_lowercase(),
            assignee: who.into(),
            ..issue(key, "", &[], labels, &[])
        }
    }

    #[test]
    fn suggestions_come_from_the_tests_of_the_story_and_its_epic() {
        let reqs = vec![
            issue("P-1", "P-E", &["Accounts"], &[], &["P-101", "P-102"]),
            issue("P-2", "P-E", &["Accounts"], &[], &["P-103"]),
            issue("P-3", "", &["Search"], &["mobile"], &["P-104"]),
        ];
        let tests = vec![
            test("P-101", &["regression", "ai-generated"], "Ayse"),
            test("P-102", &["regression"], "Ayse"),
            test("P-103", &["login"], "Mehmet"),
            test("P-104", &["search", "mobile"], ""),
        ];
        let cov = coverage_map(&reqs, &tests);
        let sets = vec![
            Issue {
                summary: "Accounts".into(),
                ..issue("P-300", "", &[], &[], &[])
            },
            Issue {
                summary: "Everything".into(),
                ..issue("P-301", "", &[], &[], &[])
            },
        ];
        let members = BTreeMap::from([
            (
                "P-300".to_string(),
                vec!["P-101".to_string(), "P-103".into()],
            ),
            (
                "P-301".to_string(),
                vec![
                    "P-101".into(),
                    "P-104".into(),
                    "P-9".into(),
                    "P-8".into(),
                    "P-7".into(),
                ],
            ),
        ]);
        let conf = vec!["ai-generated".to_string()];
        let s = suggest(&reqs[0], &reqs, &tests, &cov, &sets, &members, &conf);
        // on both tests of the story; the configured label is not suggested again
        assert_eq!(s["labels"][0]["label"], "regression");
        assert_eq!(s["labels"][0]["why"], "on both tests of P-1");
        assert!(!s["labels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["label"] == "ai-generated"));
        // a single test of the same epic is not enough for its label
        assert!(!s["labels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["label"] == "login"));
        // the set made of related tests, not the big one where they are few
        assert_eq!(s["test_set"]["key"], "P-300");
        assert_eq!(s["test_set"]["why"], "holds 1 test of P-1");
        assert_eq!(s["assignee"]["id"], "ayse");
        assert_eq!(s["assignee"]["why"], "has 2 tests of P-1");
        assert_eq!(s["components"], json!(["Accounts"]));

        // a story without tests: what its epic's tests have
        let s = suggest(&reqs[1], &reqs, &tests, &cov, &sets, &members, &conf);
        assert_eq!(s["labels"][0]["label"], "regression");
        assert_eq!(s["labels"][0]["why"], "on 2 tests of the same epic");
        assert_eq!(s["test_set"]["key"], "P-300");
        assert_eq!(s["assignee"]["name"], "Mehmet");

        // the story's own label, used on tests in the project
        let s = suggest(&reqs[2], &reqs, &tests, &cov, &sets, &members, &conf);
        let labels: Vec<&str> = s["labels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["mobile", "search"]);
        assert!(s["test_set"].is_null(), "P-104 is one of five in P-301");
        assert!(s["assignee"].is_null());
    }

    #[test]
    fn a_draft_choice_wins_over_the_default() {
        let me = Some(JiraUser {
            id: "ali".into(),
            name: "Ali".into(),
            ..Default::default()
        });
        let nobody = Some(JiraUser::default());
        assert_eq!(assignee_of(&None, &me).unwrap().id, "ali");
        assert!(assignee_of(&nobody, &me).is_none());
        assert!(assignee_of(&None, &None).is_none());
        let set = Some(TestSetRef {
            key: "P-300".into(),
            name: "Accounts".into(),
        });
        assert_eq!(test_set_of(&None, &set).unwrap().key, "P-300");
        assert!(test_set_of(&Some(TestSetRef::default()), &set).is_none());
    }
}
