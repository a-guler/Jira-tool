use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::analyzer::{report_to_markdown, Analyzer};
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::embed::{embed_cached, DemoEmbedder, Embedder, OpenAiEmbedder};
use jira_test_assistant::store::Store;

fn analyzer(embedder: Option<Arc<dyn Embedder>>) -> Analyzer {
    Analyzer {
        s: Settings::demo(),
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder,
    }
}

fn req<'a>(rep: &'a Value, key: &str) -> &'a Value {
    rep["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == key)
        .unwrap()
}

#[tokio::test]
async fn finds_unlinked_tests_and_skips_duplicate_suggestions() {
    let a = analyzer(Some(Arc::new(DemoEmbedder)));
    let rep = a.run("SHOP").await.unwrap();

    // SHOP-4 has no linked test, but SHOP-106 clearly tests it
    let r4 = req(&rep, "SHOP-4");
    assert_eq!(r4["category"], "unlinked");
    assert_eq!(r4["possible_tests"][0]["key"], "SHOP-106");
    assert_eq!(rep["categories"]["no_tests"]["count"], 2);
    // already-linked tests are never offered again
    assert!(req(&rep, "SHOP-6")["possible_tests"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["key"] != "SHOP-105"));

    // the suggested "expired code shows error" test duplicates SHOP-106 and is skipped
    let skipped = rep["skipped_duplicates"].as_array().unwrap();
    let to_106: Vec<&Value> = skipped
        .iter()
        .filter(|s| s["similar_to"].as_str().unwrap().starts_with("SHOP-106"))
        .collect();
    assert_eq!(to_106.len(), 1, "{skipped:?}");
    assert_eq!(to_106[0]["covers"], "SHOP-4");
    let drafts = a.store.list_drafts("SHOP", None).unwrap();
    assert!(drafts
        .iter()
        .all(|d| !d.test.title.contains("expired code")));
    assert!(!r4["suggested_titles"].to_string().contains("expired code"));

    let md = report_to_markdown(&rep);
    assert!(md.contains("Possibly covered (tests not linked) (1)"));
    assert!(md.contains("SHOP-106 Expired discount code"));
    assert!(md.contains(&format!(
        "Suggestions skipped as duplicates ({})",
        skipped.len()
    )));
}

struct Failing;
#[async_trait]
impl Embedder for Failing {
    fn model(&self) -> &str {
        "broken"
    }
    async fn embed(&self, _: &[String]) -> Result<Vec<Vec<f32>>> {
        anyhow::bail!("embedding server down")
    }
}

#[tokio::test]
async fn embedding_failure_does_not_stop_the_analysis() {
    let rep = analyzer(Some(Arc::new(Failing))).run("SHOP").await.unwrap();
    assert!(rep["warnings"][0]
        .as_str()
        .unwrap()
        .contains("embedding server down"));
    assert_eq!(rep["categories"]["no_tests"]["count"], 3);
    assert!(rep["totals"]["new_drafts"].as_u64().unwrap() > 0);
}

struct Counting(AtomicUsize);
#[async_trait]
impl Embedder for Counting {
    fn model(&self) -> &str {
        "counting"
    }
    async fn embed(&self, t: &[String]) -> Result<Vec<Vec<f32>>> {
        self.0.fetch_add(t.len(), Ordering::SeqCst);
        Ok(t.iter().map(|x| vec![x.len() as f32, 1.0]).collect())
    }
}

#[tokio::test]
async fn embeddings_are_cached_in_the_database() {
    let store = Store::open(":memory:").unwrap();
    let e = Counting(AtomicUsize::new(0));
    let texts: Vec<String> = vec!["a".into(), "bb".into(), "a".into()];
    let v1 = embed_cached(&e, &store, &texts).await.unwrap();
    assert_eq!(
        e.0.load(Ordering::SeqCst),
        2,
        "duplicates in one call are embedded once"
    );
    let v2 = embed_cached(&e, &store, &texts).await.unwrap();
    assert_eq!(
        e.0.load(Ordering::SeqCst),
        2,
        "second call served from cache"
    );
    assert_eq!(v1, v2);
    assert!(
        (v1[0][0].powi(2) + v1[0][1].powi(2) - 1.0).abs() < 1e-5,
        "vectors are normalised"
    );
}

#[tokio::test]
async fn openai_embeddings_request_and_same_server_fallback() {
    let seen: Arc<Mutex<Vec<(HeaderMap, Value)>>> = Arc::default();
    let seen2 = seen.clone();
    let app = Router::new().route(
        "/v1/embeddings",
        post(move |h: HeaderMap, Json(b): Json<Value>| {
            let seen = seen2.clone();
            async move {
                seen.lock().unwrap().push((h, b));
                // answer out of order: the client must sort by `index`
                Json(json!({"data": [
                    {"index": 1, "embedding": [0.0, 1.0]},
                    {"index": 0, "embedding": [1.0, 0.0]}
                ]}))
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    // No embedding address: use the chat server's address, key and auth header
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_base_url = url.clone();
    s.ai_api_key = "chat-key".into();
    s.ai_auth_header = "api-key".into();
    s.ai_auth_prefix = "".into();
    s.emb_model = "nomic-embed-text".into();
    s.emb_base_url = String::new();
    let e = OpenAiEmbedder::new(&s).unwrap();
    let v = e.embed(&["first".into(), "second".into()]).await.unwrap();
    assert_eq!(v, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    {
        let seen = seen.lock().unwrap();
        let (h, body) = &seen[0];
        assert_eq!(
            body,
            &json!({"model": "nomic-embed-text", "input": ["first", "second"]})
        );
        assert_eq!(h["api-key"], "chat-key");
    }

    // Separate embedding server with its own key: Bearer auth, chat key not sent
    s.emb_base_url = url;
    s.emb_api_key = "emb-key".into();
    OpenAiEmbedder::new(&s)
        .unwrap()
        .embed(&["x".into(), "y".into()])
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    let (h, _) = &seen[1];
    assert_eq!(h["authorization"], "Bearer emb-key");
    assert!(h.get("api-key").is_none());
}
