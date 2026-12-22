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

use crate::ai::{Ai, Busy, Picture, Tier};
use crate::sync::Locked;

/// Tokens of one request as reported by the server.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    /// Of `input`, tokens the server read from its prompt cache.
    pub cached: u64,
}

/// Quarters of a token a character costs, about: four characters of English or code are a token.
/// Words with letters such as ı, ş and ğ are cut into more pieces, so Turkish has two to three
/// characters per token.
fn quarters(c: char) -> u64 {
    match c {
        '\0'..='\u{7f}' => 1,
        '\u{80}'..='\u{24f}' => 6,
        // other alphabets
        '\u{250}'..='\u{1fff}' => 2,
        _ => 5,
    }
}

/// Rough token count. Used for planning (batch sizes, rate limits) and when a server reports no
/// usage.
pub fn estimate_tokens(text: &str) -> u64 {
    text.chars().map(quarters).sum::<u64>().div_ceil(4)
}

/// The start of a text that has about `tokens` tokens.
pub fn start_of(text: &str, tokens: u64) -> &str {
    let mut left = tokens.saturating_mul(4);
    for (i, c) in text.char_indices() {
        match left.checked_sub(quarters(c)) {
            Some(l) => left = l,
            None => return &text[..i],
        }
    }
    text
}

/// About what a picture of a page costs.
pub const PICTURE_TOKENS: u64 = 1500;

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
    /// Input tokens the server read from its prompt cache (cheaper and faster).
    #[serde(default)]
    pub cached_input_tokens: u64,
    /// Milliseconds spent waiting for answers, added up over the requests (parallel requests
    /// overlap, so this can be more than the time that passed).
    #[serde(default)]
    pub ai_ms: u64,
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
            cached_input_tokens: self
                .cached_input_tokens
                .saturating_sub(base.cached_input_tokens),
            ai_ms: self.ai_ms.saturating_sub(base.ai_ms),
        }
    }
}

#[derive(Default)]
pub struct Meter {
    input: AtomicU64,
    output: AtomicU64,
    cached: AtomicU64,
    requests: AtomicU64,
    /// Milliseconds spent waiting for answers.
    waited_ms: AtomicU64,
    estimated: AtomicU64,
    busy: AtomicU64,
    /// While the gateway is busy: when requests continue (unix ms), else 0.
    paused_until_ms: AtomicU64,
    /// Requests per minute the app slowed itself down to after the gateway's limit (0 = not).
    slowed_rpm: AtomicU64,
    /// How the model's answers could be read.
    pub answers: Answers,
}

/// How well the model's answers could be read, and the last ones that could not at first: they
/// tell what to change for a model. Kept in memory only, as they hold the project's texts.
#[derive(Default)]
pub struct Answers {
    read: AtomicU64,
    again: AtomicU64,
    unreadable: AtomicU64,
    last: std::sync::Mutex<VecDeque<Problem>>,
}

/// An answer that could not be used as it was.
#[derive(Clone, Debug, Serialize)]
pub struct Problem {
    pub at: String,
    pub model: String,
    /// The start of the instructions: which feature asked
    pub about: String,
    pub why: String,
    pub answer: String,
    /// Asking again gave a usable answer
    pub solved: bool,
}

const KEEP_PROBLEMS: usize = 20;

impl Problem {
    pub fn new(model: &str, system: &str, why: &str, answer: &str) -> Self {
        let start = |s: &str, n: usize| s.chars().take(n).collect::<String>();
        Self {
            at: crate::dates::stamp_exact(),
            model: model.into(),
            about: start(system.lines().next().unwrap_or_default(), 120),
            why: start(why, 300),
            answer: start(answer, 6000),
            solved: false,
        }
    }
}

impl Answers {
    /// A question is settled: the answers that could not be used, and whether one could at last.
    pub fn note(&self, bad: Vec<Problem>, solved: bool) {
        let count = match (bad.is_empty(), solved) {
            (true, _) => &self.read,
            (false, true) => &self.again,
            (false, false) => &self.unreadable,
        };
        count.fetch_add(1, Ordering::Relaxed);
        let mut last = self.last.locked();
        for p in bad {
            last.push_front(Problem { solved, ..p });
        }
        last.truncate(KEEP_PROBLEMS);
    }

