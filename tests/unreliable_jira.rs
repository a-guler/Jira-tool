//! Jira or Xray fails for a moment: nothing is hidden, remembered wrongly or created twice.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::audit::Audited;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::demo::DemoAi;
use jira_test_assistant::jira::{JiraApi, JiraClient};
use jira_test_assistant::jira_cache::Cached;
use jira_test_assistant::models::TestStep;
use jira_test_assistant::publisher::publish;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

async fn up(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{a}")
}

fn settings(url: &str) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = url.into();
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.severity_field = "Severity".into();
    s.test_steps_mode = "auto".into();
    s.test_set_mode = "auto".into();
    s
}

/// `ok` when Jira is up, else the error status.
fn or(down: &AtomicBool, status: StatusCode, ok: Value) -> axum::response::Response {
    if down.load(SeqCst) {
        status.into_response()
    } else {
        Json(ok).into_response()
    }
}

/// Xray answers this address when it is installed.
const XRAY: &str = "/rest/raven/1.0/api/settings/teststatuses";

#[tokio::test]
async fn a_failed_field_list_is_an_error_and_read_again() {
    let down = Arc::new(AtomicBool::new(true));
    let d = down.clone();
    let url = up(Router::new()
        .route(
            "/rest/api/2/field",
            get(move || {
                let r = or(
                    &d,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!([{"id":"customfield_1","name":"Severity"},{"id":"customfield_2","name":"Epic Link"}]),
                );
                async move { r }
            }),
        )
        .route(
            "/rest/api/2/search",
            get(|| async {
                Json(json!({"total":1,"issues":[{"key":"P-1","fields":{
                    "summary":"x","issuetype":{"name":"NCR"},"status":{"name":"Open"},
                    "customfield_1":{"value":"1"},"customfield_2":"P-99"}}]}))
            }),
        ))
    .await;
    let c = Cached::wrap(Arc::new(JiraClient::new(&settings(&url)).unwrap()));
    // not a list without severity and epic: the reader sees that Jira failed
    assert!(c.search("project = P", 10).await.is_err());
    down.store(false, SeqCst);
    let i = c.search("project = P", 10).await.unwrap().remove(0);
    assert_eq!((i.severity.as_str(), i.parent.as_str()), ("1", "P-99"));
}

#[tokio::test]
async fn one_unreadable_execution_does_not_hide_the_others() {
    let url = up(Router::new()
        .route(XRAY, get(|| async { Json(json!([])) }))
        .route(
            "/rest/raven/1.0/api/testexec/{k}/test",
            get(|Path(k): Path<String>| async move {
                match k.as_str() {
                    "P-404" => StatusCode::NOT_FOUND.into_response(),
                    "P-500" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    "P-401" => StatusCode::UNAUTHORIZED.into_response(),
                    _ => Json(json!([{"key":"P-1","status":"PASS"}])).into_response(),
                }
            }),
        ))
    .await;
    let c = JiraClient::new(&settings(&url)).unwrap();
    for k in ["P-404", "P-500", "P-401"] {
        assert!(c.execution_runs(k).await.is_err(), "{k}");
        assert_eq!(c.execution_runs("P-10").await.unwrap().unwrap().len(), 1);
    }
    // a Jira without Xray: no results, and no error
    let c = JiraClient::new(&settings(&up(Router::new()).await)).unwrap();
    assert!(c.execution_runs("P-10").await.unwrap().is_none());
}

#[tokio::test]
async fn large_executions_are_read_in_pages() {
    let url = up(Router::new()
        .route(XRAY, get(|| async { Json(json!([])) }))
        .route(
            "/rest/raven/1.0/api/testexec/{k}/test",
            get(
                |Path(k): Path<String>, q: Query<HashMap<String, String>>| async move {
                    let n = |k: &str, d: usize| q.get(k).map_or(d, |v| v.parse().unwrap());
                    // this Xray sends 100 at most; P-2's ignores the paging
                    let (page, size) = (n("page", 1), n("limit", 100).min(100));
                    let all: Vec<Value> = (0..230)
                        .map(|i| json!({"key": format!("P-{i}"), "status": "PASS"}))
                        .collect();
                    Json(if k == "P-2" {
                        all
                    } else {
                        all.into_iter().skip((page - 1) * size).take(size).collect()
                    })
                },
            ),
        ))
    .await;
    let c = JiraClient::new(&settings(&url)).unwrap();
    for k in ["P-1", "P-2"] {
        let runs = c.execution_runs(k).await.unwrap().unwrap();
        let keys: std::collections::HashSet<_> = runs.iter().map(|r| &r.test).collect();
        assert_eq!((runs.len(), keys.len()), (230, 230), "{k}");
    }
}

