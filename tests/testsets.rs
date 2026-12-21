//! Test sets: reading sets and members, grouping suggestions, and changing sets.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::JiraApi;
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

fn analyzer() -> (Analyzer, Arc<DemoJira>) {
    let jira = Arc::new(DemoJira::default());
    let a = Analyzer {
        s: Settings::demo(),
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    (a, jira)
}

fn find<'a>(v: &'a Value, kind: &str, name_or_set: &str) -> Option<&'a Value> {
    v["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == kind && (s["name"] == name_or_set || s["set"] == name_or_set))
}

#[tokio::test]
async fn sets_and_members_are_read() {
    let (a, _) = analyzer();
    let v = a.test_sets_view("SHOP").await.unwrap();
    assert_eq!(v["set_type"], "Test Set");
    assert_eq!(v["mode"], "links");
    assert_eq!(v["sets"][0]["key"], "SHOP-300");
    let members: Vec<&str> = v["sets"][0]["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(members, ["SHOP-101", "SHOP-102", "SHOP-104"]);
    assert_eq!(v["tests"][0]["key"], "SHOP-101", "sorted by key");
    assert_eq!(v["tests_in_no_set"], 6);
}

#[tokio::test]
async fn grouping_suggestions() {
    let (a, _) = analyzer();
    let g = a
        .suggest_test_sets("SHOP", &Tracker::new("SHOP"))
        .await
        .unwrap();
    // the logout test fits the account set
    let add = find(&g, "add", "SHOP-300").expect("add suggestion");
    assert_eq!(add["tests"], json!(["SHOP-103"]));
    // the search test does not belong in it
    let rm = find(&g, "remove", "SHOP-300").expect("remove suggestion");
    assert_eq!(rm["tests"], json!(["SHOP-104"]));
    assert!(rm["reasons"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("search"));
    // search tests as a new set
    let new = find(&g, "new_set", "Product search").expect("new set");
    assert_eq!(new["tests"], json!(["SHOP-104", "SHOP-105"]));
    // the high-priority tests are all in SHOP-300 already: no smoke set
    assert!(find(&g, "new_set", "Smoke tests").is_none());
    assert!(g["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["status"] == "open"));

    // a dismissed suggestion stays dismissed when suggesting again (answer from the cache)
    let id = new["id"].as_str().unwrap().to_string();
    assert!(a.set_test_set_suggestion("SHOP", &id, "dismissed").unwrap());
    let t = Tracker::new("SHOP");
    let g2 = a.suggest_test_sets("SHOP", &t).await.unwrap();
    assert_eq!(
        find(&g2, "new_set", "Product search").unwrap()["status"],
        "dismissed"
    );
    assert_eq!(
        t.snapshot().reused,
        5,
        "every component's grouping came from the cache"
    );
    assert_eq!(
        a.test_set_suggestions("SHOP").unwrap().unwrap()["suggestions"],
        g2["suggestions"]
    );
}

#[tokio::test]
async fn sets_are_created_and_changed() {
    let (a, jira) = analyzer();
    let key = a
        .create_test_set(
            "SHOP",
            "Product search",
            "Finding products",
            &["SHOP-104".into(), "SHOP-105".into()],
        )
        .await
        .unwrap();
    assert_eq!(
        jira.test_set_tests(&key).await.unwrap(),
        None,
        "demo uses links"
    );
    jira.change_test_set("SHOP-300", &["SHOP-103".into()], &["SHOP-104".into()])
        .await
        .unwrap();
    let v = a.test_sets_view("SHOP").await.unwrap();
    let sets = v["sets"].as_array().unwrap();
    let keys = |k: &str| -> Vec<String> {
        sets.iter().find(|s| s["key"] == k).unwrap()["tests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["key"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(keys(&key), ["SHOP-104", "SHOP-105"]);
    assert_eq!(keys("SHOP-300"), ["SHOP-101", "SHOP-102", "SHOP-103"]);
    assert_eq!(v["tests_in_no_set"], 4);
}

#[tokio::test]
async fn endpoints() {
    let mut s = Settings::demo();
    s.dry_run = false;
    let app = Arc::new(App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    let c = jira_test_assistant::http::client();
    let get = |p: String| c.get(format!("{base}{p}")).send();
    let post = |p: &str, b: Value| c.post(format!("{base}{p}")).json(&b).send();

    let none: Value = get("/api/projects/SHOP/testsets/suggestions".into())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(none.is_null());
    let r = post("/api/projects/SHOP/testsets/suggest", json!({}))
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let mut state = Value::Null;
    for _ in 0..100 {
        state = get("/api/projects/SHOP/testsets/progress".into())
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if state["state"] != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(state["state"], "done", "{state}");
    let g: Value = get("/api/projects/SHOP/testsets/suggestions".into())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rm = find(&g, "remove", "SHOP-300").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let new = find(&g, "new_set", "Product search").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // apply: take SHOP-104 out of SHOP-300, create the search set
    let r = post(
        "/api/projects/SHOP/testsets/SHOP-300/tests",
        json!({"remove": ["shop-104"], "suggestion": rm}),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 200);
    let r: Value = post(
        "/api/projects/SHOP/testsets",
        json!({"name": "Search", "tests": ["SHOP-104", "SHOP-105"], "suggestion": new}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert!(r["key"].as_str().unwrap().starts_with("SHOP-"), "{r}");
    let g: Value = get("/api/projects/SHOP/testsets/suggestions".into())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(find(&g, "remove", "SHOP-300").unwrap()["status"], "applied");
    assert_eq!(
        find(&g, "new_set", "Product search").unwrap()["status"],
        "applied"
    );
    let v: Value = get("/api/projects/SHOP/testsets".into())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["sets"].as_array().unwrap().len(), 2);
    assert_eq!(
        v["tests_in_no_set"], 5,
        "SHOP-103, SHOP-106 and the wishlist and order email tests"
    );

    // dismiss / reopen; bad input
    let id = find(&g, "add", "SHOP-300").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        post(
            &format!("/api/projects/SHOP/testsets/suggestions/{id}/dismiss"),
            json!({})
        )
        .await
        .unwrap()
        .status(),
        200
    );
    assert_eq!(
        post(
            "/api/projects/SHOP/testsets/suggestions/s99/dismiss",
            json!({})
        )
        .await
        .unwrap()
        .status(),
        404
    );
    assert_eq!(
        post(
            "/api/projects/SHOP/testsets/SHOP-300/tests",
            json!({"add": ["OTHER-1"]})
        )
        .await
        .unwrap()
        .status(),
        400
    );
    assert_eq!(
        post("/api/projects/SHOP/testsets/SHOP-300/tests", json!({}))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        post("/api/projects/SHOP/testsets", json!({"name": " "}))
            .await
            .unwrap()
            .status(),
        400
    );
}
