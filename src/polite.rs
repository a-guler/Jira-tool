//! Sending requests to Jira (and Xray Cloud) without tripping their rate limits.
//!
//! Jira Cloud answers 429 Too Many Requests when a client sends too much at once, and 503 when it
//! is overloaded. A [`Gate`] keeps a few requests in flight at a time and, when one is told to
//! slow down, pauses every request for as long as the server asks (`Retry-After`, else a growing
//! back-off) and tries again, so a page that reads many projects still gets its answers.
use crate::sync::Locked;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::{RequestBuilder, Response, StatusCode};
use tokio::sync::Semaphore;
use tokio::time::Instant;

/// Requests in flight at once, per client.
pub const MAX_PARALLEL: usize = 6;
/// Tries of one request while the server says it is busy.
pub const MAX_TRIES: u32 = 7;
/// Tries and longest wait while somebody waits for a connection test.
const QUICK_TRIES: u32 = 2;
const QUICK_WAIT: Duration = Duration::from_secs(3);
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

    /// Send `rb`, waiting and retrying while the server answers 429 or 503. The last answer is
    /// returned as it is (the caller reports a status that is still an error).
    pub async fn send(&self, rb: RequestBuilder) -> reqwest::Result<Response> {
        let mut attempt = 0;
        let (tries, longest) = match QUICK.try_with(|()| ()) {
            Ok(()) => (QUICK_TRIES, QUICK_WAIT),
            Err(_) => (MAX_TRIES, MAX_WAIT),
        };
        loop {
            self.wait_if_paused().await;
            // a request whose body cannot be copied is sent once
            let Some(req) = rb.try_clone() else {
                let _slot = self.slots.acquire().await.expect("gate closed");
                return rb.send().await;
            };
            let resp = {
                let _slot = self.slots.acquire().await.expect("gate closed");
                req.send().await?
            };
            let busy = matches!(
                resp.status(),
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
            );
            if !busy || attempt + 1 >= tries {
                return Ok(resp);
            }
            let backoff = self.first_wait * 2u32.pow(attempt.min(5));
            let wait = retry_after(&resp)
                .map(|w| w.max(Duration::from_millis(100)))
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