#[tokio::test]
async fn a_short_xray_failure_is_not_taken_for_no_xray() {
    let down = Arc::new(AtomicBool::new(true));
    let (d1, d2, d3) = (down.clone(), down.clone(), down.clone());
    let (links, sets) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (l2, s2) = (links.clone(), sets.clone());
    let bad = StatusCode::BAD_GATEWAY;
    let url = up(Router::new()
        .route(
            XRAY,
            get(move || {
                let r = or(&d1, bad, json!([]));
                async move { r }
            }),
        )
        .route(
            "/rest/raven/1.0/api/test/{k}/step",
            get(move || {
                let r = or(&d2, bad, json!([]));
                async move { r }
            })
            .put(|| async { Json(json!({})) }),
        )
        .route(
            "/rest/raven/1.0/api/testset/{k}/test",
            get(move || {
                let r = or(&d3, bad, json!([]));
                async move { r }
            })
            .post(move || {
                s2.fetch_add(1, SeqCst);
                async { Json(json!({})) }
            }),
        )
        .route(
            "/rest/api/2/issueLink",
            post(move || {
                l2.fetch_add(1, SeqCst);
                async { StatusCode::CREATED }
            }),
        )
        .route(
            "/rest/api/2/issue/{k}",
            get(|| async { Json(json!({"id":"1"})) }),
        )
        .route(
            "/rest/zapi/latest/teststep/{k}",
            get(|| async { StatusCode::NOT_FOUND }),
        ))
    .await;
    let c = JiraClient::new(&settings(&url)).unwrap();
    let steps = vec![TestStep {
        action: "a".into(),
        data: String::new(),
        expected: "b".into(),
    }];
    // said, not silently written to the description or as links
    assert!(c.add_test_steps("P-1", &steps).await.is_err());
    assert!(c.test_set_tests("P-5").await.is_err());
    assert!(c
        .change_test_set("P-5", &["P-2".into()], &[])
        .await
        .is_err());
    assert_eq!(links.load(SeqCst), 0);
    down.store(false, SeqCst);
    assert_eq!(c.add_test_steps("P-2", &steps).await.unwrap(), Some("xray"));
    c.change_test_set("P-5", &["P-2".into()], &[])
        .await
        .unwrap();
    assert_eq!((sets.load(SeqCst), links.load(SeqCst)), (1, 0));
}

/// A Jira that creates issues but loses the answer to the first request. `visible`: its search
/// shows the issue. Returns the address and the issues.
async fn forgetful(visible: Arc<AtomicBool>) -> (String, Arc<Mutex<Vec<String>>>) {
    let made = Arc::new(Mutex::new(Vec::<String>::new()));
    let (m, m2) = (made.clone(), made.clone());
    let url = up(Router::new()
        .route("/rest/api/2/field", get(|| async { Json(json!([])) }))
        .route(
            "/rest/api/2/issue",
            post(move |Json(b): Json<Value>| {
                let n = {
                    let mut m = m.lock().unwrap();
                    m.push(b["fields"]["summary"].as_str().unwrap().to_string());
                    m.len()
                };
                async move {
                    if n == 1 {
                        panic!("connection drops after Jira created the issue");
                    }
                    (StatusCode::CREATED, Json(json!({"key": format!("P-{n}")})))
                }
            }),
        )
        .route(
            "/rest/api/2/search",
            get(move || {
                let made = if visible.load(SeqCst) {
                    m2.lock().unwrap().clone()
                } else {
                    vec![]
                };
                let issues: Vec<Value> = made
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        json!({"key": format!("P-{}", i + 1), "fields": {"summary": s,
                        "issuetype":{"name":"Test"},"status":{"name":"Open"}}})
                    })
                    .collect();
                async move { Json(json!({"total": issues.len(), "issues": issues})) }
            }),
        ))
    .await;
    (url, made)
}

async fn publish_login(visible: bool) -> (Vec<String>, Vec<Option<String>>, String) {
    let shown = Arc::new(AtomicBool::new(visible));
    let (url, made) = forgetful(shown.clone()).await;
    let mut s = settings(&url);
    s.test_steps_mode = "description".into();
    s.test_preconditions = "description".into();
    s.test_fix_version = String::new();
    s.dry_run = false;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let jira = Audited::wrap(
        Cached::wrap(Arc::new(JiraClient::new(&s).unwrap())),
        store.clone(),
    );
    let t = serde_json::from_value(json!({"title":"Login works","covers":"P-9","steps":[]}));
    let id = store.add_draft("P", &t.unwrap()).unwrap().unwrap();
    let mut keys = vec![];
    let mut error = String::new();
    for _ in 0..2 {
        if store.get_draft(id).unwrap().unwrap().status == "published" {
            break;
        }
        store.set_status(id, "approved", None, None).unwrap();
        let r = publish("P", &s, jira.as_ref(), &store, None).await.unwrap();
        keys.extend(r.created.into_iter().map(|c| c.jira_key));
        error.extend(r.failed.into_iter().map(|f| f.error));
        // Jira's search shows it a little later
        shown.store(true, SeqCst);
    }
    let made = made.lock().unwrap().clone();
    (made, keys, error)
}

