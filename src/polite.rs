//! Sending requests to Jira (and Xray Cloud) without tripping their rate limits.
//!
//! Jira Cloud answers 429 Too Many Requests when a client sends too much at once, and 503 when it
//! is overloaded. A [`Gate`] keeps a few requests in flight at a time and, when one is told to
//! slow down, pauses every request for as long as the server asks (`Retry-After`, else a growing
//! back-off) and tries again, so a page that reads many projects still gets its answers.
//!
//! What is sent again depends on the request. One that only reads is also repeated when a proxy
//! failed (502, 504) or the connection broke, so one lost page does not end a long analysis. One
//! that creates something is repeated only after 429, which says that it was not handled: behind
//! a 503 the server may have done it, and doing it again would make a second one.
use crate::sync::Locked;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response, ResponseBuilderExt, StatusCode};
use tokio::sync::Semaphore;
use tokio::time::Instant;

/// Requests in flight at once, per client.
pub const MAX_PARALLEL: usize = 6;
/// Tries of one request while the server says it is busy.
pub const MAX_TRIES: u32 = 7;
/// Tries and longest wait while somebody waits for a connection test.
const QUICK_TRIES: u32 = 2;
const QUICK_WAIT: Duration = Duration::from_secs(3);
/// Tries of a request that only reads, when a proxy failed or the connection broke.
const READ_TRIES: u32 = 3;
const READ_WAIT: Duration = Duration::from_millis(400);
/// Shortest wait for a busy server, which doubles with each try: Jira Data Center often says
/// "Retry-After: 0", and all tries would be over before it accepts requests again.
const BUSY_WAIT: Duration = Duration::from_millis(100);
/// Longest single wait.
const MAX_WAIT: Duration = Duration::from_secs(60);

tokio::task_local! {
    static QUICK: ();
}

/// `work` with few retries: a connection test says soon that the server is busy.
pub async fn quick<F: std::future::Future>(work: F) -> F::Output {
    QUICK.scope((), work).await
}

pub struct Gate {
    slots: Semaphore,
    /// While the server is limiting: when requests may continue.
    paused_until: Mutex<Option<Instant>>,
    /// Times a request was retried after 429 / 503.
    retries: AtomicU64,
    first_wait: Duration,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new(Duration::from_secs(2))
    }
}

/// How long the server asked to wait: `Retry-After` in seconds or, from some proxies, as a time.
fn retry_after(resp: &Response) -> Option<Duration> {
    let v = resp.headers().get(reqwest::header::RETRY_AFTER)?;
    wait_of(v.to_str().ok()?.trim())
}

fn wait_of(v: &str) -> Option<Duration> {
    let secs = match v.parse::<f64>() {
        Ok(s) => s,
        Err(_) => {
            let t = jiff::fmt::rfc2822::parse(v).ok()?.timestamp();
            t.duration_since(jiff::Timestamp::now()).as_secs_f64()
        }
    };
    Some(Duration::from_secs_f64(secs.clamp(0.0, 3600.0)))
}

impl Gate {
    /// `first_wait`: the first back-off when the server names no wait (doubles each time).
    pub fn new(first_wait: Duration) -> Self {
        Self {
            slots: Semaphore::new(MAX_PARALLEL),
            paused_until: Mutex::new(None),
            retries: AtomicU64::new(0),
            first_wait,
        }
    }

    pub fn retries(&self) -> u64 {
        self.retries.load(Ordering::Relaxed)
    }

    async fn wait_if_paused(&self) {
        loop {
            let until = *self.paused_until.locked();
            match until {
                Some(t) if t > Instant::now() => tokio::time::sleep_until(t).await,
                _ => return,
            }
        }
    }

    fn pause(&self, wait: Duration) {
        let until = Instant::now() + wait;
        let mut p = self.paused_until.locked();
        if p.is_none_or(|t| t < until) {
            *p = Some(until);
        }
    }

    /// Send `rb`, waiting and retrying while the server is busy (see [`Does`]). The last answer is
    /// returned as it is (the caller reports a status that is still an error).
    pub async fn send(&self, rb: RequestBuilder) -> reqwest::Result<Response> {
        self.run(rb, None).await
    }

    /// Like [`Self::send`] for a request that only reads although it is a POST.
    pub async fn read(&self, rb: RequestBuilder) -> reqwest::Result<Response> {
        self.run(rb, Some(Does::Read)).await
    }

