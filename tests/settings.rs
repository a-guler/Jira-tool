use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::settings::SettingsPatch;
use jira_test_assistant::store::Store;

fn unconfigured() -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url.clear();
    s.jira_api_token.clear();
    s.ai_base_url.clear();
    s.ai_api_key.clear();
    s
}

async fn serve(s: Settings, store: Arc<Store>, admin: Option<&str>) -> String {
    let app = router(Arc::new(
        App::new(s, store, admin.map(String::from)).unwrap(),
    ));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

#[test]
fn patch_validation_and_secrets() {
    let mut s = unconfigured();
    let p: SettingsPatch = serde_json::from_value(json!({
        "jira_base_url": "https://acme.atlassian.net/", "jira_api_token": "tok", "ai_max_tokens": 0
    }))
    .unwrap();
    p.apply(&mut s).unwrap();
    assert_eq!(s.jira_base_url, "https://acme.atlassian.net"); // trailing slash trimmed
    assert_eq!(s.ai_max_tokens, None);

    // empty secret = keep; `clear` removes
    let keep: SettingsPatch = serde_json::from_value(json!({"jira_api_token": ""})).unwrap();
    let merged = p.clone().merge(keep);
    assert_eq!(merged.jira_api_token.as_deref(), Some("tok"));
    let cleared =
        merged.merge(serde_json::from_value(json!({"clear": ["jira_api_token"]})).unwrap());
    let mut s2 = unconfigured();
    cleared.apply(&mut s2).unwrap();
    assert_eq!(s2.jira_api_token, "");

    for bad in [
        json!({"jira_base_url": "ftp://acme.atlassian.net"}),
        json!({"coverage_weak_below": 90, "coverage_good_from": 50}),
        json!({"ai_batch_size": 0}),
        json!({"jira_deployment": "cluod"}),
    ] {
        let p: SettingsPatch = serde_json::from_value(bad.clone()).unwrap();
        assert!(
            p.apply(&mut unconfigured()).is_err(),
            "{bad} should be rejected"
        );
    }
    // an address typed without a scheme gets https:// (http:// for this computer)
    let mut s3 = unconfigured();
    let typed: SettingsPatch = serde_json::from_value(
        json!({"jira_base_url": "acme.atlassian.net/", "ai_base_url": "localhost:11434/v1"}),
    )
    .unwrap();
    typed.apply(&mut s3).unwrap();
    assert_eq!(s3.jira_base_url, "https://acme.atlassian.net");
    assert_eq!(s3.ai_base_url, "http://localhost:11434/v1");
    // unknown fields are rejected, not silently ignored
    assert!(serde_json::from_value::<SettingsPatch>(json!({"jira_url": "x"})).is_err());
}

#[tokio::test]
async fn settings_api_save_apply_persist() {
    let dir = std::env::temp_dir().join(format!("jta-test-{}", std::process::id()));
    let db = dir.join("a.db");
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(Store::open(db.to_str().unwrap()).unwrap());
    let base = serve(unconfigured(), store, None).await;
    let c = jira_test_assistant::http::client();

    // fresh start: nothing configured, projects call explains what to do
    let cfg: Value = c
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg["jira_configured"], false);
    let r = c.get(format!("{base}/api/projects")).send().await.unwrap();
    assert_eq!(r.status(), 500);
    assert!(r.text().await.unwrap().contains("open Settings"));

    // invalid values are refused with 400 and nothing is saved
    let r = c
        .put(format!("{base}/api/settings"))
        .json(&json!({"jira_base_url": "ftp://nope"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    // save real-looking settings: applied at once, token never returned
    let r = c.put(format!("{base}/api/settings")).json(&json!({
        "jira_base_url": "https://acme.atlassian.net", "jira_email": "qa@acme.test",
        "jira_api_token": "SECRET-TOKEN", "ai_base_url": "http://localhost:11434/v1", "ai_model": "qwen3:14b"
    })).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let body = r.text().await.unwrap();
    assert!(!body.contains("SECRET-TOKEN"));
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["jira_api_token_set"], true);
    assert_eq!(view["jira_configured"], true);
    let got = c
        .get(format!("{base}/api/settings"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!got.contains("SECRET-TOKEN") && got.contains("qwen3:14b"));

    // switch to demo mode from the UI: projects now work without restart
    c.put(format!("{base}/api/settings"))
        .json(&json!({"demo_mode": true}))
        .send()
        .await
        .unwrap();
    let ps: Value = c
        .get(format!("{base}/api/projects"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ps[0]["key"], "SHOP");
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

    // a new process with the same database picks the saved settings up (token kept)
    let store2 = Arc::new(Store::open(db.to_str().unwrap()).unwrap());
    let base2 = serve(unconfigured(), store2, None).await;
    let v: Value = c
        .get(format!("{base2}/api/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["jira_base_url"], "https://acme.atlassian.net");
    assert_eq!(v["jira_api_token_set"], true);
    assert_eq!(v["demo_mode"], true);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn admin_token_protects_changes_and_tests_report_failures() {
    let base = serve(
        unconfigured(),
        Arc::new(Store::open(":memory:").unwrap()),
        Some("s3cret"),
    )
    .await;
    let c = jira_test_assistant::http::client();
    let r = c
        .put(format!("{base}/api/settings"))
        .json(&json!({"demo_mode": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = c
        .put(format!("{base}/api/settings"))
        .header("x-admin-token", "s3cret")
        .json(&json!({"demo_mode": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // testing an unreachable Jira reports the error instead of failing the request
    let t: Value = c
        .post(format!("{base}/api/settings/test-jira"))
        .header("x-admin-token", "s3cret")
        .json(&json!({"jira_base_url": "http://127.0.0.1:9", "jira_api_token": "x"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(t["ok"], false);
    // ...and the test did not save anything
    let v: Value = c
        .get(format!("{base}/api/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["jira_base_url"], "");
}
