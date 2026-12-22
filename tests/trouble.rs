//! What the user reads when Jira does not give what was asked for: words, never its raw answer.
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::settings::jira_start;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

async fn up(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    at
}

type Answer = Arc<Mutex<(u16, &'static str)>>;

/// A Jira that gives the same answer to everything, and the app connected to it.
async fn failing(status: u16, body: &'static str) -> (Answer, String, String) {
    let answer: Answer = Arc::new(Mutex::new((status, body)));
    let a = answer.clone();
    let jira = up(Router::new().fallback(move || {
        let (status, body) = *a.lock().unwrap();
        let kind = match body.starts_with('<') {
            true => "text/html",
            false => "application/json",
        };
        let headers = [(header::CONTENT_TYPE, kind), (header::RETRY_AFTER, "0")];
        let r = (StatusCode::from_u16(status).unwrap(), headers, body);
        async move { r.into_response() }
    }))
    .await;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = up(router(Arc::new(
        App::new(Settings::demo(), store, None).unwrap(),
    )))
    .await;
    let patch = json!({"demo_mode": false, "jira_deployment": "server",
        "jira_base_url": jira, "jira_api_token": "old"});
    let (code, v) = call("PUT", &format!("{app}/api/settings"), patch).await;
    assert_eq!(code, 200, "{v}");
    (answer, app, jira)
}

async fn call(method: &str, url: &str, body: Value) -> (u16, Value) {
    let c = jira_test_assistant::http::client();
    let mut r = c.request(method.parse().unwrap(), url);
    if !body.is_null() {
        r = r.json(&body);
    }
    let r = r.send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or_default())
}

const PAGE: &str =
    "<!DOCTYPE html><html><head><title>Sign in</title></head><body><form>…</form></body></html>";
const JSON_401: &str =
    r#"{"message":"Client must be authenticated to access this resource.","status-code":401}"#;

#[tokio::test]
async fn an_expired_token_is_said_in_words_everywhere() {
    let (answer, app, _) = failing(401, PAGE).await;
    let expired = "Jira did not accept the access token (401). It may have expired: enter a new one in Settings → Jira.";
    for body in [PAGE, JSON_401] {
        *answer.lock().unwrap() = (401, body);
        for path in [
            "/api/projects",
            "/api/projects/SHOP/tracking?fresh=1",
            "/api/projects/SHOP/sprints",
            "/api/projects/SHOP/executions/SHOP-401",
        ] {
            let (code, v) = call("GET", &format!("{app}{path}"), Value::Null).await;
            let said = v["detail"].as_str().unwrap_or_default();
            assert!(said.ends_with(expired), "{path}: {code} {v}");
            // not the page's own sign-in (401), and not a fault of this app (500)
            assert_eq!(code, 502, "{path}");
        }
        let test = format!("{app}/api/settings/test-jira");
        let (_, v) = call("POST", &test, json!({})).await;
        let said = v["message"].as_str().unwrap();
        assert_eq!(v["ok"], false);
        assert!(
            said.starts_with(
                "Jira did not accept the access token (401). Check that it was copied completely"
            ),
            "{said}"
        );
        assert!(
            !said.contains("email") && !said.contains(['<', '{']),
            "{said}"
        );
    }
}

#[tokio::test]
async fn connection_tests_say_what_to_do_and_do_not_wait_long() {
    let (answer, app, jira) = failing(200, PAGE).await;
    let test = |url: String| {
        let app = app.clone();
        async move {
            let at = format!("{app}/api/settings/test-jira");
            let (_, v) = call("POST", &at, json!({ "jira_base_url": url })).await;
            v["message"].as_str().unwrap_or_default().to_string()
        }
    };
    let said = test(jira.clone()).await;
    assert!(
        said.starts_with("This address answers with a web page"),
        "{said}"
    );
    *answer.lock().unwrap() = (404, PAGE);
    let said = test(jira.clone()).await;
    assert!(
        said.starts_with("Jira was not found at this address (404)."),
        "{said}"
    );
    assert!(!said.contains("/v1") && !said.contains("model"), "{said}");
    let started = Instant::now();
    *answer.lock().unwrap() = (503, PAGE);
    let said = test(jira.clone()).await;
    assert!(
        said.starts_with("Jira is not available right now (503)."),
        "{said}"
    );
    assert!(started.elapsed().as_secs() < 5);
    let said = test("http://127.0.0.1:9".into()).await;
    assert!(
        said.starts_with("Jira could not be reached at 127.0.0.1:9."),
        "{said}"
    );
    // the address of a page is enough
    *answer.lock().unwrap() = (200, "[]");
    let said = test(format!("{jira}/browse/SHOP-12")).await;
    assert!(said.starts_with("Connected."), "{said}");
}

#[test]
fn the_address_of_a_page_becomes_the_start_address() {
    for (page, start) in [
        ("https://jira.x.com/browse/ABC-12", "https://jira.x.com"),
        ("jira.x.com/secure/Dashboard.jspa", "https://jira.x.com"),
        (
            "https://jira.x.com/projects/ABC/issues?filter=1",
            "https://jira.x.com",
        ),
        (
            "https://jira.x.com/issues/?jql=project%20%3D%20ABC",
            "https://jira.x.com",
        ),
        (
            "https://jira.x.com/login.jsp?os_destination=%2F",
            "https://jira.x.com",
        ),
        (
            "https://jira.x.com:8443/?x=1#top",
            "https://jira.x.com:8443",
        ),
        // a path of Jira's own stays, also one named like a page
        ("https://x.com/jira/browse/ABC-1", "https://x.com/jira"),
        ("https://x.com/issues", "https://x.com/issues"),
        ("https://x.com/projects/", "https://x.com/projects"),
        ("https://x.com/browser", "https://x.com/browser"),
        (
            "https://me.atlassian.net/jira/software/projects/ABC/boards/1",
            "https://me.atlassian.net",
        ),
        ("http://localhost:8080/", "http://localhost:8080"),
        ("", ""),
    ] {
        assert_eq!(jira_start(page), start, "{page}");
    }
}
