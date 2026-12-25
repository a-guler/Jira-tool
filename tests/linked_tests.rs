//! What a requirement's result in the portfolio rests on: tests that are linked with it although
//! they are in another Jira project, the last run of a test, and matches that the text of the
//! product shows.
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::jira::JiraApi;
use jira_test_assistant::models::{Issue, Link, Project, TestRun, Version};
use jira_test_assistant::portfolio::compare::Which;
use jira_test_assistant::portfolio::judge::DOUBT_SYSTEM;
use jira_test_assistant::portfolio::views::World;
use jira_test_assistant::portfolio::{save_map, Followed, Item, Map, Relation};
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// The project MAP uses the product RAD. The tests of MAP are in the Jira project QA.
#[derive(Default)]
struct Jira {
    /// Stories that RAD got later
    new: Mutex<Vec<Issue>>,
}

fn issue(key: &str, kind: &str, summary: &str, links: &[(&str, &str)]) -> Issue {
    Issue {
        key: key.into(),
        issue_type: kind.into(),
        summary: summary.into(),
        done: kind == "Story",
        links: links
            .iter()
            .map(|(k, of)| Link {
                key: k.to_string(),
                issue_type: of.to_string(),
                link_type: "Tested by".into(),
                direction: "outward".into(),
            })
            .collect(),
        ..Default::default()
    }
}

fn all() -> Vec<Issue> {
    let test = |k, s| issue(k, "Test", s, &[]);
    let run = |k: &str, day: &str| Issue {
        created: format!("2026-{day}T09:00:00.000+0000"),
        ..issue(k, "Test Execution", "Run", &[])
    };
    vec![
        issue(
            "RAD-1",
            "Story",
            "Show radar tracks on the map",
            &[("RAD-10", "Test")],
        ),
        issue("RAD-2", "Story", "Export the operator report", &[]),
        Issue {
            done: false,
            ..issue("RAD-3", "Story", "Play an alarm sound", &[])
        },
        test("RAD-10", "Radar tracks are drawn"),
        issue(
            "MAP-1",
            "Story",
            "Show radar tracks on the map",
            &[("QA-5", "Test")],
        ),
        issue("MAP-2", "Story", "Print the operator badge", &[]),
        issue("MAP-3", "Story", "Hide radar tracks by speed", &[]),
        issue("MAP-4", "Story", "Play an alarm sound", &[]),
        run("MAP-50", "11-02"),
        test("QA-5", "Tracks are shown"),
        test("QA-6", "Nothing of the map"),
        // edited last, but the older one
        run("QA-20", "10-01"),
        run("QA-21", "11-01"),
    ]
}

#[async_trait]
impl JiraApi for Jira {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        Ok(vec![])
    }
    async fn search(&self, jql: &str, _: usize) -> Result<Vec<Issue>> {
        let mut l = all();
        l.extend(self.new.lock().unwrap().clone());
        match jql.strip_prefix("key in (").and_then(|r| r.split_once(')')) {
            Some((keys, _)) => l.retain(|i| keys.split(", ").any(|k| k == i.key)),
            None => l.retain(|i| {
                let project = i.key.split('-').next().unwrap();
                jql.contains(&format!("project = \"{project}\""))
                    && jql.contains(&format!("\"{}\"", i.issue_type))
            }),
        }
        Ok(l)
    }
    async fn issue_types(&self, _: &str) -> Result<Vec<String>> {
        Ok(["Story", "Test", "Test Execution"].map(String::from).into())
    }
    async fn versions(&self, _: &str) -> Result<Vec<Version>> {
        Ok(vec![])
    }
    async fn execution_runs(&self, key: &str) -> Result<Option<Vec<TestRun>>> {
        let run = |test: &str, status: &str| TestRun {
            test: test.into(),
            status: status.into(),
        };
        Ok(Some(match key {
            "QA-20" => vec![run("QA-5", "FAIL"), run("QA-6", "PASS")],
            "QA-21" => vec![run("QA-5", "PASS")],
            _ => vec![run("RAD-10", "FAIL")],
        }))
    }
    async fn create_issue(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &[String],
        _: Option<&str>,
    ) -> Result<String> {
        unreachable!()
    }
    async fn link(&self, _: &str, _: &str, _: &str) -> Result<()> {
        unreachable!()
    }
}

