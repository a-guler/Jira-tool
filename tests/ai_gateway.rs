//! Requests adapt to what a server refuses, answers are read wherever the server puts them, and a
//! question about several entries is asked again only for those without an answer.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use jira_test_assistant::ai::{complete_json, Ai, Entries, Gateway, Learned, Tier, TooBig};
use jira_test_assistant::ai_work::asking;
use jira_test_assistant::config::{ApiStyle, Settings};
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::models::ProjectBrief;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

/// A request: its address, headers and body.
type Asked = (String, HeaderMap, Value);
type Answer = Box<dyn Fn(&Asked, usize) -> Response + Send + Sync>;
type Shared = (Arc<Mutex<Vec<Asked>>>, Arc<Answer>);

/// A server that answers with `f`, which gets the request and how many came before it.
async fn server(
    f: impl Fn(&Asked, usize) -> Response + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Asked>>>) {
    async fn handle(
        State((seen, f)): State<Shared>,
        uri: Uri,
        headers: HeaderMap,
        body: String,
    ) -> Response {
        let body = serde_json::from_str(&body).unwrap_or(Value::Null);
        let asked = (uri.path().to_string(), headers, body);
        let mut seen = seen.lock().unwrap();
        let r = f(&asked, seen.len());
        seen.push(asked);
        r
    }
    let seen: Arc<Mutex<Vec<Asked>>> = Default::default();
    let f: Arc<Answer> = Arc::new(Box::new(f));
    let app = Router::new().fallback(handle).with_state((seen.clone(), f));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, seen)
}

fn settings(url: &str, f: impl FnOnce(&mut Settings)) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_base_url = url.into();
    s.ai_model = "m".into();
    f(&mut s);
    s
}

fn gateway(s: &Settings) -> Gateway {
    Gateway::new(s)
        .unwrap()
        .with_pause(Duration::from_millis(5))
}

fn refuse(status: u16, message: &str) -> Response {
    let body = Json(json!({"error": {"message": message, "type": "invalid_request_error"}}));
    (StatusCode::from_u16(status).unwrap(), body).into_response()
}

fn chat(text: &str) -> Response {
    Json(json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}]}))
        .into_response()
}

const BRIEF: &str = r#"{"summary": "A shop", "modules": ["Cart"]}"#;

async fn brief(ai: &dyn Ai) -> anyhow::Result<ProjectBrief> {
    complete_json(ai, "Describe it.", "The shop has a cart.").await
}

#[tokio::test]
async fn an_address_without_v1_and_a_model_of_the_responses_address() {
    let (url, seen) = server(|(path, _, body), _| match path.as_str() {
        "/v1/chat/completions" => {
            refuse(404, "This is not a chat model. Use v1/responses instead.")
        }
        "/v1/responses" if body["input"].is_array() => Json(json!({
            "status": "completed",
            "output": [
                {"type": "reasoning", "content": [{"type": "text", "text": "{thinking}"}]},
                {"type": "message", "content": [{"type": "output_text", "text": BRIEF}]}
            ],
            "usage": {"input_tokens": 50, "output_tokens": 7}
        }))
        .into_response(),
        _ => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    })
    .await;
    let ai = gateway(&settings(&url, |_| {}));
    assert_eq!(brief(&ai).await.unwrap().modules, ["Cart"]);
    let first = seen.lock().unwrap().len();
    // the second request goes the right way at once
    let (_, usage) = ai
        .complete_tier(Tier::Main, "s", "u", Some(&json!({"type": "object"})))
        .await
        .unwrap();
    assert_eq!(usage.unwrap().input, 50);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), first + 1);
    let (path, _, body) = seen.last().unwrap();
    assert_eq!(path, "/v1/responses");
    assert_eq!(body["text"]["format"]["type"], "json_schema");
    assert_eq!(ai.adapted("m").len(), 2, "{:?}", ai.adapted("m"));
}

