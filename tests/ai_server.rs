//! What AI servers and the gateways in front of them do besides answering: filters, quotas, waits,
//! closed connections, limits of embedding models, and jobs that are cancelled meanwhile.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::{complete_json, Ai, Declined, Entries, Gateway, Learned, UsedUp};
use jira_test_assistant::catalog::{list_models, Target};
use jira_test_assistant::config::{ApiStyle, Settings};
use jira_test_assistant::embed::{embed_cached, OpenAiEmbedder};
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::models::{GapAnalysis, ProjectBrief};
use jira_test_assistant::progress::{job, Cancelled, Tracker};
use jira_test_assistant::store::Store;

type Asked = (String, HeaderMap, Value);
type Seen = Arc<Mutex<Vec<Asked>>>;
type Answer = Box<dyn Fn(&Asked, usize) -> Response + Send + Sync>;

async fn server(f: impl Fn(&Asked, usize) -> Response + Send + Sync + 'static) -> (String, Seen) {
    async fn handle(
        State((seen, f)): State<(Seen, Arc<Answer>)>,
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
    let seen: Seen = Default::default();
    let f: Arc<Answer> = Arc::new(Box::new(f));
    let app = Router::new().fallback(handle).with_state((seen.clone(), f));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, seen)
}

fn settings(url: &str) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_api_style = ApiStyle::OpenAi;
    s.ai_base_url = url.into();
    s.ai_model = "m".into();
    s
}

fn gateway(s: &Settings) -> Gateway {
    let g = Gateway::new(s).unwrap();
    g.with_pause(Duration::from_millis(5))
}

fn metered(url: &str, wait: Duration) -> (Metered, Arc<Meter>) {
    let m = Arc::new(Meter::default());
    let g = Arc::new(gateway(&settings(url)));
    (Metered::new(g, m.clone(), 0, 0).with_busy_wait(wait), m)
}

fn status(n: u16, v: Value) -> Response {
    (StatusCode::from_u16(n).unwrap(), Json(v)).into_response()
}
fn refuse(n: u16, message: &str) -> Response {
    status(n, json!({"error": {"message": message}}))
}
fn chat(text: &str) -> Response {
    let c = json!({"message": {"content": text}, "finish_reason": "stop"});
    Json(json!({ "choices": [c] })).into_response()
}

const BRIEF: &str = r#"{"summary": "A shop", "modules": ["Cart"], "user_roles": ["Buyer"], "key_risks": ["Payment"], "known_problems": []}"#;
async fn brief(ai: &dyn Ai) -> anyhow::Result<ProjectBrief> {
    complete_json(ai, "Describe it.", "The shop has a cart.").await
}

/// The stories a question is about.
fn stories(body: &Value) -> Vec<String> {
    let t = body["messages"][1]["content"].as_str().unwrap_or_default();
    let keys = t.lines().filter_map(|l| l.strip_prefix("=== "));
    keys.map(|l| l.split(' ').next().unwrap().to_string())
        .collect()
}
fn gaps(keys: &[String]) -> Response {
    let gap = |k| json!({"key": k, "coverage_score": 40, "missing_scenarios": ["x"], "suggested_tests": []});
    chat(&json!({ "stories": keys.iter().map(gap).collect::<Vec<_>>() }).to_string())
}
/// Asks about six stories in one question: which got an answer, and the first error.
async fn six(ai: &dyn Ai) -> (Vec<usize>, Option<anyhow::Error>) {
    let entry = |i| (format!("SHOP-{i}"), format!("=== SHOP-{i} story"));
    let q = Entries {
        ai,
        system: "Review.",
        head: "REQUIREMENTS",
        learned: &Learned::default(),
        stop: &|| false,
        entries: (1..=6).map(entry).collect(),
    };
    let split = |g: GapAnalysis| g.stories.into_iter().map(|s| (s.key.clone(), s)).collect();
    let r = q.each(false, split).await;
    (r.found.keys().map(|k| k + 1).collect(), r.error)
}

#[tokio::test]
async fn a_filter_stops_only_the_text_it_is_about() {
    for (code, why, worked) in [
        (400, "content policy violation", false),
        (
            403,
            "Request blocked by guardrail: data loss prevention",
            false,
        ),
        (446, "Not allowed", false),
        (451, "Unavailable", false),
        // it does not say what it is about, but the key worked before
        (403, "Forbidden", true),
    ] {
        let (url, _) = server(move |a, _| {
            let k = stories(&a.2);
            match k.iter().any(|k| k == "SHOP-3") {
                true => refuse(code, why),
                false if k.is_empty() => chat(BRIEF),
                false => gaps(&k),
            }
        })
        .await;
        let g = gateway(&settings(&url));
        if worked {
            brief(&g).await.unwrap();
        }
        let (found, error) = six(&g).await;
        assert_eq!(found, [1, 2, 4, 5, 6], "{code} {why}");
        let error = error.unwrap();
        assert!(error.is::<Declined>(), "{error:#}");
    }
}

