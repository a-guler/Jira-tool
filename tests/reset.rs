//! Stored data: clearing the embedding vectors, and resetting a project to analyse it from nothing.
use std::sync::Arc;
use std::time::Duration;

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

async fn get(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

async fn wait_analysis(c: &reqwest::Client, base: &str) {
    for _ in 0..400 {
        let p = get(c, format!("{base}/api/projects/SHOP/progress")).await;
        if p["state"] != "running" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("analysis did not finish");
}

#[tokio::test]
async fn reset_project_and_embeddings() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    c.post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await
        .unwrap();
    wait_analysis(&c, &base).await;
    c.post(format!("{base}/api/projects/SHOP/verify/SHOP-10/mark"))
        .json(&json!({"note": "ok"}))
        .send()
        .await
        .unwrap();

    let before = get(&c, format!("{base}/api/projects/SHOP/reset")).await;
    assert_eq!(before["reports"], 1);
    assert_eq!(before["history"], 1);
    assert_eq!(before["ncr_marks"], 1);
    assert!(before["drafts"].as_u64().unwrap() > 0);
    assert!(before["ai_results"].as_u64().unwrap() > 0);

    // the demo has an embedding model: its vectors are kept and can be cleared
    let e = get(&c, format!("{base}/api/storage/embeddings")).await;
    assert!(e["count"].as_u64().unwrap() > 0, "{e}");
    assert!(e["bytes"].as_u64().unwrap() > 0);
    let r: Value = c
        .delete(format!("{base}/api/storage/embeddings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["removed"], e["count"]);
    assert_eq!(
        get(&c, format!("{base}/api/storage/embeddings")).await["count"],
        0
    );

    // reset, keeping the history and the manual NCR marks
    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/reset"))
        .json(&json!({"keep_history": true, "keep_ncr_marks": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["removed"]["reports"], 1);
    assert!(r["removed"].get("history").is_none());
    assert!(r["progress"].is_null());
    let after = get(&c, format!("{base}/api/projects/SHOP/reset")).await;
    for k in [
        "reports",
        "drafts",
        "ai_results",
        "field_suggestions",
        "story_texts",
    ] {
        assert_eq!(after[k], 0, "{k}");
    }
    assert_eq!(after["history"], 1);
    assert_eq!(after["ncr_marks"], 1);
    let r = c
        .get(format!("{base}/api/projects/SHOP/report"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    // reset everything and analyse again: the analysis starts from nothing
    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/reset"))
        .json(&json!({"analyze": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["removed"]["history"], 1);
    assert_eq!(r["removed"]["ncr_marks"], 1);
    assert!(r["progress"].is_object());
    // a reset while the analysis runs is refused
    let busy = c
        .post(format!("{base}/api/projects/SHOP/reset"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .status();
    wait_analysis(&c, &base).await;
    let p = get(&c, format!("{base}/api/projects/SHOP/progress")).await;
    if busy != 409 {
        // the demo analysis can finish before the second request
        assert_eq!(busy, 200);
    } else {
        assert_eq!(p["state"], "done");
        let rep = get(&c, format!("{base}/api/projects/SHOP/report")).await;
        assert!(!rep["requirements"].as_array().unwrap().is_empty());
        // nothing was re-used from an earlier run
        assert_eq!(p["reused"], 0, "{p}");
    }
    assert!(
        get(&c, format!("{base}/api/storage/embeddings")).await["count"]
            .as_u64()
            .unwrap()
            > 0
    );
}
