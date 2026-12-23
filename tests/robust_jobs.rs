//! Analyses and settings when something goes wrong: an AI outage, a crash, a budget, two changes
//! at the same time, settings of another version.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::{Analyzer, GAP_SYSTEM};
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{FieldChange, JiraApi};
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::server::{router, scheduler_pass, App};
use jira_test_assistant::store::{FieldSuggestion, Store};
use serde_json::{json, Value};

/// The demo AI, except when it analyses stories: then it can fail or crash.
#[derive(Default)]
struct Odd {
    /// Fail on every request that contains this (empty: on none).
    fail_on: std::sync::Mutex<String>,
    crash: AtomicBool,
    calls: AtomicUsize,
    delay: u64,
}

#[async_trait]
impl Ai for Odd {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        self.calls.fetch_add(1, SeqCst);
        if system.starts_with(GAP_SYSTEM) {
            tokio::time::sleep(Duration::from_millis(self.delay)).await;
            if self.crash.load(SeqCst) {
                panic!("a bug in an analysis step");
            }
            let f = self.fail_on.lock().unwrap().clone();
            if !f.is_empty() && user.contains(&f) {
                anyhow::bail!("AI gateway: model not available");
            }
        }
        DemoAi.complete(system, user, schema).await
    }
}

struct Up {
    app: Arc<App>,
    base: String,
    store: Arc<Store>,
}

async fn serve(s: Settings, ai: Arc<Odd>, jira: Arc<DemoJira>) -> Up {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    let ai: Arc<dyn Ai> = Arc::new(Metered::new(ai, Arc::new(Meter::default()), 0, 0));
    app.set_analyzer(Analyzer {
        s,
        jira,
        ai,
        store: store.clone(),
        embedder: None,
    });
    let base = listen(&app).await;
    Up { app, base, store }
}

async fn listen(app: &Arc<App>) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let r = router(app.clone());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    base
}

