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

use crate::ai::{Ai, Tier};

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
        }
    }
}

#[derive(Default)]
pub struct Meter {
    input: AtomicU64,
    output: AtomicU64,
    requests: AtomicU64,
    estimated: AtomicU64,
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
        }
    }
}

/// Keeps requests and tokens within per-minute limits (0 = no limit) over a sliding window.
pub struct RateLimiter {
    rpm: u32,
    tpm: u64,
    /// (time, tokens, counts as a request)
    log: tokio::sync::Mutex<VecDeque<(Instant, u64, bool)>>,
}

const WINDOW: Duration = Duration::from_secs(60);

impl RateLimiter {
    pub fn new(rpm: u32, tpm: u64) -> Self {
        Self {
            rpm,
            tpm,
            log: Default::default(),
        }
    }

    /// Wait until a request of about `tokens` input tokens fits the limits, then book it.
    pub async fn acquire(&self, tokens: u64) {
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

/// Wraps an AI backend: waits for the rate limits and counts the tokens of every request.
pub struct Metered {
    inner: Arc<dyn Ai>,
    meter: Arc<Meter>,
    limiter: RateLimiter,
}

impl Metered {
    pub fn new(inner: Arc<dyn Ai>, meter: Arc<Meter>, rpm: u32, tpm: u64) -> Self {
        Self {
            inner,
            meter,
            limiter: RateLimiter::new(rpm, tpm),
        }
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
        self.limiter.acquire(input_estimate).await;
        let (text, usage) = self.inner.complete_tier(tier, system, user, schema).await?;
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
        };
        let b = Totals {
            input_tokens: 4,
            output_tokens: 1,
            requests: 1,
            estimated_requests: 0,
        };
        assert_eq!(a.since(&b).total(), 10);
    }
}
