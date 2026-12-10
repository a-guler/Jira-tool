use std::sync::{Arc, Mutex};

use axum::routing::post;
use axum::{extract::State, Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::{Ai, Gateway};
use jira_test_assistant::analyzer::{Analyzer, BRIEF_SYSTEM, GAP_SYSTEM};
use jira_test_assistant::config::{JsonMode, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::store::Store;

type Calls = Arc<Mutex<Vec<(String, &'static str)>>>;

/// OpenAI-compatible server that answers like the demo AI and records (model, job) per request.
async fn mock() -> (String, Calls) {
    let calls: Calls = Default::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(calls): State<Calls>, Json(b): Json<Value>| async move {
                let system = b["messages"][0]["content"].as_str().unwrap_or_default().to_string();
                let user = b["messages"][1]["content"].as_str().unwrap_or_default().to_string();
                let job = if system.starts_with(BRIEF_SYSTEM) {
                    "brief"
                } else if system.starts_with(GAP_SYSTEM) {
                    "stories"
                } else {
                    "other"
                };
                calls.lock().unwrap().push((b["model"].as_str().unwrap_or_default().to_string(), job));
                let content = DemoAi.complete(&system, &user, None).await.unwrap();
                Json(json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]}))
            }),
        )
        .with_state(calls.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}/v1"), calls)
}

async fn run(light: &str, light_story_tokens: u64) -> Vec<(String, &'static str)> {
    let (url, calls) = mock().await;
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_base_url = url;
    s.ai_model = "big".into();
    s.ai_light_model = light.into();
    s.ai_light_story_tokens = light_story_tokens;
    s.ai_json_mode = JsonMode::Off;
    s.ai_batch_size = 2;
    let a = Analyzer {
        ai: Arc::new(Metered::new(
            Arc::new(Gateway::new(&s).unwrap()),
            Arc::new(Meter::default()),
            0,
            0,
        )),
        s,
        jira: Arc::new(DemoJira::default()),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    let rep = a.run("SHOP").await.unwrap();
    assert_eq!(rep["totals"]["requirements"], 6);
    let c = calls.lock().unwrap().clone();
    c
}

fn models(calls: &[(String, &str)], job: &str) -> Vec<String> {
    calls
        .iter()
        .filter(|c| c.1 == job)
        .map(|c| c.0.clone())
        .collect()
}

#[tokio::test]
async fn without_a_light_model_everything_uses_the_main_model() {
    let c = run("", 0).await;
    assert!(c.iter().all(|(m, _)| m == "big"), "{c:?}");
}

#[tokio::test]
async fn light_model_does_the_brief() {
    let c = run("small", 0).await;
    assert_eq!(models(&c, "brief"), ["small"]);
    assert!(models(&c, "stories").iter().all(|m| m == "big"), "{c:?}");
}

#[tokio::test]
async fn short_stories_go_to_the_light_model() {
    // every demo story is short: all on the light model
    let c = run("small", 100_000).await;
    assert!(models(&c, "stories").iter().all(|m| m == "small"), "{c:?}");

    // a limit in between splits them (demo stories differ in length); each request goes to one model
    let mut split = false;
    for limit in (20..200).step_by(10) {
        let s = models(&run("small", limit).await, "stories");
        if s.contains(&"small".to_string()) && s.contains(&"big".to_string()) {
            split = true;
            break;
        }
    }
    assert!(split, "no limit split the stories between the models");
}