/// Calls everything covered. Asked a second time, it sees that RAD-2 is something else, but
/// insists on MAP-3 with words that nobody wrote.
#[derive(Default)]
struct Hasty(Mutex<Vec<String>>);
#[async_trait]
impl Ai for Hasty {
    async fn complete(&self, system: &str, user: &str, _: Option<&Value>) -> Result<String> {
        let again = system.starts_with(DOUBT_SYSTEM);
        let mut items = vec![];
        for (n, need) in user.split("=== Need ").skip(1).enumerate() {
            let (cap, quote) = match need {
                x if x.contains("[MAP-1]") => ("RAD-1", "show radar tracks on the map"),
                x if x.contains("[MAP-2]") => ("RAD-2", ""),
                x if x.contains("[MAP-3]") => ("RAD-1", "hides slow tracks automatically"),
                _ => ("RAD-3", "Play an alarm sound"),
            };
            if again {
                self.0.lock().unwrap().push(cap.to_string());
            }
            let verdict = match again && cap == "RAD-2" {
                true => "missing",
                false => "covered",
            };
            items.push(json!({"n": n + 1, "by": [{"key": cap, "quote": quote}],
                "delta": "", "kind": "none", "verdict": verdict}));
        }
        Ok(json!({ "items": items }).to_string())
    }
}

fn analyzer() -> (Analyzer, Arc<Hasty>) {
    let ai = Arc::new(Hasty::default());
    (with(ai.clone(), Arc::new(Jira::default())), ai)
}

fn with(ai: Arc<dyn Ai>, jira: Arc<Jira>) -> Analyzer {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.requirement_types = vec!["Story".into()];
    Analyzer {
        s,
        jira,
        ai,
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    }
}

/// MAP uses RAD.
fn portfolio(a: &Analyzer) -> Vec<Followed> {
    let followed: Vec<Followed> = vec![
        ("MAP".into(), "Map Viewer".into()),
        ("RAD".into(), "Radar".into()),
    ];
    let item = |id: &str, kind: &str| Item {
        id: id.into(),
        project: id.into(),
        kind: kind.into(),
        ..Default::default()
    };
    let uses = Relation {
        from: "MAP".into(),
        to: "RAD".into(),
        kind: "uses".into(),
        ..Default::default()
    };
    let map = Map {
        items: vec![item("MAP", "project"), item("RAD", "product")],
        relations: vec![uses],
        ..Default::default()
    };
    save_map(&a.store, &map, &followed).unwrap();
    followed
}

#[tokio::test]
async fn a_linked_test_of_another_project_counts() {
    let (a, _) = analyzer();
    let f = a.fetch_all("MAP").await.unwrap();
    let keys: Vec<&str> = f.tests.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(
        keys,
        ["QA-5"],
        "linked by \"Tested by\"; QA-6 is not linked"
    );
}

#[tokio::test]
async fn the_last_run_counts_not_the_execution_that_was_edited_last() {
    let (a, _) = analyzer();
    let last = a.recent_execution_runs("QA", "").await.last();
    assert_eq!(last["QA-5"].status, "PASS");
    assert_eq!(last["QA-5"].execution, "QA-21");
    assert_eq!(last["QA-6"].status, "PASS");
}

