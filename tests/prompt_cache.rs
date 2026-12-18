//! Prompt caching: requests with the same instructions share a `prompt_cache_key` (and the session
//! header), the cached tokens the server reports are counted, and a server that does not know the
//! field gets requests without it.
use std::sync::{Arc, Mutex};

use axum::http::HeaderMap;
use axum::routing::post;
use axum::{extract::State, Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::{Ai, Gateway};
use jira_test_assistant::analyzer::GAP_SYSTEM;
use jira_test_assistant::config::{JsonMode, Settings};
use jira_test_assistant::demo::DemoAi;
use jira_test_assistant::limits::{Meter, Metered};

/// (prompt_cache_key, session header, is a story batch)
type Seen = Arc<Mutex<Vec<(Option<String>, Option<String>, bool)>>>;

async fn mock(refuse_key: bool) -> (String, Seen) {
    let seen: Seen = Default::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                move |State(seen): State<Seen>, headers: HeaderMap, Json(b): Json<Value>| async move {
                    let key = b["prompt_cache_key"].as_str().map(String::from);
                    if refuse_key && key.is_some() {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(json!({"error": {"message": "Unrecognized request argument supplied: prompt_cache_key"}})),
                        );
                    }
                    let system = b["messages"][0]["content"].as_str().unwrap_or_default().to_string();
                    let user = b["messages"][1]["content"].as_str().unwrap_or_default().to_string();
                    seen.lock().unwrap().push((
                        key,
                        headers.get("x-session-id").and_then(|v| v.to_str().ok()).map(String::from),
                        system.starts_with(GAP_SYSTEM),
                    ));
                    let content = DemoAi.complete(&system, &user, None).await.unwrap();
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 1000, "completion_tokens": 100,
                                      "prompt_tokens_details": {"cached_tokens": 600}}})),
                    )
                },
            ),
        )
        .with_state(seen.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}/v1"), seen)
}

fn settings(url: String) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_base_url = url;
    s.ai_json_mode = JsonMode::Off;
    s.ai_session_header = "x-session-id".into();
    s
}

#[tokio::test]
async fn requests_with_the_same_instructions_share_a_cache_key() {
    let (url, seen) = mock(false).await;
    let meter = Arc::new(Meter::default());
    let ai = Metered::new(
        Arc::new(Gateway::new(&settings(url)).unwrap()),
        meter.clone(),
        0,
        0,
    );
    let a = format!("{GAP_SYSTEM} x");
    ai.complete(&a, "story 1", None).await.unwrap();
    ai.complete(&a, "story 2", None).await.unwrap();
    ai.complete("Other instructions", "x", None).await.unwrap();
    let s = seen.lock().unwrap().clone();
    let keys: Vec<String> = s.iter().map(|x| x.0.clone().unwrap()).collect();
    assert!(keys[0].starts_with("jta-"));
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[0], keys[2]);
    // the session header carries the same value
    assert!(s.iter().all(|x| x.1 == x.0));
    let t = meter.totals();
    assert_eq!(t.input_tokens, 3000);
    assert_eq!(t.cached_input_tokens, 1800);
}

#[tokio::test]
async fn a_server_that_refuses_the_key_is_asked_without_it() {
    let (url, seen) = mock(true).await;
    let ai = Gateway::new(&settings(url)).unwrap();
    ai.complete("Instructions", "a", None).await.unwrap();
    ai.complete("Instructions", "b", None).await.unwrap();
    let s = seen.lock().unwrap().clone();
    assert_eq!(s.len(), 2);
    assert!(s.iter().all(|x| x.0.is_none()));
}

#[tokio::test]
async fn caching_can_be_turned_off() {
    let (url, seen) = mock(false).await;
    let mut st = settings(url);
    st.ai_prompt_cache = false;
    st.ai_session_header = String::new();
    let ai = Gateway::new(&st).unwrap();
    ai.complete("Instructions", "a", None).await.unwrap();
    let s = seen.lock().unwrap().clone();
    assert_eq!(s[0], (None, None, false));
}
