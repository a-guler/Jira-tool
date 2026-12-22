//! Stories that are finished still count when the app looks for tests and behaviour without a
//! story, and an issue that was deleted in Jira does not hide the others it is read with.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::jira::{JiraApi, JiraClient};
use jira_test_assistant::models::{Issue, Link, Project, SuggestedTest};
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// A project with an open story, a finished one and its test.
struct Finished;

fn issue(key: &str, t: &str, summary: &str, done: bool, link: &str) -> Issue {
    let links = (!link.is_empty()).then(|| Link {
        key: link.into(),
        issue_type: "Story".into(),
        link_type: "Tests".into(),
        direction: "outward".into(),
    });
    Issue {
        key: key.into(),
        issue_type: t.into(),
        summary: summary.into(),
        description: format!("{summary}."),
        done,
        links: links.into_iter().collect(),
        ..Default::default()
    }
}

#[async_trait]
impl JiraApi for Finished {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        Ok(vec![])
    }
    async fn search(&self, jql: &str, _: usize) -> Result<Vec<Issue>> {
        let all = [
            issue("P-1", "Story", "Export the route as a file", true, ""),
            issue("P-2", "Story", "Show the wind on the chart", false, ""),
            issue(
                "P-3",
                "Test",
                "Verify the route is exported as a file",
                false,
                "P-1",
            ),
        ];
        let open = jql.contains("(statusCategory != Done)");
        let wanted =
            |i: &Issue| jql.contains(&format!("\"{}\"", i.issue_type)) && !(open && i.done);
        Ok(all.into_iter().filter(wanted).collect())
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

/// Keeps what it is asked, and answers with nothing found.
#[derive(Default)]
struct Asked(Mutex<Vec<String>>);
#[async_trait]
impl Ai for Asked {
    async fn complete(&self, _: &str, user: &str, _: Option<&Value>) -> Result<String> {
        self.0.lock().unwrap().push(user.to_string());
        Ok(json!({"issues": [], "gaps": []}).to_string())
    }
}

fn analyzer() -> (Analyzer, Arc<Asked>) {
    let ai = Arc::new(Asked::default());
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.requirement_types = vec!["Story".into()];
    s.extra_jql = "statusCategory != Done".into();
    let a = Analyzer {
        s,
        jira: Arc::new(Finished),
        ai: ai.clone(),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    (a, ai)
}

#[tokio::test]
async fn a_test_of_a_finished_story_is_linked() {
    let (a, ai) = analyzer();
    let r = a.review_fields("P", &Tracker::new("P")).await.unwrap();
    // the finished story's own fields are not checked
    assert_eq!(r["issues_checked"], 2);
    let asked = ai.0.lock().unwrap().join("\n");
    let block = asked.split("=== P-3").nth(1).unwrap();
    assert!(
        block.contains("Linked stories: P-1 \"Export the route as a file\""),
        "{block}"
    );
    assert!(!block.contains("Linked stories: (none)"));
}

#[tokio::test]
async fn behaviour_of_a_finished_story_is_not_missing() {
    let (a, _) = analyzer();
    let r = a
        .find_missing_stories("P", &Tracker::new("P"))
        .await
        .unwrap();
    assert_eq!(r["gaps"], json!([]), "{r}");
    let f = a.fetch_all("P").await.unwrap();
    let keys = |v: &[Issue]| v.iter().map(|i| i.key.clone()).collect::<Vec<_>>();
    assert_eq!(
        (keys(&f.reqs), keys(&f.others)),
        (vec!["P-2".into()], vec!["P-1".into()])
    );
}

/// Jira with P-1 (fix version 2.0) and P-2; P-9 was deleted.
#[derive(Default)]
struct Deleted {
    searches: Mutex<Vec<String>>,
    created: Mutex<Vec<Value>>,
}

async fn search(
    State(d): State<Arc<Deleted>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let jql = q["jql"].clone();
    d.searches.lock().unwrap().push(jql.clone());
    let list = jql.split_once('(').unwrap().1.split_once(')').unwrap().0;
    let keys: Vec<&str> = list.split(',').map(str::trim).collect();
    let gone: Vec<String> = keys
        .iter()
        .filter(|k| !["P-1", "P-2"].contains(k))
        .map(|k| format!("An issue with key '{k}' does not exist for field 'key'."))
        .collect();
    if !gone.is_empty() {
        let e = json!({"errorMessages": gone, "errors": {}});
        return (StatusCode::BAD_REQUEST, Json(e));
    }
    let issues: Vec<Value> = keys
        .iter()
        .map(|k| {
            json!({"key": k, "fields": {"summary": k, "issuetype": {"name": "Story"},
                "status": {"name": "Open"}, "fixVersions": [{"name": "2.0"}]}})
        })
        .collect();
    let body = json!({"total": issues.len(), "startAt": 0, "issues": issues});
    (StatusCode::OK, Json(body))
}

async fn jira() -> (Settings, JiraClient, Arc<Deleted>) {
    let d = Arc::new(Deleted::default());
    let app = Router::new()
        .route("/rest/api/2/field", get(|| async { Json(json!([])) }))
        .route("/rest/api/2/search", get(search))
        .route(
            "/rest/api/2/issue",
            post(
                |State(d): State<Arc<Deleted>>, Json(b): Json<Value>| async move {
                    let mut all = d.created.lock().unwrap();
                    all.push(b["fields"].clone());
                    Json(json!({"key": format!("P-{}", 100 + all.len())}))
                },
            ),
        )
        .route(
            "/rest/api/2/issueLink",
            post(|| async { StatusCode::CREATED }),
        )
        .with_state(d.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.dry_run = false;
    s.jira_deployment = JiraDeployment::Server;
    s.jira_base_url = format!("http://{}", l.local_addr().unwrap());
    s.severity_field.clear();
    s.test_steps_mode = "description".into();
    s.test_preconditions = "description".into();
    s.test_fix_version = "story".into();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let c = JiraClient::new(&s).unwrap();
    (s, c, d)
}

#[tokio::test]
async fn a_deleted_issue_does_not_hide_the_others() {
    let (_, c, d) = jira().await;
    let found = c
        .search("key in (P-1, P-9, P-2, P-8) ORDER BY key", 10)
        .await
        .unwrap();
    let keys: Vec<&str> = found.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, ["P-1", "P-2"]);
    assert_eq!(
        d.searches.lock().unwrap().len(),
        2,
        "asked once more, not one by one"
    );
    // all of them deleted: none found; a single one: Jira's answer, as before
    assert!(c.search("key in (P-8, P-9)", 10).await.unwrap().is_empty());
    let e = c.search("key in (P-9)", 1).await.unwrap_err();
    assert!(format!("{e:#}").contains("P-9"), "{e:#}");
}

#[tokio::test]
async fn new_tests_keep_the_fix_version_when_one_story_was_deleted() {
    let (s, c, d) = jira().await;
    let store = Store::open(":memory:").unwrap();
    for (title, covers) in [("First", "P-1"), ("Second", "P-9")] {
        let t: SuggestedTest =
            serde_json::from_value(json!({"title": title, "covers": covers, "steps": []})).unwrap();
        let id = store.add_draft("P", &t).unwrap().unwrap();
        store.set_status(id, "approved", None, None).unwrap();
    }
    let r = jira_test_assistant::publisher::publish_with("P", &s, &c, &store, None, None)
        .await
        .unwrap();
    let created = d.created.lock().unwrap();
    let version = |title: &str| {
        let i = created.iter().find(|f| f["summary"] == title).unwrap();
        i["fixVersions"][0]["name"].clone()
    };
    assert_eq!(version("First"), "2.0");
    assert_eq!(version("Second"), Value::Null);
    let r = serde_json::to_value(&r).unwrap();
    let warned: Vec<&Value> = r["created"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| {
            c["warnings"]
                .to_string()
                .contains("no fix version set: P-9 was not found in Jira")
        })
        .collect();
    assert_eq!(warned.len(), 1, "{r}");
}
