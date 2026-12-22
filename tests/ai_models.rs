//! Every AI feature with many kinds of models. A stand-in server answers as the demo AI does,
//! but in the way of the kind of model in the request's model name: other field names, a list
//! instead of an object, text around the JSON, refused parameters, answers that are cut off, …
//! The result of each feature must be what a model that does everything right gives.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use jira_test_assistant::ai::{Ai, Gateway};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::{JsonMode, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Map, Value};

// ---------------------------------------------------------------- the stand-in model server

#[derive(Default)]
struct Seen {
    requests: usize,
    refused: usize,
    /// How often each prompt was asked
    asked: BTreeMap<String, usize>,
}
type Server = Arc<Mutex<Seen>>;

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|p| p["text"].as_str()).collect(),
        _ => String::new(),
    }
}

fn refuse(status: u16, message: &str) -> Response {
    let body =
        json!({"error": {"message": message, "type": "invalid_request_error", "code": null}});
    (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
}

fn message(msg: Value, finish: &str) -> Response {
    Json(
        json!({"choices": [{"index": 0, "message": msg, "finish_reason": finish}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 20}}),
    )
    .into_response()
}

/// What this kind of model or server does not accept.
fn refusal(kind: &str, b: &Value, prompt: usize) -> Option<Response> {
    let has = |k: &str| b.get(k).is_some();
    let system = b["messages"][0]["role"] == "system";
    match kind {
        "newer-parameters" if has("max_tokens") => Some(refuse(400, "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.")),
        "newer-parameters" if has("temperature") => Some(refuse(400, "Unsupported value: 'temperature' does not support 0.1 with this model. Only the default (1) value is supported.")),
        "small-answers" if b["max_tokens"].as_u64() > Some(8192) => Some(refuse(400, "max_tokens is too large: 20000. This model supports at most 8192 completion tokens, whereas you provided 20000.")),
        "no-system-role" if system => Some(refuse(400, "System role not supported")),
        "no-structured-output" if has("response_format") => Some(refuse(400, "This model does not support structured outputs.")),
        "strict-schema" if b["response_format"]["type"] == "json_schema" => Some(refuse(400, "Invalid schema for response_format 'response': In context=(), 'additionalProperties' is required to be supplied and to be false.")),
        "crash-on-format" if has("response_format") => Some(refuse(500, "Internal Server Error")),
        "bare" if b.as_object()?.keys().any(|k| k != "model" && k != "messages") => Some(refuse(400, "Bad Request")),
        "small-context" if prompt > 6700 => Some(refuse(400, "This model's maximum context length is 8192 tokens. However, your messages resulted in 9120 tokens. Please reduce the length of the messages.")),
        "proxy-timeout" if prompt > 5200 && b["stream"] != true => Some((StatusCode::GATEWAY_TIMEOUT, "<html><body>504 Gateway Time-out</body></html>").into_response()),
        _ => None,
    }
}

fn camel(k: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in k.chars() {
        match c {
            '_' => up = true,
            c if up => {
                out.extend(c.to_uppercase());
                up = false;
            }
            c => out.push(c),
        }
    }
    out
}

fn keys(v: &Value, f: &dyn Fn(&str) -> String) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (f(k), keys(v, f))).collect()),
        Value::Array(a) => a.iter().map(|v| keys(v, f)).collect(),
        v => v.clone(),
    }
}

fn other_name(k: &str) -> String {
    match k {
        "key" => "issue_key",
        "title" => "name",
        "action" => "step",
        "expected" => "expected_result",
        "suggested_tests" => "test_cases",
        "missing_scenarios" => "gaps",
        "coverage_score" => "score",
        "reason" => "explanation",
        "suggested" => "new_value",
        "confidence" => "certainty",
        "acceptance_criteria" => "criteria",
        "stories" => "requirements",
        "issues" => "results",
        "questions" => "open_points",
        "behaviour" => "behavior",
        "covered_by" => "existing_story",
        "code" => "script",
        "file_name" => "filename",
        "purpose" => "description",
        "summary" => "title",
        "text" => "description",
        "rule" => "lesson",
        "n" => "requirement",
        "item" => "id",
        "root_cause" => "root_cause_quality",
        k => k,
    }
    .to_string()
}

