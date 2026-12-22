//! What each AI feature does when the AI does not answer: with no answer at all the job fails,
//! says why, and the earlier results stay; with some answers missing the rest counts, and the
//! note says how many are missing and why.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::{Ai, Declined};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

const WHY: &str = "AI gateway returned 503: the model is being replaced";

/// The demo AI, as long as it is there.
#[derive(Default)]
struct Flaky {
    /// It gives no answer about requests with one of these texts ("" = none at all).
    out: Mutex<Vec<String>>,
}

#[async_trait]
impl Ai for Flaky {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        if self
            .out
            .lock()
            .unwrap()
            .iter()
            .any(|t| user.contains(t.as_str()))
        {
            let e = anyhow::anyhow!("{WHY}");
            // a refused text: the others of the request are asked without it
            let one = !self.out.lock().unwrap()[0].is_empty();
            return Err(if one {
                e.context(Declined::ByFilter)
            } else {
                e
            });
        }
        DemoAi.complete(system, user, schema).await
    }
}

struct Up {
    base: String,
    ai: Arc<Flaky>,
    app: Arc<App>,
}

async fn serve() -> Up {
    let mut s = Settings::demo();
    s.ai_batch_size = 1;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    let ai = Arc::new(Flaky::default());
    app.set_analyzer(Analyzer {
        s,
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(Metered::new(ai.clone(), Arc::new(Meter::default()), 0, 0)),
        store,
        embedder: Some(Arc::new(jira_test_assistant::embed::DemoEmbedder)),
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/projects/SHOP", l.local_addr().unwrap());
    let router = router(app.clone());
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    Up { base, ai, app }
}

impl Up {
    /// From now on no answer about requests with one of these texts ("" = none at all).
    fn out(&self, texts: &[&str]) {
        *self.ai.out.lock().unwrap() = texts.iter().map(|t| t.to_string()).collect();
        // another model: the app asks again instead of using its saved answers
        let a = self.app.get();
        let mut s = a.s.clone();
        s.ai_model.push('+');
        self.app.set_analyzer(Analyzer {
            s,
            jira: a.jira.clone(),
            ai: a.ai.clone(),
            store: a.store.clone(),
            embedder: a.embedder.clone(),
        });
    }
    async fn send(&self, m: &str, path: &str) -> (u16, Value) {
        let r = jira_test_assistant::http::client()
            .request(m.parse().unwrap(), format!("{}{path}", self.base))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn get(&self, path: &str) -> Value {
        self.send("GET", path).await.1
    }
    /// Run a job to its end: its state, and its note or error.
    async fn job(&self, start: &str) -> (String, String) {
        let area = start.split('/').nth(1).unwrap();
        self.send("POST", start).await;
        for _ in 0..1200 {
            let p = self.get(&format!("/{area}/progress")).await;
            if p["state"] != "running" {
                let text = |k: &str| p[k].as_str().unwrap_or_default().to_string();
                return (text("state"), text("note") + &text("error"));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{start} did not end")
    }
    /// A good run, then one without any answer: it must fail and leave everything as it was.
    async fn outage(&self, start: &str, results: &str) -> Value {
        let (state, said) = self.job(start).await;
        assert_eq!(state, "done", "{said}");
        let good = self.get(results).await;
        self.out(&[""]);
        let (state, said) = self.job(start).await;
        assert_eq!(state, "failed", "{said}");
        assert!(said.contains("earlier results are kept"), "{said}");
        assert!(said.contains(WHY), "{said}");
        assert_eq!(self.get(results).await, good, "{start}");
        good
    }
}

fn of_issue(v: &Value, key: &str) -> Vec<Value> {
    let l = v.as_array().unwrap().iter();
    l.filter(|s| s["issue_key"] == key).cloned().collect()
}

#[tokio::test]
async fn the_field_check() {
    let up = serve().await;
    let good = up.outage("/review", "/suggestions").await;
    let key = good[0]["issue_key"].as_str().unwrap().to_string();
    // one issue without an answer: its earlier suggestions stay, the note names it
    up.out(&[
        &format!("{key} "),
        &format!("{key}]"),
        &format!("{key}\n"),
        &format!("{key}:"),
    ]);
    let (state, note) = up.job("/review").await;
    assert_eq!(state, "done", "{note}");
    assert!(
        note.contains("Not checked by the AI: 1.") && note.contains(WHY),
        "{note}"
    );
    assert!(
        note.contains("Their earlier suggestions are kept."),
        "{note}"
    );
    let now = up.get("/suggestions").await;
    assert_eq!(of_issue(&now, &key).len(), of_issue(&good, &key).len());
}

#[tokio::test]
async fn the_ncr_check() {
    let up = serve().await;
    let good = up.outage("/verify", "/verify").await;
    let key = good["ncrs"][0]["key"].as_str().unwrap().to_string();
    up.out(&[&key]);
    let (state, note) = up.job("/verify").await;
    assert_eq!(state, "done", "{note}");
    assert!(
        note.contains("Not checked by the AI: 1.") && note.contains(WHY),
        "{note}"
    );
}

#[tokio::test]
async fn test_sets() {
    up_and_out("/testsets/suggest", "/testsets/suggestions").await;
}

#[tokio::test]
async fn missing_stories() {
    let up = serve().await;
    let good = up.outage("/stories/find", "/stories").await;
    // only the names of the groups come back
    up.out(&["EPIC", "Epic"]);
    let (state, said) = up.job("/stories/find").await;
    assert_eq!(state, "done", "{said}");
    let now = up.get("/stories").await;
    let notes: Vec<&str> = now["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("Without an answer of the AI: ")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("Reason: ") && n.contains(WHY)),
        "{notes:?}"
    );
    // what was found before is still there
    let n = |v: &Value| v["gaps"].as_array().unwrap().len();
    assert!(n(&now) >= n(&good), "{} {}", n(&now), n(&good));
}

async fn up_and_out(start: &str, results: &str) {
    let up = serve().await;
    up.outage(start, results).await;
}

#[tokio::test]
async fn epics_and_questions() {
    for (start, results) in [
        ("/epics/suggest", "/epics"),
        ("/knowledge/questions/ask", "/knowledge"),
    ] {
        let up = serve().await;
        up.send("POST", "/analyze").await;
        let (code, v) = up.send("POST", start).await;
        assert_eq!(code, 200, "{start} {v}");
        let good = up.get(results).await;
        up.out(&[""]);
        let (code, v) = up.send("POST", start).await;
        let said = v.to_string();
        assert!(code >= 400, "{start} {said}");
        assert!(
            said.contains("earlier results are kept") && said.contains(WHY),
            "{said}"
        );
        assert_eq!(up.get(results).await, good, "{start}");
    }
}
