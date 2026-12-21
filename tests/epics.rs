//! Epic grouping: stories and missing stories without an epic are put under an existing or a new
//! epic, only when a suggestion is accepted.
use std::sync::Arc;
use std::time::Duration;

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

async fn post(c: &reqwest::Client, url: String, body: Value) -> (u16, Value) {
    let r = c.post(url).json(&body).send().await.unwrap();
    let s = r.status().as_u16();
    (s, r.json().await.unwrap_or(Value::Null))
}

async fn find_gaps(c: &reqwest::Client, base: &str) {
    c.post(format!("{base}/api/projects/SHOP/stories/find"))
        .send()
        .await
        .unwrap();
    for _ in 0..200 {
        let p: Value = c
            .get(format!("{base}/api/projects/SHOP/stories/progress"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["state"] != "running" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn stories_without_an_epic_are_grouped_on_request() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    find_gaps(&c, &base).await;
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/suggest"),
        json!({}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let groups = v["groups"].as_array().unwrap();
    let new = groups
        .iter()
        .find(|g| g["new"] == true)
        .expect("a new epic");
    let old = groups
        .iter()
        .find(|g| g["epic"] == "SHOP-20")
        .expect("the accounts epic");
    // stories that already have an epic are not suggested again
    assert!(groups
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .all(|i| i["key"] != "SHOP-1" && i["key"] != "SHOP-2"));
    assert!(old["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["kind"] == "gap"));

    // accept the new epic without one of its stories, under another name
    let id = new["id"].as_str().unwrap();
    let left_out = new["items"][0]["ref"].as_str().unwrap().to_string();
    let take: Vec<Value> = new["items"].as_array().unwrap()[1..]
        .iter()
        .map(|i| i["ref"].clone())
        .collect();
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/{id}/apply"),
        json!({"items": take, "name": "Shopping cart"}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let g = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["id"] == id)
        .unwrap();
    assert_eq!(g["status"], "applied");
    assert_eq!(g["name"], "Shopping cart");
    let epic = g["epic"].as_str().unwrap().to_string();
    assert!(epic.starts_with("SHOP-"));
    assert!(!g["applied"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r == left_out.as_str()));
    // missing stories now carry the epic they will be created under
    let st: Value = c
        .get(format!("{base}/api/projects/SHOP/stories"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(st["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["epic"] == epic.as_str()));

    // looking for missing stories again keeps the epic of the open ones
    find_gaps(&c, &base).await;
    let st: Value = c
        .get(format!("{base}/api/projects/SHOP/stories"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(st["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["status"] == "open" && x["epic"] == epic.as_str()));

    // a suggestion is applied once; dismiss and reopen the other one
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/{id}/apply"),
        json!({}),
    )
    .await;
    assert_eq!(s, 400);
    let oid = old["id"].as_str().unwrap();
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/{oid}/dismiss"),
        json!({}),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        v["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["id"] == oid)
            .unwrap()["status"],
        "dismissed"
    );
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/{oid}/reopen"),
        json!({}),
    )
    .await;
    assert_eq!(s, 200);
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/nope/dismiss"),
        json!({}),
    )
    .await;
    assert_eq!(s, 404);

    // suggesting again keeps what was applied
    let (_, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/suggest"),
        json!({}),
    )
    .await;
    assert!(v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["id"] == id && g["status"] == "applied"));
}

#[tokio::test]
async fn dry_run_changes_nothing() {
    let base = serve(true).await;
    let c = jira_test_assistant::http::client();
    let (_, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/suggest"),
        json!({}),
    )
    .await;
    let g = &v["groups"][0];
    let id = g["id"].as_str().unwrap();
    let (s, r) = post(
        &c,
        format!("{base}/api/projects/SHOP/epics/{id}/apply"),
        json!({}),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(r["dry_run"], true, "{r}");
    let v: Value = c
        .get(format!("{base}/api/projects/SHOP/epics"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["groups"][0]["status"], "open");
}

#[tokio::test]
async fn jira_writes_of_a_project_do_not_overlap() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let _ = c
        .post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await;
    // wait for the analysis to leave drafts
    let mut drafts: Vec<Value> = vec![];
    for _ in 0..200 {
        drafts = c
            .get(format!("{base}/api/projects/SHOP/drafts"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if drafts.len() >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let ids: Vec<i64> = drafts
        .iter()
        .take(4)
        .map(|d| d["id"].as_i64().unwrap())
        .collect();
    for id in &ids {
        post(&c, format!("{base}/api/drafts/{id}/approve"), json!({})).await;
    }
    // three clicks at once: the tests are created once
    let send = || {
        post(
            &c,
            format!("{base}/api/projects/SHOP/publish"),
            json!({"draft_ids": ids}),
        )
    };
    let (a, b, d) = tokio::join!(send(), send(), send());
    let mut created = 0;
    for (s, v) in [a, b, d] {
        assert!(s == 200 || s == 409, "{s} {v}");
        if s == 409 {
            assert!(v["detail"]
                .as_str()
                .unwrap()
                .contains("Still busy in Jira for SHOP"));
        } else {
            created += v["created"].as_array().unwrap().len();
        }
    }
    assert_eq!(created, 4);
    let dupes: Value = c
        .get(format!("{base}/api/jira-log/duplicates?project=SHOP"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dupes["groups"], json!([]));
}
