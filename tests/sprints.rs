//! The sprint view (stories, their tests and results, bugs) and the story readiness check.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn serve(dry_run: bool) -> String {
    let mut s = Settings::demo();
    s.dry_run = dry_run;
    let app = Arc::new(App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn get(c: &reqwest::Client, url: String) -> (u16, Value) {
    let r = c.get(url).send().await.unwrap();
    let s = r.status().as_u16();
    (s, r.json().await.unwrap_or(Value::Null))
}

async fn post(c: &reqwest::Client, url: String, body: Value) -> (u16, Value) {
    let r = c.post(url).json(&body).send().await.unwrap();
    let s = r.status().as_u16();
    (s, r.json().await.unwrap_or(Value::Null))
}

fn story<'a>(v: &'a Value, key: &str) -> &'a Value {
    v["stories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == key)
        .unwrap_or_else(|| panic!("{key} not in {v}"))
}

#[tokio::test]
async fn a_sprint_from_the_testers_side() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let (s, l) = get(&c, format!("{base}/api/projects/SHOP/sprints")).await;
    assert_eq!(s, 200, "{l}");
    // active first, then upcoming, then the closed ones
    let states: Vec<&str> = l["sprints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["active", "future", "closed"]);
    assert!(l["note"].is_null());

    let (s, v) = get(&c, format!("{base}/api/projects/SHOP/sprints/15")).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["sprint"]["name"], "SHOP Sprint 15");
    assert_eq!(v["sprint"]["days_left"], 8);
    assert_eq!(v["sprint"]["days_total"], 14);
    // the bug is to be re-tested, not a story
    assert_eq!(v["bugs"][0]["key"], "SHOP-5");
    assert!(v["stories"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["key"] != "SHOP-5"));
    // SHOP-2: its tests' last results (SHOP-103 failed in SHOP-401)
    let s2 = story(&v, "SHOP-2");
    assert_eq!(s2["tests"], json!(["SHOP-102", "SHOP-103"]));
    assert_eq!(
        (s2["pass"].as_u64(), s2["fail"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(s2["test_state"], "failing");
    assert_eq!(story(&v, "SHOP-3")["test_state"], "none");
    assert_eq!(v["kpis"]["stories"], 4);
    assert_eq!(v["kpis"]["failing"], 1);
    assert_eq!(v["kpis"]["open_bugs"], 1);

    // the open stories when no sprint is chosen
    let (_, o) = get(&c, format!("{base}/api/projects/SHOP/sprints/open")).await;
    assert!(o["sprint"].is_null());
    assert_eq!(o["open"], true);
    assert!(o["stories"].as_array().unwrap().len() >= 4);
    let (s, _) = get(&c, format!("{base}/api/projects/SHOP/sprints/x1")).await;
    assert_eq!(s, 404);
    // a project without boards says so
    let (_, p) = get(&c, format!("{base}/api/projects/PORTAL/sprints")).await;
    assert_eq!(p["sprints"], json!([]));
    assert!(p["note"].as_str().unwrap().contains("open stories"));
}

#[tokio::test]
async fn readiness_is_checked_once_per_story_text() {
    let base = serve(true).await;
    let c = jira_test_assistant::http::client();
    let (s, r) = post(
        &c,
        format!("{base}/api/projects/SHOP/readiness/SHOP-6"),
        json!({}),
    )
    .await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["cached"], false);
    assert_eq!(r["ai"]["verdict"], "needs_work");
    assert_eq!(r["ai"]["problems"][0]["kind"], "vague");
    assert!(!r["ai"]["problems"][0]["question"]
        .as_str()
        .unwrap()
        .is_empty());
    // unchanged: the saved check; force: asked again
    let (_, r) = post(
        &c,
        format!("{base}/api/projects/SHOP/readiness/SHOP-6"),
        json!({}),
    )
    .await;
    assert_eq!(r["cached"], true);
    let (_, r) = post(
        &c,
        format!("{base}/api/projects/SHOP/readiness/SHOP-6?force=true"),
        json!({}),
    )
    .await;
    assert_eq!(r["cached"], false);
    // the sprint shows the AI's verdict
    let (_, v) = get(&c, format!("{base}/api/projects/SHOP/sprints/15")).await;
    let s6 = story(&v, "SHOP-6");
    assert_eq!(s6["verdict"], "needs_work");
    assert_eq!(s6["ai"]["outdated"], false);
    assert_eq!(v["kpis"]["not_ready"], 1);

    // a sprint can hold another project's stories: they are checked too
    let (s, r) = post(
        &c,
        format!("{base}/api/projects/SHOP/readiness/PORTAL-1"),
        json!({}),
    )
    .await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["key"], "PORTAL-1");
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/readiness/not-a-key"),
        json!({}),
    )
    .await;
    assert_eq!(s, 400);
    // the comment respects dry run
    let (s, r) = post(
        &c,
        format!("{base}/api/projects/SHOP/readiness/SHOP-6/comment"),
        json!({"text": "Questions about SHOP-6 before testing:\n# Should shoe find Shoes?"}),
    )
    .await;
    assert_eq!((s, r["dry_run"].as_bool()), (200, Some(true)));
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/readiness/SHOP-6/comment"),
        json!({"text": "  "}),
    )
    .await;
    assert_eq!(s, 400);
}