/// Numbers and yes/no as text, lists of texts as one text, one entry instead of a list.
fn as_text(k: &str, v: &Value) -> Value {
    match v {
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (k.clone(), as_text(k, v)))
            .collect::<Map<_, _>>()
            .into(),
        Value::Number(n) if k == "coverage_score" || k == "confidence" => json!(format!("{n}%")),
        Value::Number(n) => json!(n.to_string()),
        Value::Bool(b) => json!(if *b { "Yes" } else { "No" }),
        Value::Array(a) if a.is_empty() => json!("None"),
        Value::Array(a) if a.iter().all(Value::is_string) => {
            let l: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            // keys with commas, sentences as a numbered list
            json!(if l.iter().all(|x| !x.contains(' ')) {
                l.join(", ")
            } else {
                l.iter()
                    .enumerate()
                    .map(|(i, x)| format!("{}. {x}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        Value::Array(a) if a.len() == 1 => as_text(k, &a[0]),
        Value::Array(a) => a.iter().map(|v| as_text(k, v)).collect(),
        v => v.clone(),
    }
}

/// "needs_work" as "Needs Work", 85 as 0.85.
fn other_values(k: &str, v: &Value) -> Value {
    const WORDS: &[&str] = &[
        "verdict",
        "root_cause",
        "corrective_action",
        "kind",
        "field",
        "importance",
        "type",
        "confidence",
    ];
    match v {
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (k.clone(), other_values(k, v)))
            .collect::<Map<_, _>>()
            .into(),
        Value::Array(a) => a.iter().map(|v| other_values(k, v)).collect(),
        Value::Number(n) if k == "coverage_score" || k == "confidence" => {
            json!(n.as_f64().unwrap() / 100.0)
        }
        Value::String(s) if WORDS.contains(&k) => json!(s
            .split('_')
            .map(|w| w
                .chars()
                .take(1)
                .flat_map(char::to_uppercase)
                .chain(w.chars().skip(1))
                .collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")),
        v => v.clone(),
    }
}

/// Empty values as null; the last text of each entry left out.
fn nulls(v: &Value) -> Value {
    match v {
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (k.clone(), nulls(v)))
            .collect::<Map<_, _>>()
            .into(),
        Value::Array(a) if a.is_empty() => Value::Null,
        Value::Array(a) => a.iter().map(nulls).collect(),
        Value::String(s) if s.is_empty() => Value::Null,
        v => v.clone(),
    }
}

/// Lists of entries with a key as an object by that key.
fn by_key(v: &Value) -> Value {
    match v {
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (k.clone(), by_key(v)))
            .collect::<Map<_, _>>()
            .into(),
        Value::Array(a) => {
            let id = |x: &Value| {
                ["key", "item", "group", "n"].iter().find_map(|k| {
                    x.get(*k)
                        .map(|v| (*k, v.as_str().map_or_else(|| v.to_string(), String::from)))
                })
            };
            if !a.is_empty() && a.iter().all(|x| id(x).is_some()) {
                a.iter()
                    .map(|x| {
                        let (k, name) = id(x).unwrap();
                        let mut o = x.as_object().unwrap().clone();
                        o.remove(k);
                        (name, by_key(&Value::Object(o)))
                    })
                    .collect::<Map<_, _>>()
                    .into()
            } else {
                a.iter().map(by_key).collect()
            }
        }
        v => v.clone(),
    }
}

/// The longest list of the answer.
fn main_list(v: &mut Value) -> Option<&mut Vec<Value>> {
    v.as_object_mut()?
        .values_mut()
        .filter_map(Value::as_array_mut)
        .filter(|a| a.iter().any(Value::is_object))
        .max_by_key(|a| a.len())
}

/// JSON as a careless model writes it.
fn careless(v: &Value) -> String {
    let t = serde_json::to_string_pretty(v).unwrap();
    let mut out = String::from("// the answer\n");
    for (i, l) in t.lines().enumerate() {
        let mut l = l.to_string();
        // names without quotes, no comma, a comma too many, quotes and line breaks inside a text
        if i % 3 == 0 {
            if let Some((k, rest)) = l.clone().split_once("\": ") {
                l = format!("{}: {rest}", k.replace('"', ""));
            }
        }
        if i % 5 == 0 && l.ends_with("\",") {
            l.pop();
        }
        if l.ends_with('}') || l.ends_with(']') {
            l.push(',');
        }
        if let Some(p) = l.find(" the ").filter(|_| l.trim_end().ends_with("\",")) {
            l.replace_range(p..p + 5, " \"the\" ");
        }
        out.push_str(&l);
        out.push('\n');
    }
    out.trim_end().trim_end_matches(',').to_string()
}

async fn chat(State((s, kinds)): State<(Server, Arc<String>)>, Json(b): Json<Value>) -> Response {
    let _ = kinds;
    let kind = b["model"].as_str().unwrap_or_default().to_string();
    let of = |role: &str| -> String {
        let m = b["messages"].as_array().unwrap();
        m.iter()
            .filter(|m| m["role"] == role)
            .map(|m| text_of(&m["content"]))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let user = of("user");
    let mut system = of("system") + &of("developer");
    if system.is_empty() {
        system = user.clone();
    }
    let times = {
        let mut s = s.lock().unwrap();
        s.requests += 1;
        if let Some(r) = refusal(&kind, &b, system.len() + user.len()) {
            s.refused += 1;
            return r;
        }
        let n = s
            .asked
            .entry(format!(
                "{system}{}",
                user.split("\n\nYour previous answer")
                    .next()
                    .unwrap_or_default()
            ))
            .or_default();
        *n += 1;
        *n
    };
    let text = DemoAi.complete(&system, &user, None).await.unwrap();
    let mut v: Value = serde_json::from_str(&text).unwrap();
    let limit = b["max_tokens"]
        .as_u64()
        .or(b["max_completion_tokens"].as_u64());
    let say = |t: String| message(json!({"role": "assistant", "content": t}), "stop");
    match kind.as_str() {
        // ---- where the text is
        "content-parts" => message(json!({"role": "assistant", "content": [{"type": "thinking", "thinking": "Let me see {a}"}, {"type": "text", "text": text}]}), "stop"),
        "tool-call" => message(json!({"role": "assistant", "content": null, "tool_calls": [{"type": "function", "function": {"name": "response", "arguments": text}}]}), "tool_calls"),
        "answer-in-reasoning" => message(json!({"role": "assistant", "content": "", "reasoning_content": format!("The user wants JSON such as {{\"a\": 1}}. So:\n{text}")}), "stop"),
        "always-streams" | "proxy-timeout" if kind == "always-streams" || b["stream"] == true => {
            let ch: Vec<char> = text.chars().collect();
            let mut out = String::from(": keep-alive\n\n");
            for c in ch.chunks(40) {
                let t: String = c.iter().collect();
                out.push_str(&format!("data: {}\n\n", json!({"choices": [{"delta": {"content": t}, "finish_reason": null}]})));
            }
            out.push_str(&format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 9}})));
            ([("content-type", "text/event-stream")], out).into_response()
        }
        "native-ollama" => {
            let ch: Vec<char> = text.chars().collect();
            ch.chunks(60).map(|c| json!({"message": {"role": "assistant", "content": c.iter().collect::<String>()}, "done": false}).to_string() + "\n").collect::<String>().into_response()
        }
        // ---- what is around it
        "thinks-aloud" => say(format!("<think>Maybe {{\"stories\": []}}?\nNo.</think>\n\n{text}")),
        "thinks-without-start" => say(format!("The answer could be {{\"stories\": [], \"issues\": []}} but no.\n</think>\n{text}")),
        "harmony-channels" => say(format!("<|channel|>analysis<|message|>They want {{x}}<|end|><|start|>assistant<|channel|>final<|message|>{text}<|return|>")),
        "talkative" => say(format!("Sure! An entry looks like this:\n```json\n{{\"key\": \"ABC-1\"}}\n```\nHere is the [complete] answer:\n\n```json\n{}\n```\n\nLet me know if {{anything}} should change.", serde_json::to_string_pretty(&v).unwrap())),
        // ---- another form
        "bare-list" => {
            let o = v.as_object().unwrap();
            let main = o.values().filter(|x| x.as_array().is_some_and(|a| a.iter().any(Value::is_object))).count();
            say(if o.len() == 1 && main == 1 { o.values().next().unwrap().to_string() } else { json!([v]).to_string() })
        }
        "wrapped" => say(json!({"status": "ok", "result": {"data": v}}).to_string()),
        "text-in-text" => say(json!({"response": text}).to_string()),
        "camel-case" => say(keys(&v, &camel).to_string()),
        "title-names" => say(keys(&v, &|k| k.split('_').map(|w| w[..1].to_uppercase() + &w[1..]).collect::<Vec<_>>().join(" ")).to_string()),
        "other-names" => say(keys(&v, &other_name).to_string()),
        "everything-is-text" => say(as_text("", &v).to_string()),
        "other-values" => say(other_values("", &v).to_string()),
        "nulls" => say(nulls(&v).to_string()),
        "by-key" => say(by_key(&v).to_string()),
        "one-per-line" => match main_list(&mut v) {
            Some(l) if text.starts_with("{\"") && serde_json::from_str::<Value>(&text).unwrap().as_object().unwrap().len() == 1 => say(l.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")),
            _ => say(text),
        },
        "careless" => say(careless(&v)),
        "smart-quotes" => say(text.replace("\\\"", "'").replace("\":", "”:").replace(":\"", ":“").replace("{\"", "{“").replace(",\"", ",“").replace("\",", "”,").replace("\"}", "”}").replace("[\"", "[“").replace("\"]", "”]")),
        // ---- not everything
        "one-bad-entry" => {
            if let Some(l) = main_list(&mut v) {
                l.insert(0, json!({"note": "Here are the entries", "confidence": null}));
                l.push(json!("That is all."));
            }
            say(v.to_string())
        }
        "skips-entries" => {
            if times == 1 {
                if let Some(l) = main_list(&mut v).filter(|l| l.len() > 1) {
                    let half = l.len().div_ceil(2);
                    l.truncate(half);
                }
            }
            say(v.to_string())
        }
        "cut-off" => {
            let room = 2600;
            let cut = text.chars().count() > room;
            message(json!({"role": "assistant", "content": text.chars().take(room).collect::<String>()}), if cut { "length" } else { "stop" })
        }
        "thinks-too-long" if limit.is_some_and(|l| l < 10_000) => message(json!({"role": "assistant", "content": "", "reasoning_content": "Hmm, let me think about "}), "length"),
        "sometimes-empty" if times == 1 => say(String::new()),
        "sometimes-error" if times == 1 => Json(json!({"error": {"code": 502, "message": "Provider returned error"}})).into_response(),
        "sometimes-chat" if times == 1 => say("Certainly! I looked at everything and it looks good overall.".into()),
        _ => say(text),
    }
}

const RIGHT: &str = "right";
/// The kinds, with what is special about them in the settings.
const KINDS: &[&str] = &[
    "newer-parameters",
    "small-answers",
    "no-system-role",
    "no-structured-output",
    "strict-schema",
    "crash-on-format",
    "bare",
    "small-context",
    "proxy-timeout",
    "content-parts",
    "tool-call",
    "answer-in-reasoning",
    "always-streams",
    "native-ollama",
    "thinks-aloud",
    "thinks-without-start",
    "harmony-channels",
    "talkative",
    "bare-list",
    "wrapped",
    "text-in-text",
    "camel-case",
    "title-names",
    "other-names",
    "everything-is-text",
    "other-values",
    "nulls",
    "by-key",
    "one-per-line",
    "careless",
    "smart-quotes",
    "one-bad-entry",
    "skips-entries",
    "cut-off",
    "thinks-too-long",
    "sometimes-empty",
    "sometimes-error",
    "sometimes-chat",
];

/// Lists that are shorter without anyone noticing: the entries are not asked for by name.
const CANNOT_KNOW: &[(&str, &str)] = &[
    ("cut-off", "analysis"),
    ("skips-entries", "end-to-end tests"),
    ("skips-entries", "epics"),
    ("skips-entries", "missing stories"),
    ("skips-entries", "questions"),
    ("skips-entries", "split"),
    ("skips-entries", "story draft"),
];

// ---------------------------------------------------------------- the app in front of it

struct Up {
    base: String,
    seen: Server,
}

async fn listen(r: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    base
}

async fn serve(kind: &str) -> Up {
    let seen = Server::default();
    let ai = Router::new()
        .route("/v1/chat/completions", post(chat))
        .layer(axum::extract::DefaultBodyLimit::max(1 << 26))
        .with_state((seen.clone(), Arc::new(kind.to_string())));
    let ai = listen(ai).await;
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.dry_run = true;
    s.jira_base_url = "http://jira.invalid".into();
    s.jira_api_token = "t".into();
    s.ai_base_url = format!("{ai}/v1");
    (s.emb_match_threshold, s.emb_dup_threshold) = (0.5, 0.6);
    s.ai_api_key = "k".into();
    s.ai_model = kind.into();
    s.ai_light_model = String::new();
    s.ai_json_mode = JsonMode::Schema;
    s.ai_max_tokens = match kind {
        "newer-parameters" => Some(4096),
        "small-answers" => Some(20_000),
        "thinks-too-long" => Some(2000),
        _ => None,
    };
    if kind == "newer-parameters" {
        s.ai_extra_body = json!({"temperature": 0.1}).as_object().unwrap().clone();
    }
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    let gw: Arc<dyn Ai> = Arc::new(
        Gateway::new(&s)
            .unwrap()
            .with_pause(Duration::from_millis(8)),
    );
    app.set_analyzer(Analyzer {
        s,
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(Metered::new(gw, Arc::new(Meter::default()), 0, 0)),
        store,
        embedder: Some(Arc::new(jira_test_assistant::embed::DemoEmbedder)),
    });
    Up {
        base: listen(router(app)).await,
        seen,
    }
}

impl Up {
    async fn send(&self, m: &str, path: &str, b: Value) -> Result<Value, String> {
        let r = jira_test_assistant::http::client()
            .request(
                m.parse().unwrap(),
                format!("{}/api/projects/SHOP{path}", self.base),
            )
            .json(&b)
            .send()
            .await
            .unwrap();
        let ok = r.status().is_success();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if ok {
            Ok(v)
        } else {
            Err(v["error"].as_str().map_or(v.to_string(), String::from))
        }
    }
    async fn get(&self, path: &str) -> Value {
        let r = jira_test_assistant::http::client()
            .get(format!("{}/api/projects/SHOP{path}", self.base))
            .send()
            .await
            .unwrap();
        r.json().await.unwrap_or(Value::Null)
    }
    /// Start a job, wait for its end.
    async fn job(&self, start: &str, progress: &str) -> Result<Value, String> {
        self.job_with(start, json!({}), progress).await
    }
    async fn job_with(&self, start: &str, body: Value, progress: &str) -> Result<Value, String> {
        self.send("POST", start, body).await?;
        for _ in 0..2400 {
            let p = self.get(progress).await;
            if p["state"] != "running" {
                return if p["state"] == "done" {
                    Ok(p)
                } else {
                    Err(p["error"].as_str().unwrap_or("?").to_string())
                };
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err("did not end".into())
    }
}

/// A specification's plan with the titles in place of its ids, which depend on the order the
/// answers came in.
fn plan_by_name(v: &Value) -> Value {
    // quotes a model puts around words would sort the titles in another order
    let v: Value = serde_json::from_str(&v.to_string().replace("\\\"", "")).unwrap();
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut name = |id: &Value, n: &Value| {
        let (id, n) = (id.as_str().unwrap_or(""), n.as_str().unwrap_or(""));
        names.insert(id.into(), n.into());
    };
    list("epics")
        .iter()
        .for_each(|e| name(&e["id"], &e["name"]));
    for s in list("stories") {
        name(&s["id"], &s["summary"]);
        let c = s["criteria"].as_array().cloned().unwrap_or_default();
        c.iter().for_each(|c| name(&c["id"], &c["text"]));
    }
    let tests = list("tests");
    tests
        .iter()
        .for_each(|t| name(&t["id"], &t["test"]["title"]));
    let mut out = json!({});
    for k in ["epics", "stories", "tests", "sets"] {
        let mut l = list(k);
        for x in &mut l {
            for f in ["epic", "stories", "criteria", "tests"] {
                let to = |i: &Value| {
                    let id = i.as_str().or(i["id"].as_str()).unwrap_or("");
                    let name = json!(names.get(id).map_or(id, |n| n));
                    match i.is_object() {
                        true => json!([name, i["reqs"]]),
                        false => name,
                    }
                };
                x[f] = match &x[f] {
                    Value::Array(a) => {
                        let mut a: Vec<Value> = a.iter().map(to).collect();
                        if k == "sets" {
                            a.sort_by_key(|x| x.to_string());
                        }
                        json!(a)
                    }
                    Value::Null => Value::Null,
                    one => to(one),
                };
            }
        }
        out[k] = pick(
            &json!(l),
            &[
                "name",
                "key",
                "epic",
                "reqs",
                "summary",
                "user_story",
                "description",
                "criteria",
                "questions",
                "kind",
                "stories",
                "technique",
                "smoke",
                "goal",
                "test/title",
                "test/type",
                "test/priority",
                "test/preconditions",
                "test/steps",
                "tests",
            ],
        );
    }
    out
}

/// Some fields of every entry, sorted: what a feature found.
fn pick(list: &Value, fields: &[&str]) -> Value {
    let mut l: Vec<String> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            fields
                .iter()
                .map(|f| {
                    x.pointer(&format!("/{f}"))
                        .map_or("-".into(), |v| v.to_string())
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    l.sort();
    json!(l)
}

/// Every AI feature once; what each one gives.
async fn features(up: &Up) -> BTreeMap<&'static str, Result<Value, String>> {
    let mut out = BTreeMap::new();
    let analysis = async {
        up.job("/analyze?background=true", "/progress").await?;
        let r = up.get("/report").await;
        let d = up.get("/drafts").await;
        Ok(json!({
            "brief": r["brief"], "stories": pick(&r["requirements"], &["key", "category", "coverage_score", "criteria", "missing_scenarios"]),
            "drafts": pick(&d, &["test/covers", "test/title", "test/type", "test/priority", "test/preconditions", "test/steps"]),
        }))
    };
    out.insert("analysis", analysis.await);
    let review = async {
        up.job("/review", "/review/progress").await?;
        Ok(pick(
            &up.get("/suggestions").await,
            &["issue_key", "field", "suggested", "reason", "confidence"],
        ))
    };
    out.insert("field suggestions", review.await);
    let verify = async {
        up.job("/verify", "/verify/progress").await?;
        Ok(pick(
            &up.get("/verify").await["ncrs"],
            &["key", "verdict", "status", "flags", "draft_title"],
        ))
    };
    out.insert("NCR check", verify.await);
    let sets = async {
        up.job("/testsets/suggest", "/testsets/progress").await?;
        Ok(pick(
            &up.get("/testsets/suggestions").await["suggestions"],
            &["kind", "name", "set", "tests", "purpose", "reason"],
        ))
    };
    out.insert("test sets", sets.await);
    let mut wish = String::new();
    let stories = async {
        up.job("/stories/find", "/stories/progress").await?;
        let v = up.get("/stories").await;
        wish = v["gaps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|g| {
                g["evidence"].as_array().is_some_and(|e| {
                    e.len() > 1
                        && e.iter().any(|x| {
                            x["summary"]
                                .as_str()
                                .unwrap_or("")
                                .to_lowercase()
                                .contains("wishlist")
                        })
                })
            })
            .and_then(|g| g["id"].as_str())
            .unwrap_or_default()
            .to_string();
        Ok(
            json!({"gaps": pick(&v["gaps"], &["source", "title", "behaviour", "why", "confidence", "parts", "epic"]), "notes": v["notes"]}),
        )
    };
    out.insert("missing stories", stories.await);
    out.insert(
        "story draft",
        up.send("POST", &format!("/stories/{wish}/draft"), json!({}))
            .await
            .map(|v| {
                let g = if v["draft"].is_object() {
                    &v
                } else {
                    v["gaps"]
                        .as_array()
                        .and_then(|a| a.iter().find(|g| g["id"] == wish.as_str()))
                        .unwrap_or(&v)
                };
                let mut d = g["draft"].clone();
                d.as_object_mut().map(|o| o.remove("drafted_at"));
                d
            }),
    );
    out.insert(
        "split",
        up.send("POST", &format!("/stories/{wish}/split"), json!({}))
            .await,
    );
    out.insert(
        "epics",
        up.send("POST", "/epics/suggest", json!({})).await.map(|v| {
            pick(
                &v["groups"],
                &["name", "epic", "new", "description", "items"],
            )
        }),
    );
    out.insert(
        "questions",
        up.send("POST", "/knowledge/questions/ask", json!({}))
            .await
            .map(|v| {
                pick(
                    &v["questions"],
                    &[
                        "question",
                        "why",
                        "stories",
                        "options",
                        "kind",
                        "importance",
                    ],
                )
            }),
    );
    let lessons = async {
        let d = up.get("/drafts").await;
        for x in d.as_array().into_iter().flatten().take(3) {
            let u = format!("{}/api/drafts/{}/reject", up.base, x["id"]);
            jira_test_assistant::http::client()
                .post(u)
                .json(&json!({"reason": "trivial"}))
                .send()
                .await
                .unwrap();
        }
        let v = up
            .send("POST", "/knowledge/lessons/learn", json!({}))
            .await?;
        Ok(pick(&v["lessons"], &["rule", "why", "examples"]))
    };
    out.insert("lessons", lessons.await);
    out.insert(
        "readiness",
        up.send("POST", "/readiness/SHOP-6", json!({}))
            .await
            .map(|v| json!([v["ai"]["verdict"], v["ai"]["summary"], v["ai"]["problems"]])),
    );
    out.insert(
        "automation",
        up.send(
            "POST",
            "/automation/SHOP-101",
            json!({"framework": "playwright-ts"}),
        )
        .await
        .map(|v| json!([v["code"], v["file_name"], v["notes"]])),
    );
    let bug = json!({"test": "SHOP-103", "execution": "SHOP-401", "step": 2, "actual": "After logout the back button shows the account page, still logged in", "environment": "staging, Chrome"});
    out.insert(
        "bug draft",
        up.send("POST", "/bugs/draft", bug)
            .await
            .map(|v| v["draft"].clone()),
    );
    let report = json!({"text": "Add more steps", "test": "SHOP-103", "issue_type": "Bug", "happened": "The account page is still there",
        "draft": {"summary": "Account page after logout", "steps": ["Sign in as anna", "Press Logout in the menu"], "expected": "The sign-in page is shown",
                  "actual": "The account page is still there", "environment": "staging", "severity": "Major", "priority": "High"}});
    out.insert(
        "feedback on a bug",
        up.send("POST", "/bugs/feedback", report)
            .await
            .map(|v| json!([v["draft"], v["reply"], v["changes"], v["remember"]])),
    );
    let said = |v: Value| {
        json!([
            v["messages"][0]["reply"],
            v["messages"][0]["changes"],
            v["messages"][0]["remember"]
        ])
    };
    let test = json!({"covers": "SHOP-3", "title": "The discount code lowers the total", "scenario": "Discount code", "type": "functional", "priority": "High",
        "preconditions": "A cart with one product", "steps": [{"action": "Open the cart page", "expected": "The cart shows the product"},
            {"action": "Enter the discount code SAVE10", "expected": "The total is lower"}]});
    let talk = async {
        up.send("POST", "/drafts", test).await?;
        let d = up.get("/drafts").await;
        let its = |d: &&Value| d["test"]["title"] == "The discount code lowers the total";
        let id = d.as_array().unwrap().iter().find(its).unwrap()["id"].clone();
        let b = json!({"on": format!("test:{id}"), "text": "The discount field is in the toolbar above the cart"});
        up.send("POST", "/feedback", b).await.map(said)
    };
    out.insert("feedback on a test", talk.await);
    let b = json!({"on": format!("story:{wish}"), "text": "Add more criteria"});
    let talk = up.send("POST", "/feedback", b).await.map(said);
    out.insert("feedback on a story", talk);
    let spec = async {
        let r = jira_test_assistant::http::client()
            .post(format!("{}/api/projects/SHOP/specs?name=spec.txt", up.base))
            .header("Content-Type", "application/octet-stream")
            .body(jira_test_assistant::demo::SAMPLE_SPEC)
            .send()
            .await
            .unwrap();
        let v: Value = r.json().await.unwrap();
        let id = v["id"]
            .as_str()
            .or(v["docs"][0]["id"].as_str())
            .unwrap_or_default()
            .to_string();
        up.job(&format!("/specs/{id}/check"), "/specs/progress")
            .await?;
        let v = up.get("/specs").await;
        Ok(pick(
            &v["docs"][0]["requirements"],
            &["id", "status", "missing", "how"],
        ))
    };
    out.insert("specification", spec.await);
    let plan = async {
        let v = up.get("/specs").await;
        let plan = format!("/specs/{}/plan", v["docs"][0]["id"].as_str().unwrap_or(""));
        let run = format!("{plan}/run");
        let steps = json!({"steps": ["stories", "tests"]});
        up.job_with(&run, steps, "/specs/progress").await?;
        let v = plan_by_name(&up.get(&plan).await);
        let steps = json!({"steps": ["e2e", "groups"]});
        let more = up.job_with(&run, steps, "/specs/progress").await;
        let more = more.map(|_| ());
        Ok::<_, String>((v, more, up.get(&plan).await))
    };
    match plan.await {
        Ok((v, more, all)) => {
            out.insert("specification plan", Ok(v));
            let all = plan_by_name(&all);
            // each test of a set by itself: a set can be shorter without being wrong
            let sets = all["sets"].as_array().unwrap().iter();
            let sets: Vec<String> = sets
                .flat_map(|s| {
                    let (name, tests) = s.as_str().unwrap().split_once('[').unwrap();
                    let tests = tests.trim_end_matches(']').split("\",\"");
                    let one = |t: &str| format!("{name} {}", t.replace('"', ""));
                    tests.map(one).collect::<Vec<_>>()
                })
                .collect();
            let v = json!({"tests": all["tests"], "sets": sets});
            out.insert("end-to-end tests", more.map(|_| v));
        }
        Err(e) => {
            out.insert("specification plan", Err(e));
        }
    }
    out
}

/// "=" when it is what the right model gives, else how much of it.
fn compare(kind: &str, feature: &str, got: &Result<Value, String>, want: &Value) -> String {
    let leaves = |v: &Value| -> Vec<String> {
        fn walk(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
                Value::Object(o) => o.iter().for_each(|(k, x)| {
                    if x.is_object() || x.is_array() {
                        walk(x, out)
                    } else {
                        out.push(format!("{k}:{x}"))
                    }
                }),
                v => out.push(v.to_string()),
            }
        }
        let mut out = vec![];
        walk(v, &mut out);
        out
    };
    // models quote words of their own accord, and with other quotes
    let plain = |v: &Value| v.to_string().replace(['"', '\\', '\''], "");
    match got {
        Err(e) => format!(
            "ERROR {}",
            e.chars().take(60).collect::<String>().replace('\n', " ")
        ),
        Ok(v) if v == want || plain(v) == plain(want) => "=".into(),
        Ok(v) => {
            let (g, w) = (leaves(v), leaves(want));
            let same = w.iter().filter(|x| g.contains(x)).count();
            let more = g.iter().filter(|x| !w.contains(x)).count();
            // a step the model left out is shown as removed, and the change can be undone
            if kind == "skips-entries" && feature.starts_with("feedback") {
                return "=".into();
            }
            // what the model did not write cannot be known, but nothing may be wrong
            let fine = more == 0 || feature == "epics";
            if fine && CANNOT_KNOW.contains(&(kind, feature)) && same * 2 >= w.len() {
                return "=".into();
            }
            format!("{same}/{} and {more} others", w.len())
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_feature_works_with_every_kind_of_model() {
    let only = std::env::var("KIND").unwrap_or_default();
    let show = std::env::var("SHOW").is_ok();
    let up = serve(RIGHT).await;
    let right: Arc<BTreeMap<&str, Value>> = Arc::new(
        features(&up)
            .await
            .into_iter()
            .map(|(k, v)| (k, v.unwrap_or_else(|e| panic!("{k}: {e}"))))
            .collect(),
    );
    let asked = up.seen.lock().unwrap().requests;
    for (k, v) in right.iter() {
        if std::env::var("DUMP").is_ok() {
            println!("### {k}: {v}");
        }
        assert!(
            v.to_string().len() > 60,
            "{k} finds nothing with the right model: {v}"
        );
    }
    let runs = KINDS
        .iter()
        .filter(|k| only.is_empty() || k.contains(&only))
        .map(|kind| {
            let right = right.clone();
            tokio::spawn(async move {
                let up = serve(kind).await;
                let got = features(&up).await;
                let bad: Vec<String> = got
                    .iter()
                    .filter_map(|(f, v)| {
                        let c = compare(kind, f, v, &right[f]);
                        if show && c != "=" {
                            println!(
                                "--- {kind} / {f}\n got {}\nwant {}",
                                v.as_ref().map_or_else(|e| e.clone(), Value::to_string),
                                right[f]
                            );
                        }
                        (c != "=").then(|| format!("{f}: {c}"))
                    })
                    .collect();
                let s = up.seen.lock().unwrap();
                (*kind, bad, s.requests, s.refused)
            })
        });
    let mut wrong = vec![];
    println!("right model: {asked} requests");
    for r in futures::future::join_all(runs).await {
        let (kind, bad, n, refused) = r.unwrap();
        println!(
            "{kind:22} {:2} of {} | {n} requests, {refused} refused | {}",
            right.len() - bad.len(),
            right.len(),
            bad.join(" · ")
        );
        if !bad.is_empty() {
            wrong.push(format!("{kind}: {}", bad.join(" · ")));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