#[tokio::test]
async fn what_leads_nowhere_ends_with_the_servers_own_words() {
    // a wrong model is not retried in other ways
    let (url, seen) = server(|_, _| refuse(404, "The model `m` does not exist")).await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let e = format!("{:#}", brief(&ai).await.unwrap_err());
    assert!(
        e.contains("404") && e.contains("The model `m` does not exist"),
        "{e}"
    );
    assert!(!e.contains('{'), "no JSON in the message: {e}");
    assert_eq!(seen.lock().unwrap().len(), 1);

    // nor a wrong key
    let (url, seen) = server(|_, _| refuse(401, "Incorrect API key provided")).await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let e = format!("{:#}", brief(&ai).await.unwrap_err());
    assert!(e.contains("Incorrect API key"), "{e}");
    assert_eq!(seen.lock().unwrap().len(), 1);

    // a web page: the address is wrong, and which one it was is said
    let (url, _) = server(|_, _| {
        (
            [("content-type", "text/html")],
            "<!doctype html><html><body>Sign in</body></html>",
        )
            .into_response()
    })
    .await;
    let ai = gateway(&settings(&url, |_| {}));
    let e = format!("{:#}", brief(&ai).await.unwrap_err());
    assert!(e.contains("web page") && e.contains(&url), "{e}");

    // a server that refuses everything without saying why is asked a few times, once
    let (url, seen) = server(|_, _| (StatusCode::BAD_REQUEST, "Bad Request").into_response()).await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let e = format!("{:#}", brief(&ai).await.unwrap_err());
    assert!(e.contains("400") && e.contains("Bad Request"), "{e}");
    let n = seen.lock().unwrap().len();
    assert!((2..=8).contains(&n), "{n}");
    brief(&ai).await.unwrap_err();
    assert_eq!(seen.lock().unwrap().len(), n + 1);
}

#[tokio::test]
async fn a_refusal_for_other_reasons_does_not_change_a_way_that_works() {
    let (url, seen) = server(|_, n| match n {
        1 => (StatusCode::BAD_REQUEST, "Bad Request").into_response(),
        _ => chat(BRIEF),
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    brief(&ai).await.unwrap();
    brief(&ai).await.unwrap_err();
    brief(&ai).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[2].2["response_format"]["type"], "json_schema");
    assert!(ai.adapted("m").is_empty());
}

#[tokio::test]
async fn an_older_anthropic_server_gets_what_it_knows() {
    let (url, seen) = server(|(path, headers, body), _| {
        if path != "/v1/messages" {
            return refuse(404, "not found");
        }
        if headers["anthropic-version"] != "2023-06-01" {
            return refuse(400, "anthropic-version: \"2026-10-21\" is not a valid version");
        }
        if body.get("fallbacks").is_some() {
            return refuse(400, "fallbacks: Extra inputs are not permitted");
        }
        if body.get("output_config").is_some() {
            return refuse(400, "output_config: Extra inputs are not permitted");
        }
        if body["max_tokens"].as_u64() > Some(8192) {
            return refuse(400, "max_tokens: 32000 > 8192, which is the maximum allowed number of output tokens for this model");
        }
        Json(json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": BRIEF}]}))
            .into_response()
    })
    .await;
    let s = settings(&url, |s| {
        s.ai_api_style = ApiStyle::Anthropic;
        s.ai_max_tokens = None;
    });
    let ai = gateway(&s);
    assert_eq!(brief(&ai).await.unwrap().summary, "A shop");
    let n = seen.lock().unwrap().len();
    assert_eq!(n, 5);
    brief(&ai).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), n + 1);
    assert_eq!(seen[n].2["max_tokens"], 8192);
}

#[tokio::test]
async fn the_answer_fits_beside_a_long_request() {
    let (url, seen) = server(|(_, _, body), _| match body["max_tokens"].as_u64() {
        Some(n) if n > 6000 => refuse(400, "This model's maximum context length is 8192 tokens. However, you requested 20100 tokens (100 in the messages, 20000 in the completion). Please reduce the length of the messages or completion."),
        _ => chat(BRIEF),
    })
    .await;
    let s = settings(&format!("{url}/v1"), |s| s.ai_max_tokens = Some(20_000));
    let ai = gateway(&s);
    let long = "word ".repeat(2000);
    let b: ProjectBrief = complete_json(&ai, "Describe it.", &long).await.unwrap();
    assert_eq!(b.summary, "A shop");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let room = seen[1].2["max_tokens"].as_u64().unwrap();
    assert!((1000..6000).contains(&room), "{room}");
}

