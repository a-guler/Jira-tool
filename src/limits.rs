//! Token accounting and limits for AI requests: usage counters, requests/tokens per minute,
//! and a rough token estimate for text when the server does not report usage.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use anyhow::Result;
use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

use crate::ai::{Ai, Busy, Tier};

/// Tokens of one request as reported by the server.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
}

/// Rough token count: about 4 characters per token for English and code. Used for planning
/// (batch sizes, rate limits) and when a server reports no usage.
pub fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

/// Running totals of AI usage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Totals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub requests: u64,
    /// Requests whose usage was estimated because the server did not report it.
    pub estimated_requests: u64,
    /// Times the gateway said it was busy (429 / overloaded) and the request was retried.
    #[serde(default)]
    pub busy_retries: u64,
}

impl Totals {
    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }
    pub fn since(&self, base: &Totals) -> Totals {
        Totals {
            input_tokens: self.input_tokens.saturating_sub(base.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(base.output_tokens),
            requests: self.requests.saturating_sub(base.requests),
            estimated_requests: self
                .estimated_requests
                .saturating_sub(base.estimated_requests),
            busy_retries: self.busy_retries.saturating_sub(base.busy_retries),
        }
    }
}

#[derive(Default)]
pub struct Meter {
    input: AtomicU64,
    output: AtomicU64,
    requests: AtomicU64,
    estimated: AtomicU64,
    busy: AtomicU64,
    /// While the gateway is busy: when requests continue (unix ms), else 0.
    paused_until_ms: AtomicU64,
}

