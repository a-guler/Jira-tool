//! The setup assistant: Jira is read to suggest settings, and the assistant is remembered as done.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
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

#[tokio::test]
async fn jira_is_read_to_suggest_the_settings() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let t: Value = c
        .post(format!("{base}/api/settings/test-jira"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(t["ok"], true, "{t}");
    assert!(
        t["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["key"] == "SHOP"),
        "{t}"
    );

    let d: Value = c
        .post(format!("{base}/api/settings/discover?project=shop"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["project"], "SHOP");
    assert_eq!(d["test_issue_type"], "Test");
    assert_eq!(d["requirement_types"], json!(["Story", "Bug"]));
    assert_eq!(d["test_link_type"], "Tests");
    assert_eq!(d["ncr_types"], json!(["NCR"]));
    assert_eq!(d["acceptance_criteria_field"], "customfield_10050");
    assert_eq!(d["severity_field"], "Severity");
    assert_eq!(d["xray"], true);
    // only custom fields are offered
    assert!(d["fields"]
        .as_array()
        .unwrap()
        .iter()
        .all(|f| f["id"].as_str().unwrap().starts_with("customfield_")));

    let r = c
        .post(format!("{base}/api/settings/discover?project=%20"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

/// Settings offers what this Jira has.
#[tokio::test]
async fn settings_choose_from_the_lists_of_jira() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let read = |q: &str, form: Value| {
        let r = c.post(format!("{base}/api/settings/jira-lists{q}"));
        async move {
            let r = r.json(&form).send().await.unwrap();
            assert_eq!(r.status(), 200);
            r.json::<Value>().await.unwrap()
        }
    };
    let has = |v: &Value, x: &str| v.as_array().unwrap().iter().any(|t| t == x);
    let v = read("?projects=shop,NOPE", json!({})).await;
    assert_eq!(
        (&v["ok"], &v["problems"]),
        (&json!(true), &json!([])),
        "{v}"
    );
    assert!(has(&v["projects"], "SHOP"), "{v}");
    for t in ["Story", "Bug", "Test", "Test Execution"] {
        assert!(has(&v["types"], t), "{t} in {v}");
        assert!(!has(&v["other_types"], t), "{t} is not offered twice: {v}");
    }
    assert!(has(&v["link_types"], "Tests"), "{v}");
    // custom fields first
    let own: Vec<bool> = v["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["own"] == true)
        .collect();
    assert!(own.len() > 2 && own.windows(2).all(|w| w[0] <= w[1]), "{v}");
    assert!(v["fields"].to_string().contains("Severity"), "{v}");

    // without a project: only what the whole Jira has
    let v = read("", json!({})).await;
    assert_eq!((&v["projects"], &v["types"]), (&json!([]), &json!([])));
    assert!(has(&v["other_types"], "Story"), "{v}");

    // a Jira that does not answer: the reason, and no lists
    let form =
        json!({"demo_mode": false, "jira_base_url": "http://127.0.0.1:9", "jira_api_token": "x"});
    let v = read("?projects=SHOP", form).await;
    assert_eq!(v["ok"], false, "{v}");
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .starts_with("Jira could not be reached at 127.0.0.1:9."),
        "{v}"
    );
}

#[tokio::test]
async fn finishing_or_skipping_the_assistant_is_remembered() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let p: Value = c
        .get(format!("{base}/api/prefs"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["setup"], "");
    for (v, code) in [("skipped", 200), ("done", 200), ("later", 400)] {
        let r = c
            .put(format!("{base}/api/prefs"))
            .json(&json!({ "setup": v }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), code, "{v}");
    }
    let p: Value = c
        .get(format!("{base}/api/prefs"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["setup"], "done");
}