#[tokio::test]
async fn an_issue_whose_answer_was_lost_is_found_again() {
    // Jira created the test, but the answer did not arrive: the app finds it
    let (made, keys, error) = publish_login(true).await;
    assert_eq!(made, ["Login works"]);
    assert_eq!(keys, [Some("P-1".to_string())]);
    assert_eq!(error, "");
    // not found at once: the next try looks first, instead of creating a second one
    let (made, keys, error) = publish_login(false).await;
    assert_eq!(made, ["Login works"]);
    assert_eq!(keys, [Some("P-1".to_string())]);
    assert!(error.contains("did not confirm"), "{error}");
}

/// Release 1.0 with one story, one test and two executions: the older one passed, the newer
/// one failed (or cannot be read).
async fn release(newest_readable: bool) -> Value {
    let is = |key: &str, ty: &str, created: &str, cat: &str, links: Value| {
        json!({"key":key,"fields":{"summary":key,"issuetype":{"name":ty},"created":created,
        "status":{"name":cat,"statusCategory":{"key":cat}},"fixVersions":[{"name":"1.0"}],"issuelinks":links}})
    };
    let t = json!([{"id":"1","type":{"name":"Tests"},"inwardIssue":{"key":"P-5","fields":{
        "summary":"P-5","issuetype":{"name":"Test"},"status":{"name":"Open"}}}}]);
    let all = [
        is(
            "P-1",
            "Story",
            "2026-12-01T10:00:00.000+0000",
            "done",
            t.clone(),
        ),
        is(
            "P-10",
            "Test Execution",
            "2026-12-05T10:00:00.000+0000",
            "done",
            t.clone(),
        ),
        is(
            "P-20",
            "Test Execution",
            "2026-12-20T10:00:00.000+0000",
            "done",
            t.clone(),
        ),
        is(
            "P-5",
            "Test",
            "2026-12-01T10:00:00.000+0000",
            "new",
            json!([]),
        ),
    ];
    let url = up(Router::new()
        .route(XRAY, get(|| async { Json(json!([])) }))
        .route("/rest/api/2/field", get(|| async { Json(json!([])) }))
        .route(
            "/rest/api/2/project/{k}",
            get(|| async {
                Json(json!({"issueTypes":[{"name":"Story"},{"name":"Test"},{"name":"Test Execution"},{"name":"Bug"}]}))
            }),
        )
        .route(
            "/rest/api/2/project/{k}/versions",
            get(|| async { Json(json!([{"name":"1.0","released":false,"releaseDate":"2026-12-28"}])) }),
        )
        .route(
            "/rest/api/2/search",
            get(move |q: Query<HashMap<String, String>>| {
                let j = q.get("jql").cloned().unwrap_or_default();
                let words = j.replace(['(', ')', ','], " ");
                let v: Vec<Value> = all
                    .iter()
                    .filter(|i| {
                        if j.starts_with("key in") {
                            words.split_whitespace().any(|k| i["key"] == k)
                        } else {
                            i["key"] != "P-5"
                        }
                    })
                    .cloned()
                    .collect();
                async move { Json(json!({"total": v.len(), "issues": v})) }
            }),
        )
        .route(
            "/rest/raven/1.0/api/testexec/{k}/test",
            get(move |Path(k): Path<String>| async move {
                match (k.as_str(), newest_readable) {
                    ("P-20", true) => Json(json!([{"key":"P-5","status":"FAIL"}])).into_response(),
                    ("P-20", false) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    _ => Json(json!([{"key":"P-5","status":"PASS"}])).into_response(),
                }
            }),
        ))
    .await;
    let s = settings(&url);
    let a = Analyzer {
        jira: Arc::new(JiraClient::new(&s).unwrap()),
        s,
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    let today = jira_test_assistant::dates::day("2026-12-21").unwrap();
    a.signoff_report("P", "1.0", today).await.unwrap().unwrap()
}

#[tokio::test]
async fn sign_off_never_says_go_on_results_it_could_not_read() {
    let r = release(true).await;
    assert_eq!(
        (&r["suggested"], &r["tests"]["failed"]),
        (&json!("no_go"), &json!(1))
    );
    let r = release(false).await;
    assert_eq!(r["suggested"], "no_go", "{r:#}");
    let unread: Vec<&Value> = r["executions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["unread"] == true)
        .map(|e| &e["key"])
        .collect();
    assert_eq!(unread, [&json!("P-20")]);
    assert!(r["notes"].to_string().contains("P-20"), "{}", r["notes"]);
}