#[tokio::test]
async fn a_text_that_is_too_long_is_sent_shorter() {
    let (url, seen) = server(|(_, _, body), _| {
        let text = body["messages"][1]["content"].as_str().unwrap_or_default();
        if text.len() > 9000 {
            return refuse(400, "prompt is too long: 9000 tokens > 4096 maximum");
        }
        chat(BRIEF)
    })
    .await;
    let meter = Arc::new(Meter::default());
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let ai = Metered::new(Arc::new(ai), meter.clone(), 0, 0);
    let long = format!("START {} END", "word ".repeat(4000));
    let b: ProjectBrief = complete_json(&ai, "Describe it.", &long).await.unwrap();
    assert_eq!(b.summary, "A shop");
    let seen = seen.lock().unwrap();
    let last = seen.last().unwrap().2["messages"][1]["content"].to_string();
    assert!(last.contains("START") && last.contains("END") && last.contains("left out"));
    // and that is not kept secret
    let v = meter.answers.view();
    assert_eq!(v["again"], 1);
    assert!(
        v["problems"][0]["why"]
            .as_str()
            .unwrap()
            .contains("too long"),
        "{v}"
    );
}

#[tokio::test]
async fn thinking_that_uses_the_whole_answer_gets_more_room_and_a_clear_message() {
    let thinks = || {
        Json(json!({"choices": [{"message": {"content": null, "reasoning_content": "Hmm"}, "finish_reason": "length"}]}))
            .into_response()
    };
    let (url, seen) = server(move |_, _| thinks()).await;
    let ai = gateway(&settings(&format!("{url}/v1"), |s| {
        s.ai_max_tokens = Some(2000)
    }));
    let e = brief(&ai).await.unwrap_err();
    assert!(e.downcast_ref::<TooBig>().is_some());
    let e = format!("{e:#}");
    assert!(
        e.contains("Max answer tokens") && e.contains("thinking"),
        "{e}"
    );
    let sent: Vec<u64> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.2["max_tokens"].as_u64().unwrap())
        .collect();
    assert_eq!(sent, [2000, 16_000, 64_000]);
}

#[tokio::test]
async fn unreadable_answers_are_counted_and_kept() {
    let (url, seen) = server(|_, n| chat(if n == 1 { BRIEF } else { "I cannot do that." })).await;
    let meter = Arc::new(Meter::default());
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let ai = Metered::new(Arc::new(ai), meter.clone(), 0, 0);
    brief(&ai).await.unwrap();
    let e = format!("{:#}", brief(&ai).await.unwrap_err());
    assert!(e.contains("could not be read"), "{e}");
    let v = meter.answers.view();
    assert_eq!((&v["again"], &v["unreadable"]), (&json!(1), &json!(1)));
    let p = v["problems"].as_array().unwrap();
    assert_eq!(p.len(), 4);
    assert_eq!(p[0]["answer"], "I cannot do that.");
    assert_eq!(
        (&p[0]["solved"], &p[3]["solved"]),
        (&json!(false), &json!(true))
    );
    // the last time without an enforced form
    let seen = seen.lock().unwrap();
    assert!(seen[3].2.get("response_format").is_some());
    assert!(seen[4].2.get("response_format").is_none());
}

// ---------------------------------------------------------------- several entries in one question

