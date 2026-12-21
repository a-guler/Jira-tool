//! The lead's team: members kept in the app, Jira user search, and assigning plans and executions.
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

async fn get(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

async fn put_team(c: &reqwest::Client, base: &str, members: Value) -> reqwest::Response {
    c.put(format!("{base}/api/team"))
        .json(&json!({ "members": members }))
        .send()
        .await
        .unwrap()
}

async fn pin(c: &reqwest::Client, base: &str) {
    c.put(format!("{base}/api/prefs"))
        .json(&json!({"pin": {"key": "SHOP", "name": "Demo Web Shop", "pinned": true}}))
        .send()
        .await
        .unwrap();
}

async fn assign(
    c: &reqwest::Client,
    base: &str,
    project: &str,
    issue: &str,
    id: &str,
    name: &str,
) -> reqwest::Response {
    c.post(format!(
        "{base}/api/projects/{project}/issues/{issue}/assign"
    ))
    .json(&json!({"id": id, "name": name}))
    .send()
    .await
    .unwrap()
}

#[tokio::test]
async fn team_members() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    assert_eq!(get(&c, format!("{base}/api/team")).await, json!([]));

    // names are required; the same person is kept once
    assert_eq!(
        put_team(&c, &base, json!([{"id": "x", "name": ""}]))
            .await
            .status(),
        400
    );
    assert_eq!(
        put_team(&c, &base, json!([{"id": "", "name": "X"}]))
            .await
            .status(),
        400
    );
    let long = "r".repeat(61);
    assert_eq!(
        put_team(&c, &base, json!([{"id": "x", "name": "X", "role": long}]))
            .await
            .status(),
        400
    );
    let r = put_team(
        &c,
        &base,
        json!([
            {"id": "ayse.demir", "name": "Ayşe Demir", "role": "Test engineer"},
            {"id": "zeynep.arslan", "name": "Zeynep Arslan"},
            {"id": "ayse.demir", "name": "Ayşe Demir"}
        ]),
    )
    .await;
    assert_eq!(r.status(), 200);
    let t = get(&c, format!("{base}/api/team")).await;
    assert_eq!(t.as_array().unwrap().len(), 2);
    assert_eq!(t[0]["role"], "Test engineer");

    // Jira user search
    let u = get(&c, format!("{base}/api/jira/users?q=ay")).await;
    assert!(
        u.as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == "ayse.demir"),
        "{u}"
    );
    let r = c
        .get(format!("{base}/api/jira/users?q=a"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn assign_plans_and_executions() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    pin(&c, &base).await;
    let before = get(&c, format!("{base}/api/lead/plans")).await;
    let item = |v: &Value, k: &str| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["key"] == k)
            .cloned()
            .unwrap()
    };
    assert_ne!(item(&before, "SHOP-402")["assignee"], "Zeynep Arslan");

    let r = assign(
        &c,
        &base,
        "SHOP",
        "SHOP-402",
        "zeynep.arslan",
        "Zeynep Arslan",
    )
    .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["dry_run"], false);

    // the plans list is read again and shows the new assignee
    let after = get(&c, format!("{base}/api/lead/plans")).await;
    let i = item(&after, "SHOP-402");
    assert_eq!(i["assignee"], "Zeynep Arslan");
    assert_eq!(i["assignee_id"], "zeynep.arslan");

    // recorded under Jira changes
    let log = get(&c, format!("{base}/api/jira-log")).await;
    assert!(log.to_string().contains("assigned"), "{log}");

    // nobody
    assert_eq!(
        assign(&c, &base, "SHOP", "SHOP-402", "", "").await.status(),
        200
    );
    let after = get(&c, format!("{base}/api/lead/plans")).await;
    assert_eq!(item(&after, "SHOP-402")["assignee"], "");

    // an issue of another project is refused
    let r = assign(
        &c,
        &base,
        "SHOP",
        "PORTAL-1",
        "zeynep.arslan",
        "Zeynep Arslan",
    )
    .await;
    assert!(r.status().is_client_error(), "{}", r.status());
}

#[tokio::test]
async fn assigning_in_dry_run_changes_nothing() {
    let base = serve(true).await;
    let c = jira_test_assistant::http::client();
    pin(&c, &base).await;
    let v: Value = assign(
        &c,
        &base,
        "SHOP",
        "SHOP-402",
        "zeynep.arslan",
        "Zeynep Arslan",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(v["dry_run"], true);
    let p = get(&c, format!("{base}/api/lead/plans")).await;
    let i = p["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == "SHOP-402")
        .unwrap();
    assert_ne!(i["assignee"], "Zeynep Arslan");
}
