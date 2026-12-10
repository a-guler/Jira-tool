//! A busy gateway (429 / overloaded): wait as long as it asks, pause every request, keep going.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::{Ai, Gateway};
use jira_test_assistant::config::{ApiStyle, Settings};
use jira_test_assistant::limits::{Meter, Metered};

/// A gateway that answers 429 (with the given message) to the first `busy` requests.
async fn gateway(busy: usize, message: &'static str) -> (String, Arc<Mutex<Vec<(Instant, u16)>>>) {
    gateway_with(busy, 429, "rate_limit_exceeded", message).await
}

async fn gateway_with(
    busy: usize,
    status: u16,
    code: &'static str,
    message: &'static str,
) -> (String, Arc<Mutex<Vec<(Instant, u16)>>>) {
    let log = Arc::new(Mutex::new(vec![]));
    let log2 = log.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_): Json<Value>| {
            let log = log2.clone();
            let code_name = code;
            async move {
                let mut l = log.lock().unwrap();
                let code = if l.len() < busy { status } else { 200 };
                l.push((Instant::now(), code));
                let body = if code != 200 {
                    json!({"error": {"code": code_name, "message": message, "param": null, "type": "requests"}})
                } else {
                    json!({"choices": [{"message": {"content": "pong"}}], "usage": {"prompt_tokens": 5, "completion_tokens": 1}})
                };
                (axum::http::StatusCode::from_u16(code).unwrap(), Json(body))
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}/v1"), log)
}

fn metered(url: &str, busy_wait: Duration) -> (Arc<Metered>, Arc<Meter>) {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_api_style = ApiStyle::OpenAi;
    s.ai_base_url = url.into();
    s.ai_model = "m".into();
    let meter = Arc::new(Meter::default());
    let m = Metered::new(Arc::new(Gateway::new(&s).unwrap()), meter.clone(), 0, 0)
        .with_busy_wait(busy_wait);
    (Arc::new(m), meter)
}

#[tokio::test]
async fn waits_as_long_as_the_gateway_asks_and_continues() {
    let (url, log) = gateway(2, "Per-minute rate limit exceeded. Retry after 1 seconds.").await;
    let (ai, meter) = metered(&url, Duration::from_secs(60));
    let t0 = Instant::now();
    let call = tokio::spawn({
        let ai = ai.clone();
        async move { ai.complete("s", "u", None).await }
    });
    // while waiting, the pause is visible (for the progress panel)
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(meter.paused_for().is_some());
    assert_eq!(call.await.unwrap().unwrap(), "pong");
    assert!(t0.elapsed() >= Duration::from_secs(2), "{:?}", t0.elapsed());
    let l = log.lock().unwrap();
    assert_eq!(l.iter().map(|x| x.1).collect::<Vec<_>>(), [429, 429, 200]);
    // each retry came at least the asked second later
    assert!(l[1].0 - l[0].0 >= Duration::from_secs(1));
    assert!(l[2].0 - l[1].0 >= Duration::from_secs(1));
    assert_eq!(meter.totals().busy_retries, 2);
    assert_eq!(meter.paused_for(), None);
}

#[tokio::test]
async fn one_busy_answer_pauses_every_request() {
    // the first answer is 429; requests started after it must wait too
    let (url, log) = gateway(1, "Rate limit reached. Please try again in 1.5s.").await;
    let (ai, _) = metered(&url, Duration::from_secs(60));
    ai.complete("s", "u", None).await.unwrap();
    let first_429 = log.lock().unwrap()[0].0;
    let more: Vec<_> = (0..3)
        .map(|_| {
            let ai = ai.clone();
            tokio::spawn(async move { ai.complete("s", "u", None).await })
        })
        .collect();
    for m in more {
        assert_eq!(m.await.unwrap().unwrap(), "pong");
    }
    let l = log.lock().unwrap();
    assert_eq!(l.len(), 5);
    assert!(l[1..]
        .iter()
        .all(|(t, _)| *t - first_429 >= Duration::from_millis(1500)));
}

#[tokio::test]
async fn gives_up_after_the_configured_time() {
    let (url, log) = gateway(
        100,
        "Per-minute rate limit exceeded. Retry after 20 seconds.",
    )
    .await;
    let (ai, _) = metered(&url, Duration::ZERO);
    let t0 = Instant::now();
    let err = ai.complete("s", "u", None).await.unwrap_err();
    assert!(t0.elapsed() < Duration::from_secs(2));
    let text = format!("{err:#}");
    assert!(text.contains("busy") && text.contains("429"), "{text}");
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_temporary_403_block_is_waited_out_and_the_app_slows_down() {
    let (url, log) = gateway_with(
        1,
        403,
        "account_temporarily_restricted",
        "Hesabınız geçici olarak kısıtlandı. Kısa sürede çok sayıda istek limit aşımına uğradı. Erişiminiz 1 saniye sonra otomatik olarak yeniden açılacaktır.",
    )
    .await;
    let (ai, meter) = metered(&url, Duration::from_secs(60));
    let t0 = Instant::now();
    assert_eq!(ai.complete("s", "u", None).await.unwrap(), "pong");
    assert!(t0.elapsed() >= Duration::from_secs(1));
    assert_eq!(
        log.lock().unwrap().iter().map(|x| x.1).collect::<Vec<_>>(),
        [403, 200]
    );
    // one request in the last minute is too little to go by: only the pause, no slow-down
    assert_eq!(meter.slowed_rpm(), None);
}

#[tokio::test]
async fn a_real_403_fails_at_once() {
    let (url, log) = gateway_with(
        5,
        403,
        "permission_denied",
        "You do not have access to this model",
    )
    .await;
    let (ai, _) = metered(&url, Duration::from_secs(60));
    let err = ai.complete("s", "u", None).await.unwrap_err();
    assert!(format!("{err:#}").contains("403"));
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_burst_that_hits_the_limit_slows_the_app_down() {
    let (url, _) = gateway(6, "Retry after 1 seconds.").await;
    let (ai, meter) = metered(&url, Duration::from_secs(120));
    let calls: Vec<_> = (0..6)
        .map(|_| {
            let ai = ai.clone();
            tokio::spawn(async move { ai.complete("s", "u", None).await })
        })
        .collect();
    for _ in 0..50 {
        if meter.slowed_rpm().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for c in calls {
        c.abort();
    }
    // 6 requests in the last minute -> 4 per minute, evenly spaced
    assert_eq!(meter.slowed_rpm(), Some(4));
}