#[tokio::test]
async fn a_key_without_access_is_not_asked_with_again_and_again() {
    let (url, seen) = server(|_, _| refuse(403, "Forbidden")).await;
    let (found, error) = six(&gateway(&settings(&url))).await;
    assert!(found.is_empty() && seen.lock().unwrap().len() == 1);
    let e = format!("{:#}", error.unwrap());
    assert!(e.contains("may not be allowed to use \"m\""), "{e}");
    assert!(e.contains("Settings → AI server"), "{e}");
    // access that ends in the middle: not one request per story for hundreds of them
    let (url, seen) = server(|_, n| match n {
        0 => chat(BRIEF),
        _ => refuse(403, "Forbidden"),
    })
    .await;
    let g = gateway(&settings(&url));
    brief(&g).await.unwrap();
    for _ in 0..5 {
        six(&g).await;
    }
    let n = seen.lock().unwrap().len();
    assert!(n < 16, "{n} requests");
}

#[tokio::test]
async fn a_used_up_budget_is_said_at_once() {
    let quota = "You exceeded your current quota, please check your plan and billing details.";
    let budget = "Budget has been exceeded! Current cost: 50.2, Max budget: 50.0";
    for (code, message, kind) in [
        (429, quota, "insufficient_quota"),
        (429, budget, "budget_exceeded"),
        (400, budget, "budget_exceeded"),
        (402, "Insufficient credits", ""),
    ] {
        let e = json!({"error": {"message": message, "type": kind, "code": kind}});
        let (url, seen) = server(move |_, _| status(code, e.clone())).await;
        let (ai, meter) = metered(&url, Duration::from_secs(1800));
        let e = brief(&ai).await.unwrap_err();
        assert!(e.is::<UsedUp>(), "{e:#}");
        assert!(format!("{e:#}").contains(message));
        assert_eq!(seen.lock().unwrap().len(), 1, "{message}");
        assert_eq!(meter.totals().busy_retries, 0);
    }
}

fn now_s() -> u64 {
    let now = std::time::SystemTime::now();
    let since = now.duration_since(std::time::UNIX_EPOCH).unwrap();
    since.as_secs()
}

#[tokio::test]
async fn the_time_a_limit_starts_again_in_any_form() {
    let in_2 = now_s() + 2;
    let date = jiff::Timestamp::from_second(in_2 as i64).unwrap();
    let cases = [
        ("x-ratelimit-reset", in_2.to_string()),
        ("x-ratelimit-reset", (in_2 * 1000).to_string()),
        ("x-ratelimit-reset-tokens", date.to_string()),
    ];
    let waits = cases.map(|(name, value)| async move {
        let (url, _) = server(move |_, n| {
            let mut r = refuse(429, "Rate limit reached");
            let name = HeaderName::from_static(name);
            r.headers_mut().insert(name, value.parse().unwrap());
            [r, chat(BRIEF)].into_iter().nth(n.min(1)).unwrap()
        })
        .await;
        let (ai, _) = metered(&url, Duration::from_secs(1800));
        let t = Instant::now();
        brief(&ai).await.unwrap();
        t.elapsed()
    });
    for t in futures::future::join_all(waits).await {
        assert!(t < Duration::from_secs(6), "{t:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_break_longer_than_the_app_waits_is_named() {
    struct Closed;
    #[async_trait::async_trait]
    impl Ai for Closed {
        async fn complete(&self, _: &str, _: &str, _: Option<&Value>) -> anyhow::Result<String> {
            Err(jira_test_assistant::ai::Busy {
                status: 429,
                wait: Some(Duration::from_secs(7200)),
                detail: "Rate limit reached".into(),
            }
            .into())
        }
    }
    let m = Arc::new(Meter::default());
    let ai = Metered::new(Arc::new(Closed), m.clone(), 0, 0);
    let t = tokio::time::Instant::now();
    let e = brief(&ai.with_busy_wait(Duration::from_secs(1800))).await;
    let e = format!("{:#}", e.unwrap_err());
    assert!(e.contains("accepts requests again in about 2 hours"), "{e}");
    assert_eq!(m.totals().busy_retries, 2);
    assert!(t.elapsed() < Duration::from_secs(30));
}

/// A proxy that closes a connection on which nothing came for a while.
#[tokio::test]
async fn a_proxy_that_closes_quiet_connections_gets_a_stream() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<bool>>> = Default::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut c, _) = l.accept().await.unwrap();
            let mut got = String::new();
            let mut b = vec![0u8; 65536];
            while !got.contains("\"messages\"") || !got.ends_with('}') {
                let n = c.read(&mut b).await.unwrap();
                got.push_str(&String::from_utf8_lossy(&b[..n]));
            }
            let stream = got.contains("\"stream\":true");
            log.lock().unwrap().push(stream);
            if stream {
                let d =
                    json!({"choices": [{"delta": {"content": BRIEF}, "finish_reason": "stop"}]});
                let t = format!("data: {d}\n\ndata: [DONE]\n\n");
                let head =
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close";
                let all = format!("{head}\r\ncontent-length: {}\r\n\r\n{t}", t.len());
                c.write_all(all.as_bytes()).await.unwrap();
            }
        }
    });
    let g = gateway(&settings(&url));
    brief(&g).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), [false, false, true]);
    // it is remembered
    brief(&g).await.unwrap();
    assert_eq!(seen.lock().unwrap().last(), Some(&true));
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn a_server_that_is_not_there_is_named() {
    let g = gateway(&settings("http://127.0.0.1:9/v1"));
    let e = format!("{:#}", brief(&g).await.unwrap_err());
    let say = "the AI gateway could not be reached at 127.0.0.1:9.";
    assert!(e.contains(say) && e.contains("Settings → AI server"), "{e}");
}

