use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use jira_test_assistant::updates::{Phase, StatusCell, UpdateInfo, Updater};

/// Stands in for the Tauri updater: offers 9.9.9 and "installs" it with progress.
#[derive(Default)]
struct FakeUpdater {
    status: StatusCell,
}

#[async_trait]
impl Updater for FakeUpdater {
    fn current_version(&self) -> String {
        "0.1.0".into()
    }
    fn status(&self) -> &StatusCell {
        &self.status
    }
    async fn check(&self) -> Result<Option<UpdateInfo>> {
        Ok(Some(UpdateInfo {
            version: "9.9.9".into(),
            current_version: "0.1.0".into(),
            notes: Some("Faster analysis".into()),
            date: None,
        }))
    }
    async fn install(&self) -> Result<()> {
        self.status.update(|s| {
            s.phase = Phase::Downloading;
            s.downloaded = 50;
            s.total = Some(100);
        });
        self.status.update(|s| s.phase = Phase::Restarting);
        Ok(())
    }
}

async fn serve(updater: Option<Arc<dyn Updater>>) -> String {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let mut app = App::new(Settings::demo(), store, None).unwrap();
    if let Some(u) = updater {
        app = app.with_updater(u);
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router(Arc::new(app))).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn web_server_has_no_updates() {
    let base = serve(None).await;
    let c = reqwest::Client::new();
    let v: Value = c
        .get(format!("{base}/api/update"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["supported"], false);
    let r = c
        .post(format!("{base}/api/update/check"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn check_then_install() {
    let base = serve(Some(Arc::new(FakeUpdater::default()))).await;
    let c = reqwest::Client::new();

    // installing before a check finds nothing is refused
    let r = c
        .post(format!("{base}/api/update/install"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);

    let v: Value = c
        .post(format!("{base}/api/update/check"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let st = if v["status"].is_object() {
        &v["status"]
    } else {
        &v
    };
    assert_eq!(st["phase"], "available", "{v}");
    assert_eq!(st["available"]["version"], "9.9.9");

    let r = c
        .post(format!("{base}/api/update/install"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let mut phase = Value::Null;
    for _ in 0..50 {
        let v: Value = c
            .get(format!("{base}/api/update"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        phase = v["status"]["phase"].clone();
        if phase == "restarting" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(phase, "restarting");
}

#[tokio::test]
async fn cross_site_install_is_blocked() {
    let base = serve(Some(Arc::new(FakeUpdater::default()))).await;
    let r = reqwest::Client::new()
        .post(format!("{base}/api/update/check"))
        .header("Origin", "https://evil.example")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
}
