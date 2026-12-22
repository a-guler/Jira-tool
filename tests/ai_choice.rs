//! Which model answers: one for each kind of work, a backup model while another one is not
//! available, two models side by side; what is known about a server after a restart; and how much
//! the AI is used.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use jira_test_assistant::ai::{complete_json, Ai, Gateway, Light};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::{JsonMode, Settings};
use jira_test_assistant::demo::DemoJira;
use jira_test_assistant::fit;
use jira_test_assistant::learnt::Memory;
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::models::ProjectBrief;
use jira_test_assistant::privacy::SentLog;
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::settings::build_backends;
use jira_test_assistant::store::Store;

type Seen = Arc<Mutex<Vec<Value>>>;
type Answer = Box<dyn Fn(&Value, usize) -> Response + Send + Sync>;

/// A server that answers with `f`, which gets the request and how many came before it.
async fn server(f: impl Fn(&Value, usize) -> Response + Send + Sync + 'static) -> (String, Seen) {
    async fn handle(
        State((seen, f)): State<(Seen, Arc<Answer>)>,
        Json(body): Json<Value>,
    ) -> Response {
        let mut seen = seen.lock().unwrap();
        let r = f(&body, seen.len());
        seen.push(body);
        r
    }
    let seen: Seen = Default::default();
    let f: Arc<Answer> = Arc::new(Box::new(f));
    let app = Router::new().fallback(handle).with_state((seen.clone(), f));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, seen)
}

/// The models that were asked since the last time.
fn asked(seen: &Seen) -> Vec<String> {
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    seen.iter()
        .map(|b| b["model"].as_str().unwrap().to_string())
        .collect()
}

fn settings(url: &str) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_base_url = url.into();
    s.ai_model = "m".into();
    s
}

fn metered(s: &Settings) -> (Metered, Arc<Meter>) {
    let g = Gateway::new(s).unwrap();
    let g = g.with_pause(Duration::from_millis(2));
    let m = Arc::new(Meter::default());
    (Metered::new(Arc::new(g), m.clone(), 0, 0), m)
}

fn refuse(status: u16, message: &str) -> Response {
    let body = Json(json!({"error": {"message": message}}));
    (StatusCode::from_u16(status).unwrap(), body).into_response()
}
fn busy(seconds: u32) -> Response {
    let body = Json(json!({"error": {"message": "Rate limit reached"}}));
    let wait = [("retry-after", seconds.to_string())];
    (StatusCode::TOO_MANY_REQUESTS, wait, body).into_response()
}
fn chat(text: &str) -> Response {
    let c = json!({"message": {"content": text}, "finish_reason": "stop"});
    let usage = json!({"prompt_tokens": 500, "completion_tokens": 20});
    Json(json!({"choices": [c], "usage": usage})).into_response()
}

const BRIEF: &str = r#"{"summary": "A shop", "modules": ["Cart"], "user_roles": ["Buyer"], "key_risks": ["Payment"], "known_problems": []}"#;
async fn brief(ai: &dyn Ai) -> anyhow::Result<ProjectBrief> {
    complete_json(ai, "Describe it.", "The shop has a cart.").await
}

