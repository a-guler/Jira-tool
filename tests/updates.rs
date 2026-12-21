use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use jira_test_assistant::updates::{Phase, StatusCell, UpdateInfo, Updater};

/// Stands in for the Tauri updater: offers 9.9.9 on stable and 10.0.0 on dev, and "installs"
/// with progress.
#[derive(Default)]
struct FakeUpdater {
    status: StatusCell,
    channels: Mutex<Vec<String>>,
    downloads: AtomicUsize,
}

#[async_trait]
impl Updater for FakeUpdater {
    fn current_version(&self) -> String {
        "0.1.0".into()
    }
    fn status(&self) -> &StatusCell {
        &self.status
    }
    async fn check(&self, channel: &str) -> Result<Option<UpdateInfo>> {
        self.channels.lock().unwrap().push(channel.to_string());
        Ok(Some(UpdateInfo {
            version: if channel == "dev" { "10.0.0" } else { "9.9.9" }.into(),
            current_version: "0.1.0".into(),
            notes: Some("Faster analysis".into()),
            date: None,
        }))
    }
    async fn download(&self) -> Result<()> {
        self.downloads.fetch_add(1, Ordering::SeqCst);
        self.status.update(|s| {
            s.downloaded = 100;
            s.total = Some(100);
        });
        Ok(())
    }
    async fn install(&self) -> Result<()> {
        if self.status.get().phase == Phase::Installing {
            // already downloaded
            self.status.update(|s| s.phase = Phase::Restarting);
            return Ok(());
        }
        self.downloads.fetch_add(1, Ordering::SeqCst);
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
    serve_with(updater, false).await
}

async fn serve_with(updater: Option<Arc<dyn Updater>>, auto_update: bool) -> String {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let mut s = Settings::demo();
    s.auto_update = auto_update;
    s.update_channel = "stable".into();
    let mut app = App::new(s, store, None).unwrap();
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
    let c = jira_test_assistant::http::client();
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
    let c = jira_test_assistant::http::client();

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
    let r = jira_test_assistant::http::client()
        .post(format!("{base}/api/update/check"))
        .header("Origin", "https://evil.example")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
}

async fn post(c: &reqwest::Client, url: String) -> Value {
    c.post(url)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn wait_phase(c: &reqwest::Client, base: &str, want: &str) -> Value {
    let mut v = Value::Null;
    for _ in 0..100 {
        v = c
            .get(format!("{base}/api/update"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if v["status"]["phase"] == want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    v
}

#[tokio::test]
async fn channel_comes_from_settings() {
    let fake = Arc::new(FakeUpdater::default());
    let base = serve(Some(fake.clone())).await;
    let c = jira_test_assistant::http::client();

    let v = post(&c, format!("{base}/api/update/check")).await;
    assert_eq!(v["status"]["available"]["version"], "9.9.9");
    assert_eq!(v["status"]["channel"], "stable");

    // a wrong channel is refused, dev is saved and used by the next check
    let r = c
        .put(format!("{base}/api/settings"))
        .json(&json!({"update_channel": "nightly"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let v: Value = c
        .put(format!("{base}/api/settings"))
        .json(&json!({"update_channel": "dev", "auto_update": false}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["update_channel"], "dev");
    assert_eq!(v["auto_update"], false);
    let v = post(&c, format!("{base}/api/update/check")).await;
    assert_eq!(v["status"]["available"]["version"], "10.0.0");
    assert_eq!(v["status"]["channel"], "dev");
    assert_eq!(*fake.channels.lock().unwrap(), vec!["stable", "dev"]);
    // without automatic updates nothing is downloaded
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn automatic_update_downloads_then_installs_without_downloading_again() {
    let fake = Arc::new(FakeUpdater::default());
    let base = serve_with(Some(fake.clone()), true).await;
    let c = jira_test_assistant::http::client();

    let v = post(&c, format!("{base}/api/update/check")).await;
    assert_eq!(v["auto_update"], true);
    let v = wait_phase(&c, &base, "ready").await;
    assert_eq!(v["status"]["phase"], "ready", "{v}");
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 1);

    // checking again while the same version is offered keeps it ready
    post(&c, format!("{base}/api/update/check")).await;
    let v = wait_phase(&c, &base, "ready").await;
    assert_eq!(v["status"]["phase"], "ready");
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 1);

    // "Restart now" installs the downloaded update
    let r = c
        .post(format!("{base}/api/update/install"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let v = wait_phase(&c, &base, "restarting").await;
    assert_eq!(v["status"]["phase"], "restarting");
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 1);
}
