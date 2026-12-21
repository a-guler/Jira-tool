use std::sync::Arc;

use axum::routing::get;
use axum::Json;
use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::secrets::{MemorySecrets, SecretStore};
use jira_test_assistant::server::{router, App};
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

async fn listen(app: axum::Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

async fn get_json(url: String) -> Value {
    jira_test_assistant::http::client()
        .get(url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn tokens_live_in_the_credential_manager() {
    let store = Arc::new(Store::open(":memory:").unwrap());
    // a token saved earlier in the database, before the credential manager was used
    store
        .put_setting(
            "ui_settings",
            &json!({"jira_base_url": "https://acme.atlassian.net", "jira_api_token": "OLD-TOKEN"}),
        )
        .unwrap();
    let keys = Arc::new(MemorySecrets::default());
    let app = App::new(unconfigured(), store.clone(), None)
        .unwrap()
        .with_secrets(keys.clone())
        .unwrap();
    // moved on start-up: credential manager has it, the database no longer does
    assert_eq!(
        keys.get("jira_api_token").unwrap().as_deref(),
        Some("OLD-TOKEN")
    );
    assert!(!store
        .get_setting("ui_settings")
        .unwrap()
        .unwrap()
        .to_string()
        .contains("OLD-TOKEN"));
    assert_eq!(app.get().s.jira_api_token, "OLD-TOKEN");

    let base = listen(router(Arc::new(app))).await;
    let v = get_json(format!("{base}/api/settings")).await;
    assert_eq!(v["jira_api_token_set"], true);
    assert_eq!(v["secret_storage"], "memory");

    let c = jira_test_assistant::http::client();
    let r = c
        .put(format!("{base}/api/settings"))
        .json(&json!({"ai_base_url": "http://localhost:11434/v1", "ai_api_key": "NEW-KEY", "jira_api_token": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(keys.get("ai_api_key").unwrap().as_deref(), Some("NEW-KEY"));
    assert_eq!(
        keys.get("jira_api_token").unwrap().as_deref(),
        Some("OLD-TOKEN")
    ); // empty = keep
    let db = store
        .get_setting("ui_settings")
        .unwrap()
        .unwrap()
        .to_string();
    assert!(!db.contains("NEW-KEY") && !db.contains("OLD-TOKEN"), "{db}");

    // Remove: gone from the credential manager
    c.put(format!("{base}/api/settings"))
        .json(&json!({"clear": ["ai_api_key"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(keys.get("ai_api_key").unwrap(), None);
    let v = get_json(format!("{base}/api/settings")).await;
    assert_eq!(v["ai_api_key_set"], false);
    assert_eq!(v["jira_api_token_set"], true);
}

#[tokio::test]
async fn lists_models_from_the_server() {
    // fake OpenAI-compatible server that wants a key
    let ai = axum::Router::new().route(
        "/v1/models",
        get(|h: axum::http::HeaderMap| async move {
            if h.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer K") {
                return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"error": "no key"})));
            }
            (
                axum::http::StatusCode::OK,
                Json(json!({"object": "list", "data": [
                    {"id": "qwen3:14b"}, {"id": "nomic-embed-text:latest"}, {"id": "llama3.1:8b"}]})),
            )
        }),
    );
    let ai = listen(ai).await;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let base = listen(router(Arc::new(
        App::new(unconfigured(), store, None).unwrap(),
    )))
    .await;
    let c = jira_test_assistant::http::client();
    let ask = |target: &'static str, body: Value| {
        let c = c.clone();
        let url = format!("{base}/api/settings/models?target={target}");
        async move {
            c.post(url)
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    let v = ask(
        "chat",
        json!({"ai_base_url": format!("{ai}/v1"), "ai_api_key": "K"}),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");
    let ids: Vec<&str> = v["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["llama3.1:8b", "nomic-embed-text:latest", "qwen3:14b"]);
    assert_eq!(v["models"][1]["embedding"], true);

    // the embedding list falls back to the AI server and its key
    let v = ask(
        "embedding",
        json!({"ai_base_url": format!("{ai}/v1"), "ai_api_key": "K"}),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");

    // wrong key: a readable error, nothing thrown
    let v = ask(
        "chat",
        json!({"ai_base_url": format!("{ai}/v1"), "ai_api_key": "bad"}),
    )
    .await;
    assert_eq!(v["ok"], false);
    assert!(v["message"].as_str().unwrap().contains("401"), "{v}");
}
