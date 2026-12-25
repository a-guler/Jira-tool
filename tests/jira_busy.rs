//! Jira says "429 Too Many Requests": the client waits as long as it is asked and tries again.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::jira::{JiraApi, JiraClient};

/// A Jira whose search answers 429 to the first `busy` requests (all of them if `busy` is None).
async fn jira(busy: Option<usize>) -> (String, Arc<AtomicUsize>) {
    jira_asking(busy, "0.2").await
}

/// `wait`: what it says in Retry-After.
async fn jira_asking(busy: Option<usize>, wait: &'static str) -> (String, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let app = Router::new()
        .route("/rest/api/2/field", get(|| async { Json(json!([])) }))
        .route(
            "/rest/api/2/search",
            get(move || {
                let c = c.clone();
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    if busy.is_none_or(|b| n < b) {
                        let mut h = HeaderMap::new();
                        h.insert("retry-after", wait.parse().unwrap());
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            h,
                            Json(json!({"message": "Rate limit exceeded."})),
                        );
                    }
                    let body: Value = json!({"total": 1, "issues": [
                        {"key": "P-1", "fields": {"summary": "Login works", "issuetype": {"name": "Story"},
                                                   "status": {"name": "Open", "statusCategory": {"key": "new"}}}}]});
                    (StatusCode::OK, HeaderMap::new(), Json(body))
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), calls)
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

/// Jira Data Center says "0", but goes on for a while.
#[tokio::test]
async fn waits_longer_each_time_when_asked_to_wait_for_nothing() {
    let (url, calls) = jira_asking(Some(4), "0").await;
    let t = Instant::now();
    assert_eq!(
        client(url).search("project = P", 10).await.unwrap().len(),
        1
    );
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    // 0.1 + 0.2 + 0.4 + 0.8 s
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(1500), "{took:?}");
}

#[tokio::test]
async fn waits_and_retries_after_too_many_requests() {
    let (url, calls) = jira(Some(2)).await;
    let j = client(url);
    let t = Instant::now();
    let found = j.search("project = P", 10).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].key, "P-1");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    // waited as asked: twice 0.2 s
    assert!(
        t.elapsed() >= Duration::from_millis(400),
        "{:?}",
        t.elapsed()
    );
}

#[tokio::test]
async fn gives_up_when_jira_stays_busy() {
    let (url, calls) = jira(None).await;
    let j = client(url);
    let e = j.search("project = P", 10).await.unwrap_err();
    let text = format!("{e:#}");
    assert!(text.contains("429"), "{text}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        jira_test_assistant::polite::MAX_TRIES as usize
    );
}

/// The Portfolio keeps a project's last good test plans when Jira refuses to answer, and says so.
#[tokio::test]
async fn portfolio_keeps_old_data_when_jira_is_limiting() {
    use jira_test_assistant::server::{router, App};
    use jira_test_assistant::store::Store;
    use std::sync::atomic::AtomicBool;

    let limiting = Arc::new(AtomicBool::new(false));
    let lim = limiting.clone();
    let jira = Router::new()
        .route("/rest/api/2/field", get(|| async { Json(json!([])) }))
        .route(
            "/rest/api/2/search",
            get(move || {
                let lim = lim.clone();
                async move {
                    if lim.load(Ordering::SeqCst) {
                        let mut h = HeaderMap::new();
                        h.insert("retry-after", "0".parse().unwrap());
                        return (StatusCode::TOO_MANY_REQUESTS, h, Json(json!({"message": "Rate limit exceeded."})));
                    }
                    let body = json!({"total": 1, "issues": [
                        {"key": "P-9", "fields": {"summary": "Release 1 test plan", "issuetype": {"name": "Test Plan"},
                                                   "status": {"name": "Open", "statusCategory": {"key": "new"}}}}]});
                    (StatusCode::OK, HeaderMap::new(), Json(body))
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, jira).await.unwrap() });

    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = format!("http://{addr}");
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.severity_field.clear();
    s.acceptance_criteria_field.clear();
    let app = Arc::new(App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    let c = jira_test_assistant::http::client();
    c.put(format!("{base}/api/prefs"))
        .json(&json!({"pin": {"key": "P", "name": "Project P", "pinned": true}}))
        .send()
        .await
        .unwrap();

    let plans: Value = c
        .get(format!("{base}/api/lead/plans"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plans["items"][0]["key"], "P-9", "{plans}");
    assert!(plans["stale"].as_array().unwrap().is_empty());

    // Jira starts limiting: the plan is still shown, marked as read earlier
    limiting.store(true, Ordering::SeqCst);
    let plans: Value = c
        .get(format!("{base}/api/lead/plans?fresh=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plans["items"][0]["key"], "P-9", "{plans}");
    assert!(plans["errors"].as_array().unwrap().is_empty());
    let stale = &plans["stale"][0];
    assert_eq!(stale["project"], "P");
    assert!(stale["error"].as_str().unwrap().contains("429"), "{stale}");
    assert!(stale["read_at"].is_string());
}