/// A server for Turkish texts: such models have about 2.4 characters per token.
#[tokio::test]
async fn a_turkish_text_that_fits_is_not_shortened() {
    let count = |a: &Asked| -> usize {
        let all = a.2["messages"].as_array().unwrap().iter();
        all.map(|m| m["content"].as_str().unwrap().chars().count() * 10 / 24)
            .sum()
    };
    let (url, seen) = server(move |a, _| {
        let (input, room) = (count(a), a.2["max_tokens"].as_u64().unwrap_or(4096) as usize);
        if input + room <= 8192 {
            return chat(BRIEF);
        }
        let all = input + room;
        refuse(400, &format!("This model's maximum context length is 8192 tokens. However, you requested {all} tokens ({input} in the messages, {room} in the completion). Please reduce the length of the messages or completion."))
    })
    .await;
    let mut s = settings(&url);
    s.ai_max_tokens = Some(4096);
    let g = gateway(&s);
    let line = "Kullanıcı ödeme sayfasında kartını seçtiğinde sipariş özetini görmelidir. ";
    let ask = |text: String| {
        let g = &g;
        async move {
            let r: ProjectBrief = complete_json(g, "Describe it.", &text).await.unwrap();
            assert_eq!(r.summary, "A shop");
        }
    };
    ask(line.repeat(150)).await;
    let sent = |i: usize| {
        let seen = seen.lock().unwrap();
        let t = seen[i].2["messages"][1]["content"].as_str().unwrap();
        (seen.len(), t.chars().count())
    };
    assert_eq!(sent(1), (2, line.chars().count() * 150));
    // one that does not fit keeps as much as the model can read
    ask(line.repeat(400)).await;
    let last = seen.lock().unwrap().len() - 1;
    let (n, chars) = sent(last);
    assert!(n <= 5, "{n} requests");
    let most = 8192 * 24 / 10;
    assert!(chars > most / 2 && chars < most, "{chars} of {most}");
}

fn vectors(n: usize) -> Response {
    let v = |i| json!({"index": i, "embedding": [0.1, 0.2 + i as f32]});
    Json(json!({ "data": (0..n).map(v).collect::<Vec<_>>() })).into_response()
}

