use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;

use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::{Analyzer, GAP_SYSTEM};
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::JiraApi;
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

/// Demo AI that counts story-analysis calls, tracks how many run at once, and can be slowed down.
#[derive(Default)]
struct Counting {
    calls: AtomicUsize,
    now: AtomicUsize,
    peak: AtomicUsize,
    delay_ms: u64,
}

#[async_trait]
impl Ai for Counting {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        if system.starts_with(GAP_SYSTEM) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let n = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(n, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            self.now.fetch_sub(1, Ordering::SeqCst);
        }
        DemoAi.complete(system, user, schema).await
    }
}

fn analyzer(
    ai: Arc<Counting>,
    jira: Arc<DemoJira>,
    store: Arc<Store>,
    batch: usize,
    par: usize,
) -> Analyzer {
    let mut s = Settings::demo();
    s.ai_batch_size = batch;
    s.ai_concurrency = par;
    Analyzer {
        s,
        jira,
        ai,
        store,
        embedder: None,
    }
}

#[tokio::test]
async fn unchanged_stories_are_reused_and_changes_are_reanalysed() {
    let ai = Arc::new(Counting {
        delay_ms: 1,
        ..Default::default()
    });
    let jira = Arc::new(DemoJira::default());
    let store = Arc::new(Store::open(":memory:").unwrap());
    let a = analyzer(ai.clone(), jira.clone(), store.clone(), 1, 2);

    let first = a.run("SHOP").await.unwrap();
    let stories = first["totals"]["requirements"].as_u64().unwrap() as usize;
    assert_eq!(ai.calls.load(Ordering::SeqCst), stories); // one story per batch
    assert_eq!(first["totals"]["reused_from_last_run"], 0);

    // nothing changed: no AI calls, same result
    let t = Tracker::new("SHOP");
    let second = a.run_tracked("SHOP", &t, false).await.unwrap();
    assert_eq!(ai.calls.load(Ordering::SeqCst), stories);
    assert_eq!(second["totals"]["reused_from_last_run"], stories);
    assert_eq!(second["categories"], first["categories"]);
    let snap = t.snapshot();
    assert_eq!(
        (snap.done, snap.total, snap.reused),
        (stories, stories, stories)
    );

    // linking a test changes that story's input: only it is analysed again
    jira.link("SHOP-106", "SHOP-4", "Relates").await.unwrap();
    a.run("SHOP").await.unwrap();
    assert_eq!(ai.calls.load(Ordering::SeqCst), stories + 1);

    // "all stories again" ignores earlier results
    a.run_tracked("SHOP", &Tracker::new("SHOP"), true)
        .await
        .unwrap();
    assert_eq!(ai.calls.load(Ordering::SeqCst), 2 * stories + 1);
}

#[tokio::test]
async fn batches_run_in_parallel_up_to_the_limit() {
    let ai = Arc::new(Counting {
        delay_ms: 400,
        ..Default::default()
    });
    let a = analyzer(
        ai.clone(),
        Arc::new(DemoJira::default()),
        Arc::new(Store::open(":memory:").unwrap()),
        1,
        3,
    );
    let t0 = std::time::Instant::now();
    let rep = a.run("SHOP").await.unwrap();
    let n = rep["totals"]["requirements"].as_u64().unwrap();
    assert_eq!(ai.peak.load(Ordering::SeqCst), 3);
    // 6 stories × 400 ms one at a time would take 2400 ms
    assert!(
        t0.elapsed() < Duration::from_millis(400 * n - 100),
        "{:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn background_run_reports_progress_and_can_be_cancelled() {
    let ai = Arc::new(Counting {
        delay_ms: 400,
        ..Default::default()
    });
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = App::new(Settings::demo(), store.clone(), None).unwrap();
    // swap in the slow AI, one story per batch, one at a time
    app.set_analyzer(analyzer(
        ai.clone(),
        Arc::new(DemoJira::default()),
        store,
        1,
        1,
    ));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(Arc::new(app))).await.unwrap() });
    let c = jira_test_assistant::http::client();
    let progress = || async {
        c.get(format!("{base}/api/projects/SHOP/progress"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };

    assert_eq!(progress().await["state"], "idle");
    let r = c
        .post(format!("{base}/api/projects/SHOP/analyze?background=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    // a second start while running is refused
    let r = c
        .post(format!("{base}/api/projects/SHOP/analyze?background=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);

    // wait until one story is done, then cancel
    let mut p = progress().await;
    for _ in 0..50 {
        if p["done"].as_u64().unwrap_or(0) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        p = progress().await;
    }
    assert_eq!(p["state"], "running");
    assert_eq!(p["stage"], "analyse");
    assert_eq!(p["total"], 6);
    assert!(p["eta_s"].is_u64(), "{p}");
    c.post(format!("{base}/api/projects/SHOP/analyze/cancel"))
        .send()
        .await
        .unwrap();
    for _ in 0..30 {
        p = progress().await;
        if p["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(p["state"], "cancelled");
    let done_before = p["done"].as_u64().unwrap();
    assert!(done_before < 6);

    // the next run continues: finished stories are re-used, the rest analysed
    let calls_before = ai.calls.load(Ordering::SeqCst);
    c.post(format!("{base}/api/projects/SHOP/analyze?background=true"))
        .send()
        .await
        .unwrap();
    for _ in 0..100 {
        p = progress().await;
        if p["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(p["state"], "done", "{p}");
    assert_eq!(p["reused"].as_u64().unwrap(), done_before);
    assert_eq!(
        ai.calls.load(Ordering::SeqCst) - calls_before,
        6 - done_before as usize
    );
    let rep: Value = c
        .get(format!("{base}/api/projects/SHOP/report"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rep["totals"]["requirements"], 6);
}
