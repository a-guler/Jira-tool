//! Notifications: a long job that ended, a new critical NCR.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::DemoAi;
use jira_test_assistant::jira::JiraApi;
use jira_test_assistant::models::{Issue, Project};
use jira_test_assistant::server::{ncr_watch_pass, router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// A Jira with NCRs only; None: it cannot be reached.
#[derive(Default)]
struct Ncrs(Mutex<Option<Vec<Issue>>>);

#[async_trait]
impl JiraApi for Ncrs {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        Ok(vec![])
    }
    async fn search(&self, jql: &str, _limit: usize) -> Result<Vec<Issue>> {
        assert!(jql.contains("project = \"SHOP\""), "{jql}");
        let all = self.0.lock().unwrap().clone();
        all.ok_or_else(|| anyhow::anyhow!("no connection"))
    }
    async fn create_issue(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &[String],
        _: Option<&str>,
    ) -> Result<String> {
        unreachable!("a look at the NCRs changes nothing")
    }
    async fn link(&self, _: &str, _: &str, _: &str) -> Result<()> {
        unreachable!("a look at the NCRs changes nothing")
    }
    async fn issue_types(&self, _project: &str) -> Result<Vec<String>> {
        Ok(vec!["Story".into(), "NonconformityReport".into()])
    }
}

async fn serve(s: Settings) -> (Arc<App>, Arc<Store>, String) {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s, store.clone(), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let r = router(app.clone());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    (app, store, base)
}

async fn get(url: String) -> Value {
    let c = jira_test_assistant::http::client();
    c.get(url).send().await.unwrap().json().await.unwrap()
}

/// Run an analysis to its end and return the notices given since.
async fn after_an_analysis(notify: bool, after_s: u64) -> Vec<Value> {
    let mut s = Settings::demo();
    s.notify_jobs = notify;
    s.notify_after_s = after_s;
    let (_, _, base) = serve(s).await;
    // a page that opens now is not told about what was before
    let first = get(format!("{base}/api/notices")).await;
    assert_eq!(first["notices"], json!([]));
    let c = jira_test_assistant::http::client();
    let r = c.post(format!("{base}/api/projects/SHOP/analyze"));
    assert!(r.send().await.unwrap().status().is_success());
    for _ in 0..400 {
        let p = get(format!("{base}/api/projects/SHOP/progress")).await;
        if p["state"] != "running" {
            assert_eq!(p["state"], "done", "{p}");
            // it is given right after the job is marked as ended
            tokio::time::sleep(Duration::from_millis(200)).await;
            let url = format!("{base}/api/notices?after={}", first["last"]);
            return get(url).await["notices"].as_array().unwrap().clone();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the analysis did not end");
}

#[tokio::test]
async fn a_job_that_took_long_is_announced_when_it_ends() {
    let (on, off, short) = tokio::join!(
        after_an_analysis(true, 0),
        after_an_analysis(false, 0),
        after_an_analysis(true, 600)
    );
    assert_eq!(on.len(), 1, "{on:?}");
    assert_eq!(on[0]["title"], "SHOP: Analysis finished");
    assert_eq!(
        (&on[0]["tab"], &on[0]["urgent"]),
        (&json!("report"), &json!(false))
    );
    let text = on[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("Stories with a test: 50% (3 of 6)."),
        "{text}"
    );
    assert_eq!((off, short), (vec![], vec![]));
}

#[tokio::test]
async fn a_new_critical_ncr_is_announced_once() {
    let s = Settings::demo();
    let (app, store, base) = serve(s.clone()).await;
    let jira = Arc::new(Ncrs::default());
    app.set_analyzer(Analyzer {
        s,
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: store.clone(),
        embedder: None,
    });
    let c = jira_test_assistant::http::client();
    let pin = json!({"pin": {"key": "SHOP", "name": "Shop", "pinned": true}});
    let r = c.put(format!("{base}/api/prefs")).json(&pin).send().await;
    assert!(r.unwrap().status().is_success());
    let ncr = |key: &str, severity: &str| Issue {
        key: key.into(),
        summary: format!("about {key}"),
        issue_type: "NonconformityReport".into(),
        severity: severity.into(),
        created: jira_test_assistant::store::now(),
        ..Default::default()
    };
    let looked = |ncrs: Option<Vec<Issue>>| {
        *jira.0.lock().unwrap() = ncrs;
        ncr_watch_pass(&app)
    };
    let mut last = get(format!("{base}/api/notices")).await["last"].clone();
    let mut news = async || {
        let v = get(format!("{base}/api/notices?after={last}")).await;
        last = v["last"].clone();
        let of = |n: &Value| {
            format!(
                "{} {}",
                n["key"].as_str().unwrap(),
                n["title"].as_str().unwrap()
            )
        };
        v["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(of)
            .collect::<Vec<_>>()
    };
    // the first look only learns what is there
    looked(Some(vec![ncr("SHOP-1", "1")])).await;
    assert!(news().await.is_empty());
    // new and critical, new and not, and one Jira could not answer for
    looked(None).await;
    looked(Some(vec![
        ncr("SHOP-1", "1"),
        ncr("SHOP-2", "1"),
        ncr("SHOP-3", "3"),
    ]))
    .await;
    assert_eq!(news().await, ["SHOP-2 SHOP: new critical NCR"]);
    // the same again: nothing; raised to critical: told; reported in this app: known
    let made = store.log_jira_write("SHOP", "created", "SHOP-4", "");
    made.unwrap();
    let now = vec![ncr("SHOP-2", "1"), ncr("SHOP-3", "1"), ncr("SHOP-4", "1")];
    looked(Some(now)).await;
    assert_eq!(news().await, ["SHOP-3 SHOP: new critical NCR"]);
    looked(Some(vec![ncr("SHOP-2", "1"), ncr("SHOP-3", "1")])).await;
    assert!(news().await.is_empty());
}

#[tokio::test]
async fn only_the_desktop_app_shows_them_itself() {
    let (_, _, base) = serve(Settings::demo()).await;
    let c = jira_test_assistant::http::client();
    let body = json!({"title": "a", "text": "b"});
    let r = c.post(format!("{base}/api/notify")).json(&body);
    assert_eq!(r.send().await.unwrap().status(), 404);
}
