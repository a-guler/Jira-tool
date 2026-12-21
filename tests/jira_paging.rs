//! A Data Center search over many issues: the pages after the first are read at the same time,
//! in Jira's own page size, and every issue comes back once, in order.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Query;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::jira::{JiraApi, JiraClient};

/// `total` issues; Jira sends at most 100 a page whatever is asked. Counts the requests and the
/// most that were open at once.
async fn jira(total: usize) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (calls, open, most) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let (c, o, m) = (calls.clone(), open.clone(), most.clone());
    let app = Router::new()
        .route("/rest/api/2/field", get(|| async { Json(json!([])) }))
        .route(
            "/rest/api/2/search",
            get(move |q: Query<BTreeMap<String, String>>| {
                let (c, o, m) = (c.clone(), o.clone(), m.clone());
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    let now = o.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    o.fetch_sub(1, Ordering::SeqCst);
                    let start: usize = q.get("startAt").and_then(|s| s.parse().ok()).unwrap_or(0);
                    let want: usize = q
                        .get("maxResults")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(50);
                    let issues: Vec<Value> = (start..total.min(start + want.min(100)))
                        .map(|n| {
                            json!({"key": format!("P-{}", n + 1), "fields": {
                            "summary": format!("Story {}", n + 1), "issuetype": {"name": "Story"},
                            "status": {"name": "Open", "statusCategory": {"key": "new"}}}})
                        })
                        .collect();
                    Json(json!({"total": total, "startAt": start, "issues": issues}))
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), calls, most)
}

fn client(url: String) -> JiraClient {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = url;
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.severity_field.clear();
    s.acceptance_criteria_field.clear();
    JiraClient::new(&s).unwrap()
}

#[tokio::test]
async fn later_pages_are_read_at_the_same_time() {
    let (url, calls, most) = jira(620).await;
    let found = client(url).search("project = P", 5000).await.unwrap();
    assert_eq!(found.len(), 620);
    let keys: Vec<String> = found.iter().map(|i| i.key.clone()).collect();
    let want: Vec<String> = (1..=620).map(|n| format!("P-{n}")).collect();
    assert_eq!(keys, want, "every issue once, in Jira's order");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        7,
        "pages of Jira's own size (100)"
    );
    assert!(
        most.load(Ordering::SeqCst) > 1,
        "pages after the first in parallel"
    );
}

#[tokio::test]
async fn a_small_search_asks_for_no_more_than_needed() {
    let (url, calls, _) = jira(620).await;
    let found = client(url).search("project = P", 16).await.unwrap();
    assert_eq!(found.len(), 16);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
