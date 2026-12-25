//! Diagnostics: what each task did, what went wrong, and a report without texts of the projects.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::DemoAi;
use jira_test_assistant::diagnostics::log;
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// The demo AI, which counts and can stop working or crash.
#[derive(Default)]
struct Counted {
    calls: AtomicUsize,
    down: AtomicBool,
    crash: AtomicBool,
}

#[async_trait]
impl Ai for Counted {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        self.calls.fetch_add(1, SeqCst);
        if self.crash.load(SeqCst) {
            panic!("a bug in a step");
        }
        if self.down.load(SeqCst) {
            anyhow::bail!("https://ai.acme.example/v1 answered 502 Bad Gateway for Zorblax");
        }
        DemoAi.complete(system, user, schema).await
    }
}

struct Client {
    http: reqwest::Client,
    base: String,
    store: Arc<Store>,
    ai: Arc<Counted>,
    app: Arc<App>,
}

impl Client {
    async fn start() -> Client {
        log::start();
        let store = Arc::new(Store::open(":memory:").unwrap());
        let app = Arc::new(App::new(Settings::demo(), store.clone(), None).unwrap());
        let ai = Arc::new(Counted::default());
        let a = app.get();
        app.set_analyzer(Analyzer {
            s: a.s.clone(),
            jira: a.jira.clone(),
            ai: Arc::new(Metered::new(ai.clone(), Arc::new(Meter::default()), 0, 0)),
            store: store.clone(),
            embedder: a.embedder.clone(),
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let served = router(app.clone());
        tokio::spawn(async move { axum::serve(l, served).await.unwrap() });
        let c = Client {
            http: jira_test_assistant::http::client(),
            base,
            store,
            ai,
            app,
        };
        for (key, name) in [("SHOP", "Demo Web Shop"), ("KIOSK", "Demo Store Kiosk")] {
            let pin = json!({"pin": {"key": key, "name": name, "pinned": true}});
            c.send("PUT", "/api/prefs", pin).await;
        }
        c
    }

    async fn try_send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let r = self
            .http
            .request(method.parse().unwrap(), format!("{}{path}", self.base))
            .json(&body);
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self.try_send(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {v}");
        v
    }

    async fn get(&self, path: &str) -> Value {
        self.send("GET", path, json!({})).await
    }

    /// Start a job of the Portfolio; its last state.
    async fn run(&self, body: Value) -> Value {
        self.send("POST", "/api/portfolio/run", body).await;
        for _ in 0..400 {
            let p = self.get("/api/portfolio/progress").await;
            if p["state"] != "running" {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the job did not finish");
    }

    /// SHOP is a product, which these projects use.
    async fn relate(&self, users: &[&str]) {
        let item =
            |id: &str, kind: &str| json!({"id": id, "name": id, "kind": kind, "project": id});
        let uses = |id: &&str| json!({"from": id, "to": "SHOP", "kind": "uses", "version": "2.3"});
        let mut items = vec![item("SHOP", "product")];
        items.extend(users.iter().map(|id| item(id, "project")));
        let relations: Vec<Value> = users.iter().map(uses).collect();
        let map = json!({"items": items, "relations": relations});
        self.send("PUT", "/api/portfolio", map).await;
    }

    async fn compared() -> Client {
        let c = Client::start().await;
        c.run(json!({})).await;
        c.relate(&["KIOSK"]).await;
        let p = c.run(json!({"compare": true})).await;
        assert_eq!(p["state"], "done", "{p}");
        c
    }

    async fn report(&self, options: Value) -> String {
        let v = self.send("POST", "/api/diagnostics/report", options).await;
        v["text"].as_str().unwrap().to_string()
    }
}

fn list(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("no list: {v}"))
}

fn with<'a>(v: &'a Value, field: &str, is: &str) -> &'a Value {
    let hit = list(v).iter().find(|x| x[field] == is);
    hit.unwrap_or_else(|| panic!("no {is} in {v}"))
}

/// What a task counted.
fn n(run: &Value, of: &str, what: &str) -> u64 {
    let mut all = list(&run["facts"]).iter();
    let hit = all.find(|f| f["of"] == of && f["what"] == what);
    hit.unwrap_or_else(|| panic!("no {of}: {what} in {}", run["facts"]))["n"]
        .as_u64()
        .unwrap()
}

#[tokio::test]
async fn a_comparison_says_what_it_did() {
    let c = Client::compared().await;
    let d = c.get("/api/diagnostics").await;
    let run = &d["runs"][0];
    assert_eq!(run["name"], "Comparison of products and projects");
    assert!(["ok", "notes"].contains(&run["verdict"].as_str().unwrap()));
    let read = "Found in Jira";
    let needs = n(run, read, "Requirements");
    assert!(needs > 5, "{run}");
    assert!(n(run, read, "Capabilities") >= n(run, read, "Capabilities available"));
    assert_eq!(n(run, read, "Jira projects not read"), 0);
    let compared = n(run, "Search for similar texts", "Requirements to compare");
    assert_eq!(compared, needs);
    let result: u64 = list(&run["facts"])
        .iter()
        .filter(|f| f["of"] == "Result")
        .map(|f| f["n"].as_u64().unwrap())
        .sum();
    assert_eq!(result, needs, "{run}");
    let asked = c.ai.calls.load(SeqCst) as u64;
    assert_eq!(run["tokens"]["requests"], asked);

    // how each of them came about
    assert_eq!(d["latest"], run["id"]);
    let r = c
        .get(&format!("/api/diagnostics/results?id={}", run["id"]))
        .await;
    assert_eq!(list(&r["results"]).len() as u64, needs);
    let paths: u64 = list(&r["paths"])
        .iter()
        .map(|p| p["n"].as_u64().unwrap())
        .sum();
    assert_eq!(paths, needs);
    let first = &r["results"][0];
    assert!(first["key"].as_str().unwrap().starts_with("KIOSK-"));

    // the same again: nothing to do, and that is said
    let p = c.run(json!({"compare": true})).await;
    assert_eq!(c.ai.calls.load(SeqCst) as u64, asked);
    let told = p["findings"][0]["text"].as_str().unwrap();
    let d = c.get("/api/diagnostics").await;
    assert_eq!(d["runs"][0]["verdict"], "ok", "{}", d["runs"][0]);
    assert!(told.starts_with("Nothing was new or changed"), "{p}");

    // nothing of the projects is in a report
    let text = c.report(json!({})).await;
    for secret in ["SHOP", "KIOSK", "Kiosk", "Web Shop"] {
        assert!(!text.contains(secret), "{secret} in\n{text}");
    }
    for part in [
        "# Report of Jira Test Assistant",
        "Comparison of products and projects: worked",
        &format!("Requirements {needs}"),
        "How the results came about:",
        "Portfolio: 1 products, 1 projects",
        "(not described)",
    ] {
        assert!(text.contains(part), "{part} not in\n{text}");
    }
    let text = c.report(json!({"told": "The Kiosk is wrong"})).await;
    assert!(text.contains("The Kiosk is wrong"));

    c.send("DELETE", "/api/diagnostics", json!({})).await;
    let d = c.get("/api/diagnostics").await;
    assert!(list(&d["runs"]).is_empty());
}

#[tokio::test]
async fn a_repeated_comparison_asks_the_ai_again() {
    let c = Client::start().await;
    let pin = json!({"pin": {"key": "PORTAL", "name": "Demo Customer Portal", "pinned": true}});
    c.send("PUT", "/api/prefs", pin).await;
    c.run(json!({})).await;
    c.relate(&["KIOSK", "PORTAL"]).await;
    c.run(json!({"compare": true})).await;
    let calls = || c.ai.calls.load(SeqCst);
    let first = calls();
    let conflicts = async || {
        let d = c.get("/api/diagnostics").await;
        n(&d["runs"][0], "AI: conflicts between requests", "Questions")
    };
    let groups = conflicts().await;
    assert!(groups > 0);
    let again = json!({"compare": true, "again": true});
    c.run(again.clone()).await;
    assert_eq!(calls(), 2 * first, "everything is asked once more");
    assert_eq!(conflicts().await, groups);
    let d = c.get("/api/diagnostics").await;
    let kept = n(&d["runs"][0], "AI: comparison", "Answers kept from earlier");
    assert_eq!(kept, 0);
    c.run(again.clone()).await;
    assert_eq!(calls(), 3 * first, "also when it was repeated before");

    // one that did not get to its end goes on with the answers it has
    let level = c.app.get().s.ai_thinking.get("analysis").cloned();
    let open = json!({
        "what": {"ids": [], "family": "", "thinking": level},
        "at": jira_test_assistant::dates::stamp_exact(),
    });
    c.store.put_setting("portfolio:repeat", &open).unwrap();
    c.run(again.clone()).await;
    assert_eq!(calls(), 3 * first);
    c.run(again).await;
    assert_eq!(calls(), 4 * first, "it is finished now");
}

/// A project that was compared before asks about nothing, next to one that is new.
#[tokio::test]
async fn a_project_is_added_to_one_that_was_compared() {
    let c = Client::compared().await;
    let pin = json!({"pin": {"key": "PORTAL", "name": "Demo Customer Portal", "pinned": true}});
    c.send("PUT", "/api/prefs", pin).await;
    c.run(json!({})).await;
    c.relate(&["KIOSK", "PORTAL"]).await;
    let p = c.run(json!({"compare": true})).await;
    assert_eq!(p["state"], "done", "{p}");
    let d = c.get("/api/diagnostics").await;
    let run = &d["runs"][0];
    let asked = n(run, "Search for similar texts", "Requirements to compare");
    assert!(asked > 0 && asked < n(run, "Found in Jira", "Requirements"));
    // the rule of the user counts here as well
    let rules = json!({"all": {"by": "always"}, "items": {}});
    c.send("PUT", "/api/portfolio/available", rules).await;
    c.run(json!({"compare": true})).await;
    let d = c.get("/api/diagnostics").await;
    let of = |what| n(&d["runs"][0], "Found in Jira", what);
    assert_eq!(of("Capabilities available"), of("Capabilities"));
}

#[tokio::test]
async fn what_goes_wrong_is_recorded() {
    let c = Client::compared().await;
    // an AI server that does not answer
    c.ai.down.store(true, SeqCst);
    let p = c.run(json!({"compare": true, "again": true})).await;
    let bad = |p: &Value| list(&p["findings"]).iter().any(|f| f["level"] == "bad");
    assert!(bad(&p), "{p}");
    let d = c.get("/api/diagnostics").await;
    let run = &d["runs"][0];
    assert_eq!(run["verdict"], "failed", "{run}");
    assert!(run["tokens"]["failed_requests"].as_u64().unwrap() > 0);
    let text = c.report(json!({})).await;
    assert!(text.contains("FAILED"), "{text}");
    assert!(
        !text.contains("acme") && !text.contains("Zorblax"),
        "{text}"
    );
    assert!(text.contains("answered 502 Bad Gateway"), "{text}");

    // a fault of the app itself
    c.ai.crash.store(true, SeqCst);
    let p = c.run(json!({"compare": true, "again": true})).await;
    assert_eq!(p["state"], "failed");
    let d = c.get("/api/diagnostics").await;
    let problems = &d["runs"][0]["problems"];
    let crash = list(problems)
        .iter()
        .find(|x| x["text"] == "internal error: a bug in a step");
    let place = crash.unwrap_or_else(|| panic!("{problems}"))["place"].clone();
    assert!(place.as_str().unwrap().starts_with("tests/diagnostics.rs:"));
    c.ai.crash.store(false, SeqCst);

    // a request of the page that fails, and an error in the page
    c.ai.down.store(true, SeqCst);
    let ask = json!({"test": "SHOP-101", "actual": "The app closes"});
    let (status, v) = c
        .try_send("POST", "/api/projects/SHOP/bugs/draft", ask)
        .await;
    assert!(status >= 500, "{status} {v}");
    let d = c.get("/api/diagnostics").await;
    let during = "POST /api/projects/{key}/bugs/draft";
    assert!(
        list(&d["problems"]).iter().any(|p| p["during"] == during),
        "{}",
        d["problems"]
    );
    let error = json!({"text": "x is not a function", "at": "draw:12"});
    c.send("POST", "/api/diagnostics/page", error).await;
    let d = c.get("/api/diagnostics").await;
    let mut all = list(&d["problems"]).iter();
    assert!(
        all.any(|p| p["place"] == "page draw:12"),
        "{}",
        d["problems"]
    );
}

#[tokio::test]
async fn the_connections_are_checked_together() {
    let c = Client::start().await;
    let v = c.send("POST", "/api/diagnostics/check", json!({})).await;
    let none = with(&v["parts"], "name", "Settings for the current project");
    assert_eq!(none["ok"], Value::Null);
    let of_shop = json!({"project": "SHOP"});
    let v = c.send("POST", "/api/diagnostics/check", of_shop).await;
    let of = |name: &str| with(&v["parts"], "name", name)["ok"].clone();
    assert_eq!((of("Jira"), of("AI server")), (json!(true), json!(true)));
    assert_eq!(of("Confluence"), Value::Null);
    assert_ne!(of("Settings for the current project"), Value::Null);
    let d = c.get("/api/diagnostics").await;
    assert_eq!(d["check"], v);
    let project = with(&v["parts"], "name", "Settings for the current project");
    let mut lines = project["lines"].as_array().into_iter().flatten();
    assert!(!lines.any(|l| l.as_str().unwrap().contains(" : ")), "{v}");
    let text = c.report(json!({})).await;
    assert!(text.contains("- Jira: ok. Connected."), "{text}");
    assert!(!text.contains("SHOP"), "{text}");
}

#[tokio::test]
async fn details_are_recorded_when_asked_for() {
    let c = Client::start().await;
    let on = |on: bool| c.send("PUT", "/api/diagnostics/detailed", json!({ "on": on }));
    on(true).await;
    assert_eq!(c.get("/api/diagnostics").await["detailed"], true);
    let pin = json!({"pin": {"key": "PAY", "name": "Pay", "pinned": true}});
    c.send("PUT", "/api/prefs", pin).await;
    let v = c.get("/api/diagnostics/log").await;
    let mut lines = list(&v["lines"]).iter();
    assert!(lines.any(|l| l["place"] == "PUT /api/prefs"), "{v}");
    let text = c.report(json!({})).await;
    assert!(text.contains("PUT /api/prefs answered after"), "{text}");
    on(false).await;
    assert_eq!(c.get("/api/diagnostics").await["detailed"], false);
}