    async fn run(&self, rb: RequestBuilder, does: Option<Does>) -> reqwest::Result<Response> {
        let mut attempt = 0;
        let mut broken = 0;
        let quick = QUICK.try_with(|()| ()).is_ok();
        let (tries, longest, read_tries) = match quick {
            true => (QUICK_TRIES, QUICK_WAIT, QUICK_TRIES),
            false => (MAX_TRIES, MAX_WAIT, READ_TRIES),
        };
        loop {
            self.wait_if_paused().await;
            // a request whose body cannot be copied is sent once
            let Some(req) = rb.try_clone() else {
                let _slot = self.slots.acquire().await.expect("gate closed");
                return rb.send().await;
            };
            let (http, req) = req.build_split();
            let req = req?;
            let does = does.unwrap_or_else(|| Does::of(req.method(), req.url().path()));
            let (began, asked) = (
                Instant::now(),
                format!("{} {}", req.method(), req.url().path()),
            );
            let got = {
                let _slot = self.slots.acquire().await.expect("gate closed");
                match http.execute(req).await {
                    // with its body: a connection may break in the middle of it
                    Ok(r) if does == Does::Read && r.status().is_success() => whole(r).await,
                    r => r,
                }
            };
            tracing::debug!(
                "{asked} answered {} in {:.1} s",
                got.as_ref()
                    .map_or("nothing".into(), |r| r.status().as_u16().to_string()),
                began.elapsed().as_secs_f64()
            );
            if does == Does::Read && broken + 1 < read_tries {
                let why = match &got {
                    Ok(r) if BROKEN.contains(&r.status()) => Some(r.status().to_string()),
                    // a server that is not there is not there a moment later either
                    Err(e) if !e.is_connect() && !e.is_builder() => Some(e.to_string()),
                    _ => None,
                };
                if let Some(why) = why {
                    tracing::warn!("reading again: {why}");
                    tokio::time::sleep(READ_WAIT * 3u32.pow(broken)).await;
                    broken += 1;
                    // after a long silence one more try is enough
                    if got.is_err_and(|e| e.is_timeout()) {
                        broken = read_tries;
                    }
                    continue;
                }
            }
            let resp = got?;
            let busy = match resp.status() {
                StatusCode::TOO_MANY_REQUESTS => true,
                StatusCode::SERVICE_UNAVAILABLE => does != Does::Add,
                _ => false,
            };
            if !busy || attempt + 1 >= tries {
                return Ok(resp);
            }
            let backoff = self.first_wait * 2u32.pow(attempt.min(5));
            let wait = retry_after(&resp)
                .map(|w| w.max(BUSY_WAIT * 2u32.pow(attempt.min(6))))
                .unwrap_or(backoff)
                .min(longest);
            tracing::warn!(
                "{} answered {}: waiting {:.1} s before trying again",
                resp.url().host_str().unwrap_or("the server"),
                resp.status(),
                wait.as_secs_f64()
            );
            self.retries.fetch_add(1, Ordering::Relaxed);
            self.pause(wait);
            attempt += 1;
        }
    }
}

/// Answers of a proxy whose server did not answer: worth another try when reading.
const BROKEN: [StatusCode; 2] = [StatusCode::BAD_GATEWAY, StatusCode::GATEWAY_TIMEOUT];

/// What sending a request twice does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Does {
    /// Nothing: it only reads.
    Read,
    /// The same as once: a field gets the same value again.
    Set,
    /// One more issue, step, comment or link.
    Add,
}

impl Does {
    fn of(method: &Method, path: &str) -> Self {
        match *method {
            Method::GET | Method::HEAD => Does::Read,
            // Xray adds a test step with PUT
            Method::PUT if path.ends_with("/step") => Does::Add,
            Method::PUT | Method::DELETE => Does::Set,
            _ => Does::Add,
        }
    }
}

/// The answer with its body read.
async fn whole(r: Response) -> reqwest::Result<Response> {
    let mut b = axum::http::Response::builder()
        .status(r.status())
        .url(r.url().clone());
    if let Some(h) = b.headers_mut() {
        *h = r.headers().clone();
    }
    let body = r.bytes().await?;
    Ok(b.body(body)
        .expect("a status and headers from a response")
        .into())
}

/// `rb.send_via(&gate)` in place of `rb.send()`.
pub trait SendVia {
    fn send_via(
        self,
        gate: &Gate,
    ) -> impl std::future::Future<Output = reqwest::Result<Response>> + Send;
}

impl SendVia for RequestBuilder {
    fn send_via(
        self,
        gate: &Gate,
    ) -> impl std::future::Future<Output = reqwest::Result<Response>> + Send {
        gate.send(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_sent_again() {
        let of = |m: Method, p: &str| Does::of(&m, p);
        assert_eq!(of(Method::GET, "/rest/api/2/search"), Does::Read);
        assert_eq!(of(Method::PUT, "/rest/api/2/issue/P-1"), Does::Set);
        assert_eq!(of(Method::DELETE, "/rest/api/2/issueLink/1"), Does::Set);
        assert_eq!(of(Method::POST, "/rest/api/2/issue"), Does::Add);
        let step = "/rest/raven/1.0/api/test/P-1/step";
        assert_eq!(of(Method::PUT, step), Does::Add);
    }

    #[test]
    fn how_long_to_wait() {
        assert_eq!(wait_of("2"), Some(Duration::from_secs(2)));
        assert_eq!(wait_of("0.5"), Some(Duration::from_millis(500)));
        assert_eq!(wait_of("-3"), Some(Duration::ZERO));
        assert_eq!(wait_of("inf"), Some(Duration::from_secs(3600)));
        assert_eq!(
            wait_of("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(Duration::ZERO)
        );
        let soon = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60);
        let soon = soon.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let w = wait_of(&soon).unwrap().as_secs_f64();
        assert!((58.0..=60.0).contains(&w), "{soon}: {w}");
        assert_eq!(wait_of("later"), None);
    }
}