impl Up {
    async fn get(&self, path: &str) -> Value {
        let u = format!("{}{path}", self.base);
        jira_test_assistant::http::client()
            .get(u)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn send(&self, m: &str, path: &str, b: Value) -> (u16, Value) {
        send(m, format!("{}{path}", self.base), b).await
    }
    async fn state(&self) -> String {
        let p = self.get("/api/projects/SHOP/progress").await;
        p["state"].as_str().unwrap_or("").to_string()
    }
    async fn pin(&self) {
        let pin = json!({"pin":{"key":"SHOP","name":"","pinned":true}});
        self.send("PUT", "/api/prefs", pin).await;
    }
}

async fn send(m: &str, u: String, b: Value) -> (u16, Value) {
    let r = jira_test_assistant::http::client()
        .request(m.parse().unwrap(), u)
        .json(&b)
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_crash_ends_the_job_and_the_project_goes_on() {
    let ai = Arc::new(Odd::default());
    ai.crash.store(true, SeqCst);
    let up = serve(Settings::demo(), ai.clone(), Default::default()).await;
    let start = "/api/projects/SHOP/analyze?background=true";
    assert_eq!(up.send("POST", start, json!({})).await.0, 202);
    for _ in 0..50 {
        if up.state().await != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let p = up.get("/api/projects/SHOP/progress").await;
    assert_eq!(p["state"], "failed");
    assert!(p["error"].as_str().unwrap().contains("internal error"));
    ai.crash.store(false, SeqCst);
    let (code, _) = up
        .send("POST", "/api/projects/SHOP/analyze", json!({}))
        .await;
    assert_eq!((code, up.state().await.as_str()), (200, "done"));
}

#[tokio::test]
async fn an_ai_outage_keeps_the_last_report() {
    let ai = Arc::new(Odd::default());
    let mut s = Settings::demo();
    s.ai_batch_size = 1;
    let up = serve(s, ai.clone(), Default::default()).await;
    let again = "/api/projects/SHOP/analyze?fresh=true";
    assert_eq!(up.send("POST", again, json!({})).await.0, 200);
    let good = up.get("/api/projects/SHOP/report").await;
    // the AI answers for no story: the run fails, the report stays
    *ai.fail_on.lock().unwrap() = " ".into();
    let (code, e) = up.send("POST", again, json!({})).await;
    assert_eq!((code, up.state().await.as_str()), (502, "failed"));
    assert!(
        e["detail"]
            .as_str()
            .unwrap()
            .contains("last report is kept"),
        "{e}"
    );
    assert_eq!(up.get("/api/projects/SHOP/report").await, good);
    // it fails on one story: that one keeps its earlier result
    *ai.fail_on.lock().unwrap() = "=== SHOP-1 [".into();
    let (code, r) = up.send("POST", again, json!({})).await;
    assert_eq!(code, 200, "{r}");
    let of = |r: &Value, k: &str| -> Value {
        let rows = r["requirements"].as_array().unwrap();
        rows.iter().find(|x| x["key"] == k).unwrap().clone()
    };
    let (new, old) = (of(&r, "SHOP-1"), of(&good, "SHOP-1"));
    assert_eq!(new["earlier_result"], true, "{new}");
    assert_eq!(new["coverage_score"], old["coverage_score"]);
    assert_eq!(new["category"], old["category"]);
    assert_eq!(r["categories"]["not_analysed"]["count"], 0);
    assert_eq!(of(&r, "SHOP-2")["earlier_result"], false);
    assert!(
        r["warnings"].to_string().contains("1 story"),
        "{}",
        r["warnings"]
    );
}

#[tokio::test]
async fn automatic_runs_respect_the_budget_and_cancel() {
    let mut s = Settings::demo();
    s.auto_analyze_hours = 24;
    s.ai_concurrency = 1;
    s.ai_batch_size = 1;
    let slow = || {
        Arc::new(Odd {
            delay: 200,
            ..Default::default()
        })
    };
    // cancelled by the user: not started again at the next pass
    let ai = slow();
    let up = serve(s.clone(), ai.clone(), Default::default()).await;
    up.pin().await;
    let app = up.app.clone();
    let pass = tokio::spawn(async move { scheduler_pass(&app).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(up.state().await, "running");
    up.send("POST", "/api/projects/SHOP/analyze/cancel", json!({}))
        .await;
    pass.await.unwrap().unwrap();
    assert_eq!(up.state().await, "cancelled");
    let calls = ai.calls.load(SeqCst);
    scheduler_pass(&up.app).await.unwrap();
    assert_eq!(ai.calls.load(SeqCst), calls);
    // the user can still start it
    let r = up
        .send("POST", "/api/projects/SHOP/analyze", json!({}))
        .await;
    assert_eq!(r.0, 200);
    // the budget is per interval, not per pass
    s.ai_token_budget = 1500;
    let ai = Arc::new(Odd::default());
    let up = serve(s, ai.clone(), Default::default()).await;
    up.pin().await;
    scheduler_pass(&up.app).await.unwrap();
    let p = up.get("/api/projects/SHOP/progress").await;
    assert_eq!(p["state"], "limit_reached");
    assert!(p["note"].as_str().unwrap().contains("next automatic run"));
    let calls = ai.calls.load(SeqCst);
    scheduler_pass(&up.app).await.unwrap();
    assert_eq!(ai.calls.load(SeqCst), calls);
}

#[tokio::test]
async fn accepting_a_suggestion_keeps_newer_changes_in_jira() {
    let jira = Arc::new(DemoJira::default());
    let mut s = Settings::demo();
    s.dry_run = false;
    let up = serve(s, Default::default(), jira.clone()).await;
    let sug = |field: &str, current: &str, suggested: &str| FieldSuggestion {
        issue_key: "SHOP-1".into(),
        issue_type: "Story".into(),
        field: field.into(),
        current: current.into(),
        suggested: suggested.into(),
        confidence: 90,
        status: "open".into(),
        ..Default::default()
    };
    let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let set = |c: FieldChange| {
        let jira = jira.clone();
        async move { jira.set_field("SHOP-1", &c).await.unwrap() }
    };
    let now = || async {
        let mut f = jira.search("key in (SHOP-1)", 1).await.unwrap();
        f.remove(0)
    };
    let new = [
        sug("labels", "web", "web, login"),
        sug("priority", "Medium", "Highest"),
    ];
    up.store.replace_suggestions("SHOP", &new, &[]).unwrap();
    // a colleague changes both in Jira after the check
    set(FieldChange::Labels(v(&["web", "release-blocker"]))).await;
    set(FieldChange::Priority("Low".into())).await;
    let of = |field: &str| {
        let all = up.store.suggestions("SHOP", None).unwrap();
        all.into_iter().find(|s| s.field == field).unwrap()
    };
    let apply = |id: i64| format!("/api/suggestions/{id}/apply");
    let r = up.send("POST", &apply(of("labels").id), json!({})).await.1;
    assert_eq!(r["status"], "applied", "{r}");
    assert_eq!(now().await.labels, v(&["web", "release-blocker", "login"]));
    // the priority is another one than the user saw: ask again, then change it
    let r = up
        .send("POST", &apply(of("priority").id), json!({}))
        .await
        .1;
    assert_eq!(
        (&r["status"], &r["current"]),
        (&json!("open"), &json!("Low")),
        "{r}"
    );
    assert_eq!(now().await.priority, "Low");
    up.send("POST", &apply(of("priority").id), json!({})).await;
    assert_eq!(now().await.priority, "Highest");
}

#[tokio::test]
async fn a_double_click_creates_one_execution() {
    let mut s = Settings::demo();
    s.dry_run = false;
    let up = serve(s, Default::default(), Default::default()).await;
    let ex = up.get("/api/projects/SHOP/executions/SHOP-401").await;
    let test = |i: usize| json!({"tests": [ex["tests"][i]["test"]]});
    let u = "/api/projects/SHOP/executions/SHOP-401/retest";
    let (a, b) = tokio::join!(up.send("POST", u, test(0)), up.send("POST", u, test(0)));
    let mut codes = [a.0, b.0];
    codes.sort();
    assert_eq!(codes, [200, 409], "{a:?} {b:?}");
    // again right after it: the same choice is refused, another one is not
    let r = up.send("POST", u, test(0)).await;
    assert_eq!(r.0, 409);
    assert!(r.1["detail"].as_str().unwrap().contains("SHOP-"), "{}", r.1);
    assert_eq!(up.send("POST", u, test(1)).await.0, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_preference_changes_at_once_are_both_kept() {
    let up = serve(Settings::demo(), Default::default(), Default::default()).await;
    for i in 0..100 {
        let (theme, mode) = [("dark", "lead"), ("light", "engineer")][i % 2];
        let url = format!("{}/api/prefs", up.base);
        let (a, b) = tokio::join!(
            tokio::spawn(send("PUT", url.clone(), json!({ "theme": theme }))),
            tokio::spawn(send("PUT", url, json!({ "mode": mode })))
        );
        assert_eq!((a.unwrap().0, b.unwrap().0), (200, 200));
        let p = up.get("/api/prefs").await;
        assert_eq!((&p["theme"], &p["mode"]), (&json!(theme), &json!(mode)));
    }
    let bad = json!({"theme": "dark", "mode": "chief"});
    assert_eq!(up.send("PUT", "/api/prefs", bad).await.0, 400);
    // the snow around New Year is there until it is switched off, and other changes keep that
    assert_eq!(up.get("/api/prefs").await["new_year"], json!(true));
    up.send("PUT", "/api/prefs", json!({"new_year": false}))
        .await;
    up.send("PUT", "/api/prefs", json!({"theme": "dark"})).await;
    assert_eq!(up.get("/api/prefs").await["new_year"], json!(false));
}

#[tokio::test]
async fn settings_of_another_version_cost_only_themselves() {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let saved = json!({
        "jira_base_url": "https://jira.example.com", "ai_model": "m1", "ai_batch_size": "four",
        "from_the_future": true, "ai_timeout_s": 1,
        "auto_analyze_from": "22:00", "auto_analyze_to": "06:00",
    });
    store.put_setting("ui_settings", &saved).unwrap();
    store
        .put_setting("project_prefs", &json!({"theme": "dark", "mode": 7}))
        .unwrap();
    let mut s = Settings::demo();
    s.demo_mode = false;
    let app = Arc::new(App::new(s, store.clone(), None).unwrap());
    let now = app.get().s.clone();
    assert_eq!(now.jira_base_url, "https://jira.example.com");
    assert_eq!(
        (now.ai_model.as_str(), now.auto_analyze_from.as_str()),
        ("m1", "22:00")
    );
    assert_eq!(app.prefs().theme, "dark");
    let up = Up {
        base: listen(&app).await,
        app,
        store,
    };
    let left: Vec<String> =
        serde_json::from_value(up.get("/api/settings").await["left_out"].clone()).unwrap();
    assert_eq!(left, ["ai_batch_size", "ai_timeout_s", "from_the_future"]);
    // saving one setting keeps the others, and a copy of what was left out
    let r = up
        .send(
            "PUT",
            "/api/settings",
            json!({"output_language": "Turkish"}),
        )
        .await;
    assert_eq!(r.0, 200, "{}", r.1);
    let v = up.store.get_setting("ui_settings").unwrap().unwrap();
    assert_eq!(v["jira_base_url"], "https://jira.example.com");
    assert_eq!(v["output_language"], "Turkish");
    assert_eq!(
        up.store.get_setting("ui_settings_unused").unwrap().unwrap(),
        saved
    );
    assert_eq!(up.get("/api/settings").await["left_out"], json!([]));
}
