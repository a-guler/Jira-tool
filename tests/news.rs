//! The personal dashboard: what others changed, what comes next, and marking it as done.
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::jira::{JiraApi, JiraClient};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The app on a port of its own.
async fn app() -> String {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(Settings::demo(), store, None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn call(app: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let r = jira_test_assistant::http::client()
        .request(method.parse().unwrap(), format!("{app}{path}"))
        .header("origin", app)
        .json(&body)
        .send()
        .await
        .unwrap();
    (r.status(), r.json().await.unwrap_or(Value::Null))
}

async fn news(app: &str, q: &str) -> Value {
    let (s, v) = call(app, "GET", &format!("/api/news{q}"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v
}

fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == key)
}

async fn pin(app: &str, key: &str) {
    let b = json!({"pin": {"key": key, "name": key, "pinned": true}});
    assert_eq!(call(app, "PUT", "/api/prefs", b).await.0, StatusCode::OK);
}

#[tokio::test]
async fn news_of_my_projects_with_the_next_step() {
    let app = app().await;
    assert_eq!(
        news(&app, "").await["items"],
        json!([]),
        "no project chosen yet"
    );
    pin(&app, "SHOP").await;
    pin(&app, "PORTAL").await;
    let v = news(&app, "").await;
    assert_eq!(v["me"], "Demo Tester");
    assert_eq!(v["problems"], json!([]));
    let act = |k: &str| find(&v, k).unwrap()["acts"][0]["act"].clone();
    assert_eq!(act("SHOP-9"), "open", "somebody asks me something");
    assert_eq!(act("SHOP-10"), "verify");
    assert_eq!(act("SHOP-3"), "analyse");
    assert_eq!(act("PORTAL-3"), "analyse");
    assert_eq!(act("SHOP-20"), "stories");
    assert_eq!(v["items"][0]["key"], "SHOP-9", "what is urgent comes first");
    assert_eq!(find(&v, "PORTAL-3").unwrap()["project"], "PORTAL");
    // mine, with the severity and what kind of issue it is
    let mine = v["mine"].as_array().unwrap().iter();
    let mine: Vec<(&Value, &Value)> = mine.map(|i| (&i["key"], &i["kind"])).collect();
    assert!(mine.contains(&(&json!("SHOP-9"), &json!("ncr"))));
    assert!(mine.contains(&(&json!("SHOP-402"), &json!("execution"))));
    // a shorter look back
    let day = news(&app, "?days=2").await;
    assert!(find(&day, "SHOP-20").is_none());
    assert_eq!(news(&app, "?days=9999").await["days"], 30);
}

#[tokio::test]
async fn done_and_back_again() {
    let app = app().await;
    pin(&app, "SHOP").await;
    let v = news(&app, "").await;
    let at = find(&v, "SHOP-3").unwrap()["at"].clone();
    let (s, _) = call(
        &app,
        "POST",
        "/api/news/done",
        json!({"marks": {"SHOP-3": at}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let v = news(&app, "").await;
    assert!(find(&v, "SHOP-3").is_none() && find(&v, "SHOP-9").is_some());
    // done up to a time before the last change: it is there
    let early = json!({"marks": {"SHOP-3": "2026-01-01T00:00:00Z"}});
    call(&app, "POST", "/api/news/done", early).await;
    assert!(find(&news(&app, "").await, "SHOP-3").is_some());
    call(
        &app,
        "POST",
        "/api/news/done",
        json!({"marks": {"SHOP-3": at}}),
    )
    .await;
    call(
        &app,
        "POST",
        "/api/news/done",
        json!({"marks": {"SHOP-3": ""}}),
    )
    .await;
    assert!(find(&news(&app, "").await, "SHOP-3").is_some());
    let (s, _) = call(
        &app,
        "POST",
        "/api/news/done",
        json!({"marks": {"SHOP-3": "soon"}}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

/// Jira Data Center: the history and the comments come with the search.
#[tokio::test]
async fn the_history_is_read_from_jira() {
    use axum::extract::Query;
    use axum::routing::get;
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = asked.clone();
    let search = move |Query(q): Query<std::collections::HashMap<String, String>>| {
        seen.lock()
            .unwrap()
            .push(format!("{:?} {}", q.get("expand"), q["fields"]));
        async {
            axum::Json(json!({"total": 1, "issues": [{
                "key": "P-1",
                "fields": {
                    "summary": "Login", "issuetype": {"name": "Story"}, "status": {"name": "Open"},
                    "creator": {"name": "ali", "displayName": "Ali"},
                    "comment": {"comments": [{"author": {"name": "eda", "displayName": "Eda"},
                        "body": "[~me] look", "created": "2026-12-20T10:00:00.000+0300"}]}},
                "changelog": {"histories": [{"author": {"name": "ali", "displayName": "Ali"},
                    "created": "2026-12-19T10:00:00.000+0300", "items": [
                        {"field": "Önem Derecesi", "fromString": "2", "toString": "1"},
                        {"field": "assignee", "to": "me", "fromString": null, "toString": "Me"}]}]}
            }]}))
        }
    };
    let fields = || async {
        axum::Json(
            json!([{"id": "customfield_7", "name": "Önem Derecesi", "schema": {"type": "string"}}]),
        )
    };
    let r = axum::Router::new()
        .route("/rest/api/2/search", get(search))
        .route("/rest/api/2/field", get(fields));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut s = Settings::demo();
    s.jira_base_url = format!("http://{}", l.local_addr().unwrap());
    s.jira_deployment = JiraDeployment::Server;
    s.severity_field = "customfield_7".into();
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    let c = JiraClient::new(&s).unwrap();
    let n = c.news("project = P", 50).await.unwrap().remove(0);
    assert_eq!((n.creator.as_str(), n.creator_id.as_str()), ("Ali", "ali"));
    assert_eq!(n.edits[0].field, "severity");
    assert_eq!(
        (n.edits[0].from.as_str(), n.edits[0].to.as_str()),
        ("2", "1")
    );
    assert_eq!(
        (n.edits[1].from.as_str(), n.edits[1].to_id.as_str()),
        ("", "me")
    );
    assert_eq!(n.comments[0].by, "Eda");
    c.search("project = P", 50).await.unwrap();
    let asked = asked.lock().unwrap().clone();
    assert!(asked[0].starts_with("Some(\"changelog\")") && asked[0].contains("comment"));
    // other searches stay small
    assert!(asked[1].starts_with("None") && !asked[1].contains("comment"));
}