impl Meter {
    pub fn add(&self, u: TokenUsage, estimated: bool) {
        self.input.fetch_add(u.input, Ordering::Relaxed);
        self.output.fetch_add(u.output, Ordering::Relaxed);
        self.requests.fetch_add(1, Ordering::Relaxed);
        if estimated {
            self.estimated.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub fn totals(&self) -> Totals {
        Totals {
            input_tokens: self.input.load(Ordering::Relaxed),
            output_tokens: self.output.load(Ordering::Relaxed),
            requests: self.requests.load(Ordering::Relaxed),
            estimated_requests: self.estimated.load(Ordering::Relaxed),
            busy_retries: self.busy.load(Ordering::Relaxed),
        }
    }

    /// Seconds until requests continue while the gateway is busy, if it is.
    pub fn paused_for(&self) -> Option<u64> {
        let until = self.paused_until_ms.load(Ordering::Relaxed);
        let now = chrono::Utc::now().timestamp_millis() as u64;
        (until > now).then(|| (until - now).div_ceil(1000))
    }

    fn note_busy(&self, wait: Duration) {
        self.busy.fetch_add(1, Ordering::Relaxed);
        let until = chrono::Utc::now().timestamp_millis() as u64 + wait.as_millis() as u64;
        self.paused_until_ms.fetch_max(until, Ordering::Relaxed);
    }
}

/// Keeps requests and tokens within per-minute limits (0 = no limit) over a sliding window.
pub struct RateLimiter {
    rpm: u32,
    tpm: u64,
    /// (time, tokens, counts as a request)
    log: tokio::sync::Mutex<VecDeque<(Instant, u64, bool)>>,
    /// The gateway said it is busy: no request starts before this.
    paused_until: std::sync::Mutex<Option<Instant>>,
}

const WINDOW: Duration = Duration::from_secs(60);

impl RateLimiter {
    pub fn new(rpm: u32, tpm: u64) -> Self {
        Self {
            rpm,
            tpm,
            log: Default::default(),
            paused_until: Default::default(),
        }
    }

    /// Hold every request until `until` (the gateway asked us to wait).
    pub fn pause_until(&self, until: Instant) {
        let mut p = self.paused_until.lock().unwrap();
        if p.is_none_or(|t| t < until) {
            *p = Some(until);
        }
    }

    async fn wait_for_pause(&self) {
        loop {
            let until = *self.paused_until.lock().unwrap();
            match until {
                Some(t) if t > Instant::now() => tokio::time::sleep_until(t).await,
                _ => return,
            }
        }
    }

    /// Wait until a request of about `tokens` input tokens fits the limits, then book it.
    pub async fn acquire(&self, tokens: u64) {
        self.wait_for_pause().await;
        if self.rpm == 0 && self.tpm == 0 {
            return;
        }
        loop {
            let wait = {
                let mut log = self.log.lock().await;
                let now = Instant::now();
                while log
                    .front()
                    .is_some_and(|e| now.duration_since(e.0) >= WINDOW)
                {
                    log.pop_front();
                }
                let requests = log.iter().filter(|e| e.2).count() as u32;
                let used: u64 = log.iter().map(|e| e.1).sum();
                let rpm_ok = self.rpm == 0 || requests < self.rpm;
                // A request bigger than the whole per-minute limit still goes, alone.
                let tpm_ok = self.tpm == 0 || used + tokens <= self.tpm || log.is_empty();
                if rpm_ok && tpm_ok {
                    log.push_back((now, tokens, true));
                    return;
                }
                let oldest = log.front().map(|e| e.0).unwrap_or(now);
                (oldest + WINDOW).saturating_duration_since(now) + Duration::from_millis(50)
            };
            tracing::info!("rate limit reached, waiting {:.1}s", wait.as_secs_f64());
            tokio::time::sleep(wait).await;
        }
    }

    /// Book tokens that become known after the request (the answer).
    pub async fn record(&self, tokens: u64) {
        if self.tpm > 0 && tokens > 0 {
            self.log
                .lock()
                .await
                .push_back((Instant::now(), tokens, false));
        }
    }
}

/// Wraps an AI backend: waits for the rate limits, counts the tokens of every request, and
/// rides out a busy gateway (429 / overloaded): every request pauses for as long as the gateway
/// asks, then continues, for up to `busy_wait` per request.
pub struct Metered {
    inner: Arc<dyn Ai>,
    meter: Arc<Meter>,
    limiter: RateLimiter,
    busy_wait: Duration,
}

/// Wait before retrying a busy gateway that did not say how long: 5 s, 10 s, 20 s ... 2 min.
fn backoff(attempt: u32) -> Duration {
    Duration::from_secs((5u64 << attempt.min(5)).min(120))
}

impl Metered {
    pub fn new(inner: Arc<dyn Ai>, meter: Arc<Meter>, rpm: u32, tpm: u64) -> Self {
        Self {
            inner,
            meter,
            limiter: RateLimiter::new(rpm, tpm),
            busy_wait: Duration::from_secs(30 * 60),
        }
    }

    /// How long one request keeps retrying while the gateway is busy (0 = fail at once).
    pub fn with_busy_wait(mut self, d: Duration) -> Self {
        self.busy_wait = d;
        self
    }
}

#[async_trait]
impl Ai for Metered {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        Ok(self
            .complete_tier(Tier::Main, system, user, schema)
            .await?
            .0)
    }

    async fn complete_tier(
        &self,
        tier: Tier,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        let input_estimate = estimate_tokens(system) + estimate_tokens(user);
        let started = Instant::now();
        let mut attempt = 0u32;
        let (text, usage) = loop {
            self.limiter.acquire(input_estimate).await;
            let err = match self.inner.complete_tier(tier, system, user, schema).await {
                Ok(r) => break r,
                Err(e) => e,
            };
            let Some(busy) = err.downcast_ref::<Busy>() else {
                return Err(err);
            };
            // a little more than asked, plus a spread so parallel requests don't all restart at once
            let spread = Duration::from_millis(
                250 + (u64::from(attempt) * 397 + started.elapsed().subsec_millis() as u64) % 1500,
            );
            let wait = busy.wait.unwrap_or_else(|| backoff(attempt)) + spread;
            if started.elapsed() + wait > self.busy_wait {
                let mins = self.busy_wait.as_secs() / 60;
                return Err(err.context(if mins == 0 {
                    "the AI gateway is busy (rate limit or overloaded)".to_string()
                } else {
                    format!(
                        "the AI gateway stayed busy for {mins} minutes; giving up on this request"
                    )
                }));
            }
            tracing::warn!(
                "AI gateway busy ({}); all requests wait {:.0?} and retry",
                busy.status,
                wait
            );
            self.meter.note_busy(wait);
            self.limiter.pause_until(Instant::now() + wait);
            attempt += 1;
        };
        let (u, estimated) = match usage {
            Some(u) => (u, false),
            None => (
                TokenUsage {
                    input: input_estimate,
                    output: estimate_tokens(&text),
                },
                true,
            ),
        };
        self.meter.add(u, estimated);
        self.limiter.record(u.output).await;
        Ok((text, Some(u)))
    }

    fn meter(&self) -> Option<Arc<Meter>> {
        Some(self.meter.clone())
    }

    fn model_name(&self, tier: Tier) -> String {
        self.inner.model_name(tier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn requests_per_minute() {
        let l = RateLimiter::new(2, 0);
        let t0 = tokio::time::Instant::now();
        l.acquire(10).await;
        l.acquire(10).await;
        assert!(t0.elapsed() < Duration::from_secs(1));
        l.acquire(10).await; // third waits for the window
        assert!(
            t0.elapsed() >= Duration::from_secs(59),
            "{:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn estimates() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        let a = Totals {
            input_tokens: 10,
            output_tokens: 5,
            requests: 2,
            estimated_requests: 0,
            busy_retries: 0,
        };
        let b = Totals {
            input_tokens: 4,
            output_tokens: 1,
            requests: 1,
            estimated_requests: 0,
            busy_retries: 0,
        };
        assert_eq!(a.since(&b).total(), 10);
    }
}
