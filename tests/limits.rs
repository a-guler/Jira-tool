use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::{Ai, Gateway};
use jira_test_assistant::analyzer::{Analyzer, BudgetReached, GAP_SYSTEM};
use jira_test_assistant::config::{JsonMode, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::limits::{estimate_tokens, Meter, Metered};
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::store::Store;

/// Demo AI that remembers the size of every story-analysis prompt.
#[derive(Default)]
struct Recording(Mutex<Vec<u64>>);

#[async_trait]
impl Ai for Recording {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        if system.starts_with(GAP_SYSTEM) {
            self.0
                .lock()
                .unwrap()
                .push(estimate_tokens(system) + estimate_tokens(user));
        }
        DemoAi.complete(system, user, schema).await
    }
}

fn analyzer(ai: Arc<dyn Ai>, f: impl FnOnce(&mut Settings)) -> Analyzer {
    let mut s = Settings::demo();
    f(&mut s);
    Analyzer {
        s,
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(Metered::new(ai, Arc::new(Meter::default()), 0, 0)),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    }
}

#[tokio::test]
async fn batches_fit_the_context_window() {
    // no window: all 6 stories in one request (batch size 8)
    let rec = Arc::new(Recording::default());
    analyzer(rec.clone(), |_| {}).run("SHOP").await.unwrap();
    assert_eq!(rec.0.lock().unwrap().len(), 1);

    // a small window: more, smaller requests, each within the window
    let rec = Arc::new(Recording::default());
    // no answer limit set: 800 tokens are kept free per story, so the 6 stories need several requests
    let rep = analyzer(rec.clone(), |s| s.ai_context_tokens = 2600)
        .run("SHOP")
        .await
        .unwrap();
    let sizes = rec.0.lock().unwrap().clone();
    assert!(sizes.len() > 1, "{sizes:?}");
    assert!(sizes.iter().all(|&t| t + 800 <= 2600), "{sizes:?}");
    assert_eq!(rep["totals"]["requirements"], 6);
    assert!(rep["totals"]["tokens"]["input_tokens"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn budget_stops_the_run_and_the_next_run_continues() {
    let a = analyzer(Arc::new(DemoAi), |s| {
        s.ai_batch_size = 1;
        s.ai_concurrency = 1;
        s.ai_token_budget = 1500; // enough for the brief and a story or two
    });
    let t = Tracker::new("SHOP");
    let err = a.run_tracked("SHOP", &t, false).await.unwrap_err();
    assert!(err.is::<BudgetReached>(), "{err:#}");
    let snap = t.snapshot();
    assert!(snap.done > 0 && snap.done < 6, "{snap:?}");
    assert!(snap.tokens.total() >= 1500);

    // without the budget, the next run re-uses what was finished
    let mut a2 = a.clone();
    a2.s.ai_token_budget = 0;
    let rep = a2.run("SHOP").await.unwrap();
    assert_eq!(
        rep["totals"]["reused_from_last_run"].as_u64().unwrap() as usize,
        snap.done
    );
}

#[tokio::test]
async fn usage_reported_by_the_server_is_counted() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(_b): Json<Value>| async {
            Json(json!({
                "choices": [{"message": {"content": "{\"reply\":\"pong\"}"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1234, "completion_tokens": 56, "total_tokens": 1290}
            }))
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_base_url = format!("http://{addr}/v1");
    s.ai_json_mode = JsonMode::Off;
    let meter = Arc::new(Meter::default());
    let ai = Metered::new(Arc::new(Gateway::new(&s).unwrap()), meter.clone(), 0, 0);
    ai.complete("sys", "hello", None).await.unwrap();
    ai.complete("sys", "hello", None).await.unwrap();
    let t = meter.totals();
    assert_eq!(
        (
            t.input_tokens,
            t.output_tokens,
            t.requests,
            t.estimated_requests
        ),
        (2468, 112, 2, 0)
    );
}