#[derive(Debug, Deserialize, JsonSchema)]
struct Marks {
    marks: Vec<Mark>,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct Mark {
    key: String,
    mark: String,
}

/// The entries a request asks about.
fn asked_for(body: &Value) -> Vec<String> {
    let text = body["messages"][1]["content"].as_str().unwrap_or_default();
    text.lines()
        .filter_map(|l| l.strip_prefix("== "))
        .map(String::from)
        .collect()
}

fn marks(keys: &[String]) -> Response {
    let l: Vec<Value> = keys
        .iter()
        .map(|k| json!({"key": k, "mark": format!("good {k}")}))
        .collect();
    chat(&json!({"marks": l}).to_string())
}

struct Result_ {
    found: BTreeMap<usize, String>,
    silent: usize,
    error: Option<String>,
}

async fn ask_about(ai: &dyn Ai, n: usize, may_omit: bool, learned: &Learned) -> Result_ {
    let q = Entries {
        ai,
        system: "Give each entry a mark.",
        head: "ENTRIES",
        entries: (1..=n)
            .map(|i| (format!("K-{i}"), format!("== K-{i}\ntext of the entry")))
            .collect(),
        learned,
        stop: &|| false,
    };
    let r = q
        .each(may_omit, |m: Marks| {
            m.marks.into_iter().map(|m| (m.key, m.mark)).collect()
        })
        .await;
    Result_ {
        found: r.found,
        silent: r.silent.len(),
        error: r.error.map(|e| format!("{e:#}")),
    }
}

#[tokio::test]
async fn entries_that_were_left_out_are_asked_for_again() {
    let (url, seen) = server(|(_, _, b), _| {
        let keys = asked_for(b);
        marks(&keys[..keys.len().div_ceil(2)])
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let r = ask_about(&ai, 8, false, &Learned::default()).await;
    assert_eq!(r.found.len(), 8);
    assert_eq!(r.found[&7], "good K-8");
    let seen = seen.lock().unwrap();
    let sizes: Vec<usize> = seen.iter().map(|r| asked_for(&r.2).len()).collect();
    assert_eq!(sizes, [8, 4, 2, 1]);
}

#[tokio::test]
async fn after_an_answer_that_left_out_entries_fewer_go_into_a_request() {
    let (url, seen) = server(|(_, _, b), _| {
        let keys = asked_for(b);
        marks(&keys[..keys.len().min(6)])
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let learned = Learned::default();
    let ask = |n: usize| {
        let (ai, learned) = (&ai, &learned);
        async move {
            let named = |i: usize| (format!("K-{i}"), String::new());
            let q = Entries {
                ai,
                system: "Give each entry a mark.",
                head: "",
                entries: (1..=n).map(named).collect(),
                learned,
                stop: &|| false,
            };
            let line = |i: &usize| format!("== K-{}\n", i + 1);
            let write = |of: &[usize]| of.iter().map(line).collect::<String>();
            q.each_whole(&write, |m: Marks| {
                m.marks.into_iter().map(|m| (m.key, m.mark)).collect()
            })
            .await
        }
    };
    let r = ask(20).await;
    assert_eq!((r.found.len(), r.again, r.ended), (20, 14, 0));
    let r = ask(12).await;
    assert_eq!(
        (r.found.len(), r.again),
        (12, 0),
        "learnt from the first time"
    );
    let seen = seen.lock().unwrap();
    let sizes: Vec<usize> = seen.iter().map(|r| asked_for(&r.2).len()).collect();
    assert_eq!(sizes, [20, 6, 6, 2, 6, 6]);
}

#[tokio::test]
async fn one_refused_entry_does_not_take_the_others_with_it() {
    let (url, _) = server(|(_, _, b), _| {
        let keys = asked_for(b);
        if keys.iter().any(|k| k == "K-3") {
            return refuse(400, "The response was filtered due to the prompt triggering the content management policy");
        }
        marks(&keys)
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let r = ask_about(&ai, 8, false, &Learned::default()).await;
    assert_eq!(r.found.len(), 7);
    assert!(!r.found.contains_key(&2));
    assert!(r.error.unwrap().contains("content management policy"));
}

#[tokio::test]
async fn requests_that_are_too_long_are_split_and_the_next_ones_start_smaller() {
    let (url, seen) = server(|(_, _, b), _| {
        let keys = asked_for(b);
        if keys.len() > 3 {
            return refuse(413, "Request Entity Too Large");
        }
        marks(&keys)
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let learned = Learned::default();
    assert_eq!(ask_about(&ai, 8, false, &learned).await.found.len(), 8);
    let first = seen.lock().unwrap().len();
    assert_eq!(ask_about(&ai, 8, false, &learned).await.found.len(), 8);
    let seen = seen.lock().unwrap();
    let refused = |r: &[Asked]| r.iter().filter(|r| asked_for(&r.2).len() > 3).count();
    assert!(refused(&seen[..first]) >= 2);
    assert_eq!(refused(&seen[first..]), 0, "learnt from the first time");
}

#[tokio::test]
async fn a_model_that_only_names_what_it_has_something_to_say_about() {
    let (url, seen) = server(|(_, _, b), _| {
        let keys = asked_for(b);
        marks(&keys.into_iter().filter(|k| k == "K-2").collect::<Vec<_>>())
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let learned = Learned::default();
    let r = ask_about(&ai, 6, true, &learned).await;
    assert_eq!((r.found.len(), r.silent, r.error), (1, 5, None));
    // asked once more about the five, and in later requests no more
    assert_eq!(seen.lock().unwrap().len(), 2);
    let r = ask_about(&ai, 6, true, &learned).await;
    assert_eq!((r.found.len(), r.silent), (1, 5));
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_server_that_is_down_is_not_asked_about_every_entry() {
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    let (url, _) = server(move |_, _| {
        count.fetch_add(1, Ordering::Relaxed);
        refuse(401, "Token expired")
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let r = ask_about(&ai, 8, false, &Learned::default()).await;
    assert!(r.found.is_empty());
    assert!(r.error.unwrap().contains("Token expired"));
    assert_eq!(n.load(Ordering::Relaxed), 1);
}

/// The app with these settings, at an address.
async fn app(s: Settings) -> String {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s, store, None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn test_connection(s: Settings) -> Value {
    let u = format!("{}/api/settings/test-ai", app(s).await);
    let r = jira_test_assistant::http::client().post(u).json(&json!({}));
    r.send().await.unwrap().json().await.unwrap()
}

#[tokio::test]
async fn the_connection_test_says_what_was_adapted_and_whether_answers_can_be_read() {
    fn answer(b: &Value, tests: &str) -> Response {
        if b.get("max_tokens").is_some() {
            return refuse(
                400,
                "Unsupported parameter: 'max_tokens'. Use 'max_completion_tokens' instead.",
            );
        }
        let sample = b.to_string().contains("TEST-1");
        chat(if sample {
            tests
        } else {
            r#"{"reply": "pong"}"#
        })
    }
    let limit = |s: &mut Settings| s.ai_max_tokens = Some(4000);
    let (url, _) = server(move |(_, _, b), _| {
        answer(b, r#"{"TEST-1": {"Priority": "high", "steps": ["a", "b"]}, "TEST-2": {"Priority": "low", "steps": "1. a\n2. b"}, "TEST-3": {"priority": "Medium", "steps": ["a"]}}"#)
    })
    .await;
    let r = test_connection(settings(&url, limit)).await;
    assert_eq!(r["ok"], true, "{r}");
    let lines: Vec<&str> = r["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        lines[0].starts_with("Model 'm' answered in ") && lines[0].ends_with("\"pong\""),
        "{r}"
    );
    assert!(
        lines[1].starts_with("Its answers can be read: 3 of 3"),
        "{r}"
    );
    assert_eq!(
        lines[2],
        "Adapted: the answer limit is sent as max_completion_tokens."
    );
    // a model that only manages the first of a list
    let (url, _) = server(move |(_, _, b), _| {
        answer(
            b,
            r#"{"tests": [{"key": "TEST-1", "priority": "High", "steps": ["a"]}]}"#,
        )
    })
    .await;
    let r = test_connection(settings(&url, limit)).await;
    assert_eq!(r["ok"], true, "{r}");
    assert!(
        r["message"]
            .as_str()
            .unwrap()
            .contains("⚠ Only 1 of 3 test cases"),
        "{r}"
    );
    // the key is wrong: this is said, not that the email is
    let (url, _) = server(|_, _| refuse(401, "Incorrect API key provided")).await;
    let r = test_connection(settings(&url, limit)).await;
    assert_eq!(r["ok"], false);
    let said = r["message"].as_str().unwrap();
    assert!(
        said.contains("rejected the API key (401)") && !said.contains("email"),
        "{said}"
    );
}

#[tokio::test]
async fn answers_that_could_not_be_read_are_listed_in_the_settings() {
    let (url, _) = server(|_, before| {
        chat(if before == 0 {
            "I need more details."
        } else {
            BRIEF
        })
    })
    .await;
    let s = settings(&url, |_| ());
    let store = Arc::new(Store::open(":memory:").unwrap());
    let a = Arc::new(App::new(s, store, None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let u = format!("http://{}/api/settings/ai-answers", l.local_addr().unwrap());
    let r = router(a.clone());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    brief(a.get().ai.as_ref()).await.unwrap();
    let v: Value = jira_test_assistant::http::client()
        .get(u)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        (&v["again"], &v["unreadable"]),
        (&json!(1), &json!(0)),
        "{v}"
    );
    let p = &v["problems"][0];
    assert_eq!(
        (&p["why"], &p["solved"]),
        (&json!("no JSON object in the answer"), &json!(true))
    );
    assert_eq!(p["answer"], "I need more details.");
}

fn stream(lines: &[Value], end: &str) -> Response {
    let mut t: String = lines.iter().map(|l| format!("data: {l}\n\n")).collect();
    t.push_str(end);
    ([("content-type", "text/event-stream")], t).into_response()
}
fn piece(text: &str) -> Value {
    json!({"choices": [{"delta": {"content": text}, "finish_reason": null}]})
}

/// An answer that breaks off is not the answer: it is asked for again.
#[tokio::test]
async fn half_a_streamed_answer_is_not_taken_for_the_answer() {
    const HALF: &str = r#"{"summary": "Half", "modules": ["Ca"#;
    let whole = || {
        stream(
            &[
                piece(BRIEF),
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ],
            "data: [DONE]\n\n",
        )
    };
    let error = |message: &str, code: Value| json!({"error": {"message": message, "code": code}});
    let sorts = [
        ("nothing more came", vec![piece(HALF)]),
        ("an error", vec![piece(HALF), error("internal", json!(500))]),
        (
            "an error without a number",
            vec![piece(HALF), error("upstream failed", json!("bad_gateway"))],
        ),
        (
            "an error in a choice",
            vec![
                piece(HALF),
                json!({"error": {"message": "lost"}, "choices": [{"delta": {"content": ""}, "finish_reason": "error"}]}),
            ],
        ),
        (
            "an event",
            vec![
                json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": HALF}}),
                json!({"type": "error", "error": {"type": "api_error", "message": "internal"}}),
            ],
        ),
    ];
    for (what, first) in sorts {
        let (url, seen) = server(move |_, n| match n {
            0 => stream(&first, ""),
            _ => whole(),
        })
        .await;
        let got = brief(&gateway(&settings(&url, |_| {}))).await.unwrap();
        assert_eq!(got.summary, "A shop", "{what}");
        assert_eq!(seen.lock().unwrap().len(), 2, "{what}");
    }
    // always half: said plainly
    let (url, seen) = server(|_, _| stream(&[piece(HALF)], "")).await;
    let e = brief(&gateway(&settings(&url, |_| {}))).await.unwrap_err();
    assert!(
        format!("{e:#}").contains("broke off in the middle"),
        "{e:#}"
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_busy_server_and_a_filter_in_a_stream() {
    let busy =
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}});
    let (url, _) = server(move |_, _| stream(&[piece("{"), busy.clone()], "")).await;
    let e = brief(&gateway(&settings(&url, |_| {}))).await.unwrap_err();
    let b = e.downcast_ref::<jira_test_assistant::ai::Busy>();
    assert_eq!(b.map(|b| b.status), Some(529), "{e:#}");

    let stopped = json!({"choices": [{"delta": {}, "finish_reason": "content_filter"}]});
    let refused = json!({"type": "message_delta", "delta": {"stop_reason": "refusal"}});
    for end in [stopped, refused] {
        let (url, seen) =
            server(move |_, _| stream(&[piece("{\"summary\": \"A"), end.clone()], "")).await;
        let e = brief(&gateway(&settings(&url, |_| {}))).await.unwrap_err();
        assert!(
            e.downcast_ref::<jira_test_assistant::ai::Declined>()
                .is_some(),
            "{e:#}"
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}

/// A server that never says that an answer is finished is believed when the answer is whole.
#[tokio::test]
async fn a_server_that_never_marks_the_end() {
    let (url, seen) = server(|_, _| stream(&[piece(BRIEF)], "")).await;
    let ai = gateway(&settings(&url, |_| {}));
    assert_eq!(brief(&ai).await.unwrap().modules, ["Cart"]);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(brief(&ai).await.unwrap().modules, ["Cart"]);
    assert_eq!(seen.lock().unwrap().len(), 4, "known from then on");
}

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct StoryDraft {
    title: String,
}

#[tokio::test]
async fn each_kind_of_work_has_its_thinking_level() {
    let set = |s: &mut Settings| {
        s.ai_thinking = [("drafts", "low"), ("checks", "medium")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
    };
    let answer = |(_, _, b): &Asked, _: usize| {
        let system = b["messages"][0]["content"].as_str().unwrap_or_default();
        let draft = system.contains("StoryDraft") || b["system"].to_string().contains("StoryDraft");
        let text = if draft { r#"{"title": "A"}"# } else { BRIEF };
        match b.get("max_tokens").is_some() {
            true => Json(
                json!({"content": [{"type": "text", "text": text}], "stop_reason": "end_turn"}),
            )
            .into_response(),
            false => chat(text),
        }
    };
    let (url, seen) = server(answer).await;
    let ai = gateway(&settings(&url, set));
    let _: StoryDraft = complete_json(&ai, "Write it.", "A cart.").await.unwrap();
    brief(&ai).await.unwrap();
    let check = ai.complete("s", "u", None);
    asking("FieldReview", check).await.unwrap();
    let levels = |field: fn(&Value) -> &Value| -> Vec<Value> {
        let seen = std::mem::take(&mut *seen.lock().unwrap());
        seen.iter().map(|(_, _, b)| field(b).clone()).collect()
    };
    let sent = levels(|b| &b["reasoning_effort"]);
    assert_eq!(sent, [json!("low"), Value::Null, json!("medium")]);

    // the Anthropic format thinks a lot unless told otherwise
    let ai = gateway(&settings(&url, |s| {
        set(s);
        s.ai_api_style = ApiStyle::Anthropic;
    }));
    let _: StoryDraft = complete_json(&ai, "Write it.", "A cart.").await.unwrap();
    brief(&ai).await.unwrap();
    let sent = levels(|b| &b["output_config"]["effort"]);
    assert_eq!(sent, [json!("low"), json!("high")]);

    // a field given by hand wins
    let ai = gateway(&settings(&url, |s| {
        set(s);
        s.ai_extra_body = json!({"reasoning_effort": "minimal"})
            .as_object()
            .unwrap()
            .clone();
    }));
    let _: StoryDraft = complete_json(&ai, "Write it.", "A cart.").await.unwrap();
    assert_eq!(levels(|b| &b["reasoning_effort"]), [json!("minimal")]);
}

#[tokio::test]
async fn a_model_without_thinking_levels_is_asked_without() {
    let (url, seen) = server(|(_, _, b), _| match b.get("reasoning_effort") {
        Some(_) => refuse(
            400,
            "Unrecognized request argument supplied: reasoning_effort",
        ),
        None => chat(BRIEF),
    })
    .await;
    let ai = gateway(&settings(&url, |s| {
        s.ai_thinking = [("analysis".to_string(), "high".to_string())].into();
    }));
    brief(&ai).await.unwrap();
    brief(&ai).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert!(ai.adapted("m").join(" ").contains("reasoning_effort"));
}

/// Some gateways know the level as "reasoning". One that minds that too is asked without a level,
/// also when it does not say what it minds.
#[tokio::test]
async fn the_thinking_level_is_sent_in_its_other_form() {
    for knows_it in [true, false] {
        let (url, seen) = server(move |(_, _, b), _| {
            if b.get("reasoning_effort").is_some() {
                return refuse(
                    400,
                    "Unrecognized request argument supplied: reasoning_effort",
                );
            }
            match b.get("reasoning") {
                Some(_) if !knows_it => refuse(400, "Bad request"),
                _ => chat(BRIEF),
            }
        })
        .await;
        let ai = gateway(&settings(&url, thinks_high));
        brief(&ai).await.unwrap();
        brief(&ai).await.unwrap();
        let seen = seen.lock().unwrap();
        let last = &seen.last().unwrap().2;
        assert_eq!(seen.len(), if knows_it { 3 } else { 4 });
        assert_eq!(last["reasoning"]["effort"] == "high", knows_it, "{last}");
    }
}

/// With the thinking level High for everything.
fn thinks_high(s: &mut Settings) {
    s.ai_thinking = [("analysis".to_string(), "high".to_string())].into();
}

#[tokio::test]
async fn a_thinking_level_the_server_does_not_know_is_replaced_by_the_nearest() {
    let (url, seen) = server(|(_, _, b), _| match b["reasoning_effort"].as_str() {
        Some("high") => refuse(
            400,
            "reasoning_effort: Input should be 'low' or 'medium', got 'high'",
        ),
        _ => chat(BRIEF),
    })
    .await;
    let ai = gateway(&settings(&url, thinks_high));
    brief(&ai).await.unwrap();
    brief(&ai).await.unwrap();
    let seen = seen.lock().unwrap();
    let sent: Vec<_> = seen.iter().map(|r| &r.2["reasoning_effort"]).collect();
    assert_eq!(sent, ["high", "medium", "medium"]);
}

#[tokio::test]
async fn a_gateway_that_has_to_be_told_to_pass_the_thinking_level_on() {
    let (url, seen) = server(|(_, _, b), _| {
        if b.get("reasoning_effort").is_some() && b.get("allowed_openai_params").is_none() {
            return refuse(400, "litellm.UnsupportedParamsError: openai does not support parameters: ['reasoning_effort'], for model=m. If you want to use these params dynamically send allowed_openai_params=['reasoning_effort'] in your request.");
        }
        chat(BRIEF)
    })
    .await;
    let ai = gateway(&settings(&url, thinks_high));
    brief(&ai).await.unwrap();
    brief(&ai).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[2].2["reasoning_effort"], "high");
    assert_eq!(
        seen[2].2["allowed_openai_params"],
        json!(["reasoning_effort"])
    );
}

#[tokio::test]
async fn one_refusal_does_not_end_a_thinking_level_that_worked() {
    // the second request is refused for another reason, with the request in the message
    let (url, seen) = server(|_, n| match n {
        1 => refuse(400, "Upstream error. Request: {'reasoning_effort': 'high'}"),
        _ => chat(BRIEF),
    })
    .await;
    let ai = gateway(&settings(&url, thinks_high));
    for _ in 0..3 {
        brief(&ai).await.unwrap();
    }
    {
        let seen = seen.lock().unwrap();
        let sent: Vec<_> = seen.iter().map(|r| &r.2["reasoning_effort"]).collect();
        assert_eq!(
            sent,
            [&json!("high"), &json!("high"), &Value::Null, &json!("high")]
        );
    }

    // refused again and again: the server has changed
    let (url, seen) = server(|(_, _, b), n| match b.get("reasoning_effort") {
        Some(_) if n > 0 => refuse(400, "Unrecognized request argument: reasoning_effort"),
        _ => chat(BRIEF),
    })
    .await;
    let ai = gateway(&settings(&url, thinks_high));
    for _ in 0..7 {
        brief(&ai).await.unwrap();
    }
    assert_eq!(seen.lock().unwrap().len(), 11, "four times refused");
}

#[tokio::test]
async fn long_answers_that_break_off_are_asked_for_in_halves() {
    let (url, seen) = server(|(_, _, b), _| {
        let keys = asked_for(b);
        match keys.len() > 6 {
            true => stream(&[piece(r#"{"marks": [{"key": "K-1", "ma"#)], ""),
            false => marks(&keys),
        }
    })
    .await;
    let ai = gateway(&settings(&format!("{url}/v1"), |_| {}));
    let r = ask_about(&ai, 12, false, &Learned::default()).await;
    assert_eq!((r.found.len(), r.error), (12, None));
    let seen = seen.lock().unwrap();
    let sizes: Vec<usize> = seen.iter().map(|r| asked_for(&r.2).len()).collect();
    assert_eq!(sizes, [12, 12, 12, 6, 6]);
}