#[derive(Debug, Deserialize, JsonSchema)]
struct StoryDraft {
    #[allow(dead_code)]
    title: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct Readiness {
    #[allow(dead_code)]
    ready: String,
}

#[tokio::test]
async fn each_kind_of_work_has_its_model() {
    let (url, seen) = server(|b, _| {
        let system = b["messages"][0]["content"].as_str().unwrap();
        chat(match system {
            s if s.contains("StoryDraft") => r#"{"title": "A"}"#,
            s if s.contains("Readiness") => r#"{"ready": "yes"}"#,
            _ => BRIEF,
        })
    })
    .await;
    let ask = async |s: &Settings| {
        let (ai, _) = metered(s);
        brief(&ai).await.unwrap();
        let _: StoryDraft = complete_json(&ai, "Write.", "A cart.").await.unwrap();
        let _: Readiness = complete_json(&ai, "Check.", "A cart.").await.unwrap();
        brief(&Light(&ai)).await.unwrap();
        asked(&seen)
    };
    let mut s = settings(&url);
    assert_eq!(ask(&s).await, ["m", "m", "m", "m"]);
    let of = [("drafts", "large"), ("checks", "small")];
    s.ai_models = of.map(|(k, v)| (k.into(), v.into())).into();
    assert_eq!(ask(&s).await, ["m", "large", "small", "m"]);
    s.ai_models.insert("analysis".into(), "deep".into());
    assert_eq!(ask(&s).await, ["deep", "large", "small", "deep"]);
    s.ai_light_model = "light".into();
    assert_eq!(ask(&s).await, ["deep", "large", "small", "light"]);
}

#[tokio::test]
async fn the_backup_model_answers_when_another_is_not_available() {
    // (what the model says, whether another model can help, why)
    type Case = (fn() -> Response, bool, &'static str);
    let cases: [Case; 5] = [
        (
            || refuse(404, "The model `m` does not exist"),
            true,
            "is not available",
        ),
        (
            || refuse(403, "This key may not use model m"),
            true,
            "is not available",
        ),
        (
            || refuse(402, "Budget has been exceeded"),
            true,
            "has used up its quota",
        ),
        (|| busy(300), true, "is busy"),
        // no model gets anywhere without a key
        (|| refuse(401, "Invalid API key"), false, ""),
    ];
    for (says, helps, why) in cases {
        let (url, seen) = server(move |b, _| match b["model"] == "m" {
            true => says(),
            false => chat(BRIEF),
        })
        .await;
        let mut s = settings(&url);
        s.ai_backup_model = "spare".into();
        let (ai, meter) = metered(&s);
        let (r, notes) = fit::watch(brief(&ai)).await;
        if !helps {
            assert!(format!("{:#}", r.unwrap_err()).contains("API key"));
            assert_eq!(asked(&seen), ["m"]);
            assert_eq!(notes.backup(), "");
            continue;
        }
        assert_eq!(r.unwrap().summary, "A shop", "{why}");
        assert_eq!(asked(&seen), ["m", "spare"], "{why}");
        let told = format!("Answered by the backup model spare: m {why}.");
        assert_eq!(notes.backup(), told);
        // the other one is left alone for a while
        brief(&ai).await.unwrap();
        assert_eq!(asked(&seen), ["spare"], "{why}");
        assert_eq!(meter.totals().backup_requests, 2);
    }
}

#[tokio::test]
async fn a_short_wait_needs_no_backup_model() {
    let (url, seen) = server(|_, n| if n == 0 { busy(0) } else { chat(BRIEF) }).await;
    let mut s = settings(&url);
    s.ai_backup_model = "spare".into();
    let (ai, _) = metered(&s);
    brief(&ai).await.unwrap();
    assert_eq!(asked(&seen), ["m", "m"]);
}

#[tokio::test]
async fn without_any_answer_the_first_reason_is_said() {
    let (url, seen) = server(|b, _| match b["model"] == "m" {
        true => refuse(404, "The model `m` does not exist"),
        false => refuse(500, "out of memory"),
    })
    .await;
    let mut s = settings(&url);
    s.ai_backup_model = "spare".into();
    let (ai, meter) = metered(&s);
    let why = format!("{:#}", brief(&ai).await.unwrap_err());
    assert!(why.contains("does not know the model \"m\""), "{why}");
    assert_eq!(asked(&seen)[..2], ["m", "spare"]);
    assert_eq!(meter.totals().backup_requests, 0);
}

/// Refuses two things of a request, one after the other.
fn picky(b: &Value) -> Response {
    if b["response_format"]["type"] == "json_schema" {
        return refuse(400, "response_format json_schema is not supported");
    }
    if b.get("prompt_cache_key").is_some() {
        return refuse(400, "Unrecognized request argument: prompt_cache_key");
    }
    chat(BRIEF)
}

#[tokio::test]
async fn what_a_server_refuses_is_known_after_a_restart() {
    let (url, seen) = server(|b, _| picky(b)).await;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let mut s = settings(&url);
    s.ai_json_mode = JsonMode::Schema;
    let started = |s: &Settings| {
        let g = Gateway::new(s).unwrap();
        g.with_memory(&Memory::new(store.clone()))
    };
    brief(&started(&s)).await.unwrap();
    assert_eq!(asked(&seen).len(), 3);
    let again = started(&s);
    assert_eq!(again.adapted("m").len(), 2, "{:?}", again.adapted("m"));
    brief(&again).await.unwrap();
    assert_eq!(asked(&seen).len(), 1);
    // another model of the server, and the same one with other settings
    s.ai_model = "other".into();
    brief(&started(&s)).await.unwrap();
    assert_eq!(asked(&seen).len(), 3);
    s.ai_model = "m".into();
    s.ai_json_mode = JsonMode::Object;
    brief(&started(&s)).await.unwrap();
    assert_eq!(asked(&seen).len(), 2);
}

#[tokio::test]
async fn questions_at_the_same_time_do_not_all_find_out() {
    let (url, seen) = server(|b, _| picky(b)).await;
    let mut s = settings(&url);
    s.ai_json_mode = JsonMode::Schema;
    let g = Gateway::new(&s).unwrap();
    let g = g.with_pause(Duration::from_secs(5));
    let all = futures::future::join_all((0..8).map(|_| brief(&g))).await;
    assert!(all.iter().all(Result::is_ok));
    assert_eq!(asked(&seen).len(), 8 + 2);
}

#[tokio::test]
async fn the_usage_is_kept_by_feature_and_model() {
    let (url, _) = server(|b, n| match (n, b["model"].as_str()) {
        (0, _) => chat("I cannot do that."),
        (_, Some("m")) => chat(BRIEF),
        _ => refuse(404, "The model does not exist"),
    })
    .await;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let sent = Arc::new(SentLog::new(store.clone()));
    let mut s = settings(&url);
    s.ai_models.insert("drafts".into(), "gone".into());
    let (_, ai) = build_backends(&s, &Arc::new(DemoJira::default()), &sent).unwrap();
    brief(ai.as_ref()).await.unwrap();
    let r: anyhow::Result<StoryDraft> = complete_json(ai.as_ref(), "Write.", "A cart.").await;
    r.unwrap_err();
    let v = jira_test_assistant::usage::view(&store, 1).unwrap();
    let row = |f: &str| {
        let all = v["rows"].as_array().unwrap();
        all.iter().find(|r| r["feature"] == f).unwrap().clone()
    };
    let b = row("Project brief");
    assert_eq!((&b["model"], &b["requests"]), (&json!("m"), &json!(2)));
    assert_eq!((&b["unread"], &b["failed"]), (&json!(1), &json!(0)));
    assert_eq!((&b["input"], &b["output"]), (&json!(1000), &json!(40)));
    let d = row("Story draft");
    assert_eq!((&d["model"], &d["failed"]), (&json!("gone"), &json!(1)));
}

/// Finds every criterion covered (`good`) or none.
fn verdicts(b: &Value, good: bool) -> Response {
    let user = b["messages"][1]["content"].as_str().unwrap();
    let story = user.split("\n=== ").nth(1).unwrap();
    let key = story.split(' ').next().unwrap();
    let test = story.split("\n  - ").nth(1).unwrap_or_default();
    let test = test.split(':').next().unwrap();
    let ids = (1..=9).filter(|i| story.contains(&format!("C{i}. ")));
    let verdict = if good && !test.is_empty() {
        "covered"
    } else {
        "missing"
    };
    let tests = if good { vec![test] } else { vec![] };
    let criteria: Vec<Value> = ids
        .map(|i| json!({"id": format!("C{i}"), "text": "", "verdict": verdict, "tests": tests}))
        .collect();
    let gap = json!({"key": key, "criteria": criteria, "coverage_score": 50,
        "missing_scenarios": ["A wrong password"], "suggested_tests": []});
    chat(&json!({ "stories": [gap] }).to_string())
}

#[tokio::test]
async fn two_models_get_the_same_stories() {
    let (url, seen) = server(|b, _| match b["model"].as_str() {
        Some("a") => verdicts(b, true),
        Some("b") => verdicts(b, false),
        _ => refuse(404, "The model does not exist"),
    })
    .await;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let sent = Arc::new(SentLog::new(store.clone()));
    let demo = Arc::new(DemoJira::default());
    let s = settings(&url);
    let client = |m: &str| {
        let ai = build_backends(&s.only_model(m), &demo, &sent).unwrap().1;
        (m.to_string(), ai)
    };
    let a = Analyzer {
        s: s.clone(),
        jira: demo.clone(),
        ai: client("a").1,
        store: store.clone(),
        embedder: None,
    };
    let t = Tracker::new("ai-compare:SHOP");
    let two = [client("a"), client("b")];
    let r = a.compare_models("SHOP", &two, &[], &t).await.unwrap();
    assert_eq!(r["stories"].as_array().unwrap().len(), 3);
    assert_eq!((t.snapshot().done, t.snapshot().failed), (6, 0));
    let models = asked(&seen);
    assert_eq!(models, ["a", "a", "a", "b", "b", "b"]);
    let (x, y) = (&r["models"][0], &r["models"][1]);
    assert_eq!((&x["answered"], &x["scenarios"]), (&json!(3), &json!(3)));
    assert_eq!(x["criteria"], y["criteria"]);
    assert_eq!(x["output_tokens"], 60);
    // they never say the same about a criterion of a story with tests
    let judged = r["judged_by_both"].as_u64().unwrap();
    assert!(judged > 3 && r["same"].as_u64().unwrap() < judged, "{r}");
    let first = &r["stories"][0]["answers"];
    assert_eq!(first[0]["answer"]["coverage_score"], 100);
    assert_eq!(first[1]["answer"]["coverage_score"], 0);
    assert_eq!(a.last_comparison("SHOP").unwrap().unwrap(), r);
    // nothing of it is used elsewhere
    assert!(store.latest_report("SHOP").unwrap().is_none());
    assert!(store.list_drafts("SHOP", None).unwrap().is_empty());

    // stories by name; a model that is not there
    let two = [client("a"), client("gone")];
    let named = ["shop-2".to_string()];
    let r = a.compare_models("SHOP", &two, &named, &t).await.unwrap();
    assert_eq!(r["stories"][0]["key"], "SHOP-2");
    assert_eq!(r["models"][1]["answered"], 0);
    let why = r["stories"][0]["answers"][1]["error"].as_str().unwrap();
    assert!(why.contains("does not know the model"), "{why}");
    let named = ["SHOP-999".to_string()];
    let e = a.compare_models("SHOP", &two, &named, &t).await;
    assert!(e.unwrap_err().to_string().contains("SHOP-999"));
}

async fn start(s: Settings) -> (String, reqwest::Client) {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s, store, None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    (base, jira_test_assistant::http::client())
}

#[tokio::test]
async fn comparison_and_usage_on_the_page() {
    let (base, c) = start(Settings::demo()).await;
    let at = format!("{base}/api/projects/SHOP/ai-compare");
    let post = |v: Value| c.post(&at).json(&v).send();
    assert_eq!(
        post(json!({"models": ["a", " a"]})).await.unwrap().status(),
        400
    );
    let r = post(json!({"models": ["a", "b"]})).await.unwrap();
    assert_eq!(r.status(), 202);
    let get = async |p: &str| -> Value {
        let r = c.get(format!("{base}{p}")).send().await.unwrap();
        r.json().await.unwrap()
    };
    let mut p = Value::Null;
    for _ in 0..200 {
        p = get("/api/projects/SHOP/ai-compare/progress").await;
        if p["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(p["state"], "done", "{p}");
    assert_eq!(p["note"], "Compared a and b.");
    let r = get("/api/projects/SHOP/ai-compare").await;
    assert_eq!(r["models"][0]["answered"], 3, "{r}");
    assert_eq!(r["same"], r["judged_by_both"]);
    let u = get("/api/ai/usage?days=7").await;
    let row = &u["rows"][0];
    assert_eq!(
        (&row["feature"], &row["project"]),
        (&json!("Story analysis"), &json!("SHOP"))
    );
    assert_eq!(row["requests"], 6);
}

#[tokio::test]
async fn the_connection_test_asks_every_model() {
    let (url, _) = server(|b, _| {
        if b["model"] == "gone" {
            return refuse(404, "The model `gone` does not exist");
        }
        let system = b["messages"][0]["content"].as_str().unwrap();
        chat(match system.contains("TryOut") {
            false => r#"{"reply": "pong"}"#,
            true => {
                r#"{"tests": [{"key": "TEST-1", "priority": "High", "steps": ["a", "b"]},
                {"key": "TEST-2", "priority": "High", "steps": ["a", "b"]},
                {"key": "TEST-3", "priority": "Low", "steps": ["a", "b"]}]}"#
            }
        })
    })
    .await;
    let mut s = settings(&url);
    s.ai_pictures = "no".into();
    let (base, c) = start(s).await;
    let test = async |v: Value| -> Value {
        let at = format!("{base}/api/settings/test-ai");
        let r = c.post(at).json(&v).send().await.unwrap();
        r.json().await.unwrap()
    };
    let r = test(json!({"ai_models": {"drafts": "d", "checks": "m"}, "ai_backup_model": "spare"}));
    let r = r.await;
    assert_eq!(r["ok"], true, "{r}");
    let lines: Vec<&str> = r["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|l| l.contains("answered in"))
        .collect();
    let starts = [
        "Model 'm' ",
        "Model for drafts 'd' ",
        "Backup model 'spare' ",
    ];
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().zip(starts).all(|(l, s)| l.starts_with(s)));
    let r = test(json!({"ai_backup_model": "gone"})).await;
    assert_eq!(r["ok"], false);
    let said = r["message"].as_str().unwrap();
    assert!(said.contains("Model 'm' answered in"), "{said}");
    assert!(said.contains("Backup model 'gone' failed"), "{said}");
}