#[tokio::test]
async fn a_match_counts_only_when_the_product_says_so() {
    let (a, ai) = analyzer();
    let followed = portfolio(&a);
    let t = Tracker::new("portfolio:");
    a.compare_portfolio(&followed, Which::default(), &t)
        .await
        .unwrap();
    let mut again = ai.0.lock().unwrap().clone();
    again.sort();
    assert_eq!(again, ["RAD-1", "RAD-2"], "only what is doubtful");

    let w = World::load(&a, &followed).unwrap();
    let v = w.needs_view("MAP", None).unwrap();
    let need = |key: &str| {
        let all = v["needs"].as_array().unwrap();
        all.iter().find(|n| n["key"] == key).unwrap().clone()
    };
    // shown by the text of the product, and its own test passed in the other project; that the
    // product's test failed here is named
    let n = need("MAP-1");
    assert_eq!((&n["status"], &n["tests"]), (&json!("covered"), &json!(1)));
    assert_eq!(n["by"][0]["quote"], "Show radar tracks on the map");
    assert_eq!(n["verified"], "passed");
    assert_eq!(n["failures"][0]["key"], "RAD-10");
    assert_eq!(n["failures"][0]["of"], "Radar");
    // nothing to quote: something else
    let n = need("MAP-2");
    assert_eq!(
        (&n["status"], n["by"][0]["caps"].as_array()),
        (&json!("missing"), Some(&vec![]))
    );
    // the quote is not in the product
    let n = need("MAP-3");
    assert_eq!(
        (&n["status"], &n["by"][0]["how"]),
        (&json!("check"), &json!("unproven"))
    );
    assert_eq!(n["by"][0]["caps"][0]["key"], "RAD-1");
    // the product has it, but it is not finished
    let n = need("MAP-4");
    assert_eq!(n["status"], "unfinished");
    assert_eq!(n["by"][0]["caps"][0]["waits"], "status");

    // nothing is left to ask, also about what could not be shown
    let d = w.overview();
    assert_eq!(d["items"][0]["to_compare"], 0, "{d}");
}

/// Finds nothing in the products, and remembers the requests.
#[derive(Default)]
struct Nothing(Mutex<Vec<String>>);
#[async_trait]
impl Ai for Nothing {
    async fn complete(&self, _: &str, user: &str, _: Option<&Value>) -> Result<String> {
        self.0.lock().unwrap().push(user.to_string());
        let missing = |n| json!({"n": n, "act": "print", "by": [], "verdict": "missing", "delta": "All of it."});
        let n = user.matches("=== Need ").count();
        let items: Vec<Value> = (1..=n).map(missing).collect();
        Ok(json!({ "items": items }).to_string())
    }
}

#[tokio::test]
async fn a_new_capability_is_compared_with_what_was_missing_and_is_like_it() {
    let (ai, jira) = (Arc::new(Nothing::default()), Arc::new(Jira::default()));
    let a = with(ai.clone(), jira.clone());
    let followed = portfolio(&a);
    let compare = || async {
        let t = Tracker::new("portfolio:");
        a.compare_portfolio(&followed, Which::default(), &t)
            .await
            .unwrap();
        // the short questions about the titles of all capabilities, and the comparison
        std::mem::take(&mut *ai.0.lock().unwrap())
            .into_iter()
            .partition::<Vec<String>, _>(|q| q.starts_with("What the products can do"))
    };
    let (titles, first) = compare().await;
    assert_eq!(first.len(), 1, "all needs in one request: {first:?}");
    assert_eq!(titles.len(), 1, "{titles:?}");
    assert!(titles[0].contains("C2 Export the operator report"));
    // the same words need no AI
    for (key, asked) in [
        ("MAP-1", false),
        ("MAP-2", true),
        ("MAP-3", true),
        ("MAP-4", false),
    ] {
        assert_eq!(
            first[0].contains(&format!("[{key}]")),
            asked,
            "{key}: {first:?}"
        );
    }
    assert_eq!(compare().await, (vec![], vec![]), "nothing has changed");
    let new = |key: &str, text: &str| {
        jira.new
            .lock()
            .unwrap()
            .push(issue(key, "Story", text, &[]))
    };
    new("RAD-4", "Print badges for visitors");
    let (titles, again) = compare().await;
    assert_eq!((titles.len(), again.len()), (1, 1), "{titles:?} {again:?}");
    assert!(
        titles[0].contains("Print badges for visitors") && !titles[0].contains("Show radar tracks"),
        "only what is new: {titles:?}"
    );
    assert!(again[0].contains("[MAP-2]") && again[0].contains("RAD-4"));
    assert!(
        !again[0].contains("[MAP-3]"),
        "it is not about that: {again:?}"
    );
    // like nothing that is needed
    new("RAD-5", "Change the password");
    let (titles, again) = compare().await;
    assert_eq!((titles.len(), again.len()), (1, 0), "{titles:?} {again:?}");
}