    pub fn view(&self) -> Value {
        serde_json::json!({
            "read": self.read.load(Ordering::Relaxed),
            "again": self.again.load(Ordering::Relaxed),
            "unreadable": self.unreadable.load(Ordering::Relaxed),
            "problems": *self.last.locked(),
        })
    }
}

impl Meter {
    pub fn add(&self, u: TokenUsage, estimated: bool, ms: u64) {
        self.waited_ms.fetch_add(ms, Ordering::Relaxed);
        self.input.fetch_add(u.input, Ordering::Relaxed);
        self.output.fetch_add(u.output, Ordering::Relaxed);
        self.cached.fetch_add(u.cached, Ordering::Relaxed);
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
            cached_input_tokens: self.cached.load(Ordering::Relaxed),
            ai_ms: self.waited_ms.load(Ordering::Relaxed),
        }
    }

    /// Seconds until requests continue while the gateway is busy, if it is.
    pub fn paused_for(&self) -> Option<u64> {
        let until = self.paused_until_ms.load(Ordering::Relaxed);
        let now = jiff::Timestamp::now().as_millisecond() as u64;
        (until > now).then(|| (until - now).div_ceil(1000))
    }

    /// Requests per minute the app slowed down to after hitting the gateway's limit.
    pub fn slowed_rpm(&self) -> Option<u32> {
        let r = self.slowed_rpm.load(Ordering::Relaxed);
        (r > 0).then_some(r as u32)
    }

    fn note_busy(&self, wait: Duration) {
        self.busy.fetch_add(1, Ordering::Relaxed);
        let until = jiff::Timestamp::now().as_millisecond() as u64 + wait.as_millis() as u64;
        self.paused_until_ms.fetch_max(until, Ordering::Relaxed);
    }
}

/// Keeps requests and tokens within per-minute limits (0 = no limit) over a sliding window.
pub struct RateLimiter {
    /// Requests per minute; can be lowered at run time by [`RateLimiter::slow_down`].
    rpm: std::sync::atomic::AtomicU32,
    /// Set by `slow_down`: also space requests evenly (60 s / rpm), no bursts.
    spaced: std::sync::atomic::AtomicBool,
    /// Start times of the requests of the last minute (always kept, for `slow_down`).
    recent: std::sync::Mutex<VecDeque<Instant>>,
    /// The configured requests per minute, to go back to.
    base_rpm: u32,
    /// When the app last slowed itself down.
    slowed_at: std::sync::Mutex<Option<Instant>>,
    tpm: u64,
    /// (time, tokens, counts as a request)
    log: tokio::sync::Mutex<VecDeque<(Instant, u64, bool)>>,
    /// The gateway said it is busy: no request starts before this.
    paused_until: std::sync::Mutex<Option<Instant>>,
}

const WINDOW: Duration = Duration::from_secs(60);
/// How long the gateway must be fine before a slowed-down pace goes back to normal.
pub const RECOVER_AFTER: Duration = Duration::from_secs(15 * 60);

fn push_recent(r: &mut VecDeque<Instant>, now: Instant) {
    while r.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
        r.pop_front();
    }
    r.push_back(now);
}

impl RateLimiter {
    pub fn new(rpm: u32, tpm: u64) -> Self {
        Self {
            rpm: rpm.into(),
            spaced: false.into(),
            recent: Default::default(),
            base_rpm: rpm,
            slowed_at: Default::default(),
            tpm,
            log: Default::default(),
            paused_until: Default::default(),
        }
    }

