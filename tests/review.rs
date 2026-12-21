//! Field review: suggestions for component, priority, severity, labels and test links.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::routing::{get, put};
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::analyzer::language_rule;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::jira::{FieldChange, JiraApi, JiraClient};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn serve() -> String {
    let app = Arc::new(
        App::new(
            Settings::demo(),
            Arc::new(Store::open(":memory:").unwrap()),
            None,
        )
        .unwrap(),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn run_review(c: &reqwest::Client, base: &str) -> Value {
    let r = c
        .post(format!("{base}/api/projects/SHOP/review"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    for _ in 0..100 {
        let p: Value = c
            .get(format!("{base}/api/projects/SHOP/review/progress"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["state"] != "running" {
            assert_eq!(p["state"], "done", "{p}");
            return p;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("review did not finish");
}

async fn open(c: &reqwest::Client, base: &str) -> Vec<Value> {
    c.get(format!("{base}/api/projects/SHOP/suggestions?status=open"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

fn find<'a>(s: &'a [Value], key: &str, field: &str) -> Option<&'a Value> {
    s.iter()
        .find(|x| x["issue_key"] == key && x["field"] == field)
}

#[tokio::test]
async fn review_apply_and_dismiss() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let p = run_review(&c, &base).await;
    assert!(p["note"].as_str().unwrap().starts_with("Checked"), "{p}");
    let s = open(&c, &base).await;
    // the NCR: component, severity and priority
    assert_eq!(
        find(&s, "SHOP-7", "component").unwrap()["suggested"],
        "Checkout"
    );
    assert_eq!(
        find(&s, "SHOP-7", "severity").unwrap()["suggested"],
        "Major"
    );
    let prio = find(&s, "SHOP-7", "priority").unwrap().clone();
    assert_eq!(
        (prio["current"].as_str(), prio["suggested"].as_str()),
        (Some("Low"), Some("High"))
    );
    // a mislabelled test, a test without component, an unlinked test
    assert_eq!(
        find(&s, "SHOP-102", "labels").unwrap()["suggested"],
        "regression"
    );
    assert_eq!(
        find(&s, "SHOP-104", "component").unwrap()["suggested"],
        "Catalogue"
    );
    assert_eq!(find(&s, "SHOP-106", "link").unwrap()["suggested"], "SHOP-4");
    assert!(find(&s, "SHOP-105", "link").is_none(), "already linked");

    // apply the priority, dismiss the label fix, apply the link in bulk
    let r: Value = c
        .post(format!("{base}/api/suggestions/{}/apply", prio["id"]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["status"], "applied", "{r}");
    let lab = find(&s, "SHOP-102", "labels").unwrap()["id"].clone();
    c.post(format!("{base}/api/suggestions/{lab}/dismiss"))
        .send()
        .await
        .unwrap();
    let link = find(&s, "SHOP-106", "link").unwrap()["id"].clone();
    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/suggestions/apply"))
        .json(&json!({"ids": [link]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["applied"], 1, "{r}");

    // run again: applied changes are in Jira, dismissed ones are not offered again
    run_review(&c, &base).await;
    let s = open(&c, &base).await;
    assert!(find(&s, "SHOP-7", "priority").is_none());
    assert!(find(&s, "SHOP-102", "labels").is_none());
    assert!(find(&s, "SHOP-106", "link").is_none());
    assert!(find(&s, "SHOP-7", "component").is_some(), "still open");
    let all: Value = c
        .get(format!("{base}/api/projects/SHOP/suggestions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(all
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["status"] == "dismissed"));
}

#[test]
fn output_language() {
    assert_eq!(language_rule(""), "");
    assert_eq!(language_rule("English"), "");
    assert!(language_rule("Türkçe").contains("in Türkçe"));
}

#[tokio::test]
async fn severity_by_name_and_field_updates() {
    let puts: Arc<Mutex<Vec<Value>>> = Arc::default();
    let p2 = puts.clone();
    let app = Router::new()
        .route(
            "/rest/api/2/field",
            get(|| async { Json(json!([{"id": "customfield_10070", "name": "Severity"}])) }),
        )
        .route(
            "/rest/api/2/issue/{key}",
            put(move |Json(b): Json<Value>| {
                let p = p2.clone();
                async move {
                    p.lock().unwrap().push(b.clone());
                    // a text field: the {"value": …} form is refused
                    if b["fields"]["customfield_10070"].is_object() {
                        (axum::http::StatusCode::BAD_REQUEST, "not a select")
                    } else {
                        (axum::http::StatusCode::NO_CONTENT, "")
                    }
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = format!("http://{addr}");
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.severity_field = "severity".into();
    let j = JiraClient::new(&s).unwrap();
    j.set_field("P-1", &FieldChange::Severity("Major".into()))
        .await
        .unwrap();
    j.set_field("P-1", &FieldChange::Components(vec!["Cart".into()]))
        .await
        .unwrap();
    let p = puts.lock().unwrap();
    assert_eq!(p[0]["fields"]["customfield_10070"]["value"], "Major");
    assert_eq!(p[1]["fields"]["customfield_10070"], "Major");
    assert_eq!(p[2]["fields"]["components"][0]["name"], "Cart");
}