#[tokio::test]
async fn embedding_models_get_what_they_can_take() {
    let batch = "batch size is invalid, it should not be larger than 10";
    let long =
        "This model's maximum context length is 512 tokens. However, you requested 640 tokens.";
    let tei = "Input validation error: `inputs` must have less than 512 tokens. Given: 640";
    for (code, message, most, tokens) in [
        (400, batch, 10, usize::MAX),
        (400, "Bad Request", 7, usize::MAX),
        (400, long, 1000, 512),
        (413, tei, 1000, 512),
        (500, "input is too large to process", 1000, 512),
        (400, "Bad Request", 6, 512),
    ] {
        let (url, seen) = server(move |a, _| {
            let l = a.2["input"].as_array().unwrap();
            let size = |x: &Value| x.as_str().unwrap().chars().count() * 10 / 28;
            match l.len() > most || l.iter().any(|t| size(t) > tokens) {
                true => refuse(code, message),
                false => vectors(l.len()),
            }
        })
        .await;
        let mut s = settings(&url);
        s.emb_model = "e".into();
        let e = OpenAiEmbedder::new(&s).unwrap();
        let store = Store::open(":memory:").unwrap();
        let text = |i: usize| match i % 7 {
            0 => format!("{i} {}", "ödeme sayfası ".repeat(130)),
            _ => format!("{i} short text"),
        };
        let texts: Vec<String> = (0..40).map(text).collect();
        let v = embed_cached(&e, &store, &texts).await;
        let v = v.unwrap_or_else(|e| panic!("{code} {message}: {e:#}"));
        assert_eq!(v.len(), 40);
        let n = seen.lock().unwrap().len();
        assert!(n < 24, "{message}: {n} requests");
    }
    // what no smaller request can help with
    let (url, seen) = server(|_, _| refuse(404, "model \"e\" not found")).await;
    let mut s = settings(&url);
    s.emb_model = "e".into();
    let e = OpenAiEmbedder::new(&s).unwrap();
    let store = Store::open(":memory:").unwrap();
    let r = embed_cached(&e, &store, &["one".into(), "two".into()]).await;
    assert!(format!("{:#}", r.unwrap_err()).contains("not found"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// Whether the model reads pictures is remembered, so only what the server says about it counts.
#[tokio::test]
async fn a_server_that_is_away_says_nothing_about_pictures() {
    for (code, message, says) in [
        (400, "image input is not supported by this model", true),
        (
            500,
            "image input is not supported - hint: provide the mmproj",
            true,
        ),
        (404, "No endpoints found that support image input", true),
        (502, "Bad Gateway", false),
        (401, "Incorrect API key provided", false),
        (402, "Insufficient credits", false),
    ] {
        let (url, _) = server(move |_, _| refuse(code, message)).await;
        let r = jira_test_assistant::pictures::try_out(&gateway(&settings(&url))).await;
        assert_eq!(r.is_ok(), says, "{code} {message}: {r:?}");
        assert!(!says || r.unwrap().is_err());
    }
}

#[tokio::test]
async fn a_cancelled_job_ends_its_request() {
    let open = Arc::new(AtomicUsize::new(0));
    struct Left(Arc<AtomicUsize>);
    impl Drop for Left {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let state = open.clone();
    let slow = move || {
        let state = state.clone();
        async move {
            state.fetch_add(1, Ordering::SeqCst);
            let _left = Left(state);
            tokio::time::sleep(Duration::from_secs(60)).await;
            chat(BRIEF)
        }
    };
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let app = Router::new().fallback(slow);
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let t = Arc::new(Tracker::new("SHOP"));
    let (ai, _) = metered(&url, Duration::from_secs(1800));
    let job_of = t.clone();
    let work = tokio::spawn(async move { job(&job_of, brief(&ai)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(open.load(Ordering::SeqCst), 1);
    let at = Instant::now();
    t.cancel();
    let e = work.await.unwrap().unwrap_err();
    assert!(e.is::<Cancelled>() && at.elapsed() < Duration::from_secs(1));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        open.load(Ordering::SeqCst),
        0,
        "the server still works on it"
    );
}

#[tokio::test]
async fn anthropic_servers() {
    // extra fields are sent, also in place of the app's own
    let answer = json!({"content": [{"type": "text", "text": BRIEF}], "stop_reason": "end_turn"});
    let (url, seen) = server(move |_, _| Json(answer.clone()).into_response()).await;
    let mut s = settings(&url);
    s.ai_api_style = ApiStyle::Anthropic;
    let extra = json!({"service_tier": "auto", "output_config": {"effort": "low"}});
    s.ai_extra_body = extra.as_object().unwrap().clone();
    brief(&gateway(&s)).await.unwrap();
    let sent = seen.lock().unwrap()[0].2.clone();
    assert_eq!(sent["service_tier"], "auto");
    assert_eq!(sent["output_config"]["effort"], "low");

    // an answer that ends where the model's memory does is not complete
    let half = json!({"content": [{"type": "text", "text": "{\"summary\": \"A sh"}],
        "stop_reason": "model_context_window_exceeded"});
    let (url, seen) = server(move |_, _| Json(half.clone()).into_response()).await;
    s.ai_base_url = url;
    let b = brief(&gateway(&s)).await.unwrap();
    assert_eq!(b.summary, "A sh");
    assert!(
        seen.lock().unwrap().len() > 1,
        "asked again, for a shorter one"
    );

    // the models of a gateway that knows only the older version
    let (url, seen) = server(|a, _| match a.1["anthropic-version"].to_str() {
        Ok("2023-06-01") => Json(json!({"data": [{"id": "claude"}]})).into_response(),
        _ => refuse(
            400,
            "anthropic-version: \"2026-10-21\" is not a valid version",
        ),
    })
    .await;
    s.ai_base_url = url;
    let (_, models) = list_models(&s, Target::Chat).await.unwrap();
    assert_eq!(models[0].id, "claude");
    assert_eq!(seen.lock().unwrap().len(), 2);
}