    /// The gateway said we sent too much: go down to about two thirds of the requests of the last
    /// minute (never up), at an even pace. Returns the new requests per minute, or None when fewer
    /// than 3 requests went out in the last minute (too little to go by: the pause is enough).
    /// After [`RECOVER_AFTER`] without another limit the configured pace comes back.
    pub fn slow_down(&self) -> Option<u32> {
        let now = Instant::now();
        let recent = {
            let mut r = self.recent.locked();
            while r.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
                r.pop_front();
            }
            r.len() as u32
        };
        *self.slowed_at.locked() = Some(now);
        if recent < 3 {
            return self.slowed();
        }
        let target = (recent * 2 / 3).max(1);
        let cur = self.rpm.load(Ordering::Relaxed);
        let new = if cur == 0 {
            target
        } else {
            cur.min(target).max(1)
        };
        self.rpm.store(new, Ordering::Relaxed);
        self.spaced.store(true, Ordering::Relaxed);
        Some(new)
    }

    /// The pace the app slowed down to, while it is slowed down.
    pub fn slowed(&self) -> Option<u32> {
        self.spaced.load(Ordering::Relaxed).then(|| self.rpm())
    }

    /// Back to the configured pace once the gateway has been fine for a while.
    fn maybe_recover(&self) {
        if !self.spaced.load(Ordering::Relaxed) {
            return;
        }
        let mut at = self.slowed_at.locked();
        if at.is_some_and(|t| t.elapsed() >= RECOVER_AFTER) {
            *at = None;
            self.rpm.store(self.base_rpm, Ordering::Relaxed);
            self.spaced.store(false, Ordering::Relaxed);
            tracing::info!("no limit from the AI gateway for a while: back to the normal pace");
        }
    }

    fn rpm(&self) -> u32 {
        self.rpm.load(Ordering::Relaxed)
    }

    /// Hold every request until `until` (the gateway asked us to wait).
    pub fn pause_until(&self, until: Instant) {
        let mut p = self.paused_until.locked();
        if p.is_none_or(|t| t < until) {
            *p = Some(until);
        }
    }

    async fn wait_for_pause(&self) {
        loop {
            let until = *self.paused_until.locked();
            match until {
                Some(t) if t > Instant::now() => tokio::time::sleep_until(t).await,
                _ => return,
            }
        }
    }

    /// Wait until a request of about `tokens` input tokens fits the limits, then book it.
    pub async fn acquire(&self, tokens: u64) {
        self.wait_for_pause().await;
        self.maybe_recover();
        if self.spaced.load(Ordering::Relaxed) && self.rpm() > 0 {
            // even pace: at most one request start per 60 s / rpm
            let gap = WINDOW / self.rpm();
            loop {
                let wait = {
                    let mut r = self.recent.locked();
                    let now = Instant::now();
                    match r.back() {
                        Some(last) if now.duration_since(*last) < gap => Some(*last + gap - now),
                        _ => {
                            push_recent(&mut r, now);
                            None
                        }
                    }
                };
                match wait {
                    Some(w) => tokio::time::sleep(w).await,
                    None => break,
                }
            }
        } else {
            push_recent(&mut self.recent.locked(), Instant::now());
        }
        if self.rpm() == 0 && self.tpm == 0 {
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
                let rpm_ok = self.rpm() == 0 || requests < self.rpm();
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
        self.complete_with(tier, system, user, &[], schema).await
    }

    async fn complete_with(
        &self,
        tier: Tier,
        system: &str,
        user: &str,
        pictures: &[Picture],
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        let input_estimate = estimate_tokens(system)
            + estimate_tokens(user)
            + PICTURE_TOKENS * pictures.len() as u64;
        let started = Instant::now();
        let mut attempt = 0u32;
        let ((text, usage), waited) = loop {
            self.limiter.acquire(input_estimate).await;
            let asked = Instant::now();
            let answer = match pictures.is_empty() {
                true => self.inner.complete_tier(tier, system, user, schema).await,
                false => {
                    let ask = self
                        .inner
                        .complete_with(tier, system, user, pictures, schema);
                    ask.await
                }
            };
            let err = match answer {
                Ok(r) => break (r, asked.elapsed()),
                Err(e) => e,
            };
            let Some(busy) = err.downcast_ref::<Busy>() else {
                return Err(err);
            };
            // a little more than asked, plus a spread so parallel requests don't all restart at once
            let spread = Duration::from_millis(
                250 + (u64::from(attempt) * 397 + started.elapsed().subsec_millis() as u64) % 1500,
            );
            let mut wait = match busy.wait {
                // "now" again and again would send a request every second
                Some(w) if w < Duration::from_secs(5) && attempt > 0 => w.max(backoff(attempt - 1)),
                Some(w) => w,
                None => backoff(attempt),
            };
            // longer than the app may wait: tried twice more, in case it means something else
            let long = busy.wait.filter(|w| *w > self.busy_wait);
            if long.is_some() && attempt < 2 {
                wait = backoff(attempt);
            }
            wait += spread;
            if started.elapsed() + wait > self.busy_wait || (long.is_some() && attempt >= 2) {
                let mins = self.busy_wait.as_secs() / 60;
                return Err(err.context(if mins == 0 {
                    "the AI gateway is busy (rate limit or overloaded)".to_string()
                } else if let Some(w) = long {
                    let w = crate::ai_trouble::words(w);
                    format!("the AI gateway accepts requests again in about {w}; try again then")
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
            self.limiter.slow_down();
            self.meter.slowed_rpm.store(
                u64::from(self.limiter.slowed().unwrap_or(0)),
                Ordering::Relaxed,
            );
            attempt += 1;
        };
        let (u, estimated) = match usage {
            Some(u) => (u, false),
            None => (
                TokenUsage {
                    input: input_estimate,
                    output: estimate_tokens(&text),
                    cached: 0,
                },
                true,
            ),
        };
        self.meter.add(u, estimated, waited.as_millis() as u64);
        self.meter.slowed_rpm.store(
            u64::from(self.limiter.slowed().unwrap_or(0)),
            Ordering::Relaxed,
        );
        self.limiter.record(u.output).await;
        Ok((text, Some(u)))
    }

    fn meter(&self) -> Option<Arc<Meter>> {
        Some(self.meter.clone())
    }

    fn model_name(&self, tier: Tier) -> String {
        self.inner.model_name(tier)
    }
    fn picture_model(&self) -> String {
        self.inner.picture_model()
    }

    fn adapted(&self, tier: Tier) -> Vec<String> {
        self.inner.adapted(tier)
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

    #[tokio::test(start_paused = true)]
    async fn slows_down_after_the_gateway_limit() {
        let l = RateLimiter::new(0, 0);
        for _ in 0..9 {
            l.acquire(10).await; // a burst: no limits set
        }
        assert_eq!(l.slow_down(), Some(6)); // two thirds of the last minute
        let t0 = tokio::time::Instant::now();
        l.acquire(10).await;
        l.acquire(10).await;
        l.acquire(10).await;
        // evenly spaced: one start per 10 s
        let e = t0.elapsed();
        assert!(
            e >= Duration::from_secs(20) && e < Duration::from_secs(31),
            "{e:?}"
        );
        assert_eq!(l.slow_down(), Some(6)); // 12 in the last minute -> 8, but it never goes back up
                                            // after a quiet while, the normal pace (here: no limit) comes back
        tokio::time::sleep(RECOVER_AFTER).await;
        l.acquire(10).await;
        assert_eq!(l.slowed(), None);
        let t1 = tokio::time::Instant::now();
        for _ in 0..5 {
            l.acquire(10).await;
        }
        assert!(t1.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn too_little_traffic_to_slow_down() {
        let l = RateLimiter::new(0, 0);
        l.acquire(10).await;
        assert_eq!(l.slow_down(), None);
        assert_eq!(l.slowed(), None);
    }

    #[test]
    fn estimates() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        // between two and three characters per token
        let tr = "Kullanıcı ödeme sayfasında kartını seçtiğinde sipariş özetini görmelidir. ";
        let t = tr.repeat(100);
        let each = t.chars().count() as f64 / estimate_tokens(&t) as f64;
        assert!((2.0..3.0).contains(&each), "{each}");
        assert!(estimate_tokens(start_of(&t, 500)).abs_diff(500) < 3);
        assert_eq!(start_of("short", 10), "short");
        let a = Totals {
            input_tokens: 10,
            output_tokens: 5,
            requests: 2,
            estimated_requests: 0,
            busy_retries: 0,
            cached_input_tokens: 0,
            ai_ms: 0,
        };
        let b = Totals {
            input_tokens: 4,
            output_tokens: 1,
            requests: 1,
            estimated_requests: 0,
            busy_retries: 0,
            cached_input_tokens: 0,
            ai_ms: 0,
        };
        assert_eq!(a.since(&b).total(), 10);
    }
}
