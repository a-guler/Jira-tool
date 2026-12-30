//! Requests to the AI server. Servers and models differ in what they accept and where they put the
//! answer: a parameter with another name, no system role, no enforced JSON, answers as a stream,
//! thoughts in a field of their own. What a server refuses is learnt from its message and
//! remembered per model ([`crate::learnt`]), so only the first request pays for it.
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Client;
use serde_json::{json, Value};

use crate::ai::{
    cache_key, retry_wait, temporarily_blocked, Ai, Busy, Declined, Picture, Tier, TooBig,
};
use crate::ai_trouble::{self, declined, UsedUp};
use crate::ai_work::{self, Work};
use crate::config::{ApiStyle, JsonMode, Settings};
use crate::learnt::{Learnt, Role, Way, LEVEL};
use crate::limits::{estimate_tokens, TokenUsage, PICTURE_TOKENS};
use crate::progress::count;
use crate::sync::Locked;

/// An answer this long needs no more room.
const ROOM: u32 = 16_000;
/// Changes to one request before giving up; a normal one needs none.
const MOST_TRIES: usize = 24;
/// A connection closed after this long was closed because nothing came.
const QUIET: Duration = Duration::from_secs(20);
/// An answer that takes longer than this is not asked for a third time when it breaks off.
const LONG: Duration = Duration::from_secs(120);

pub struct Gateway {
    http: Client,
    s: Settings,
    known: Arc<Learnt>,
    /// Refusals in a row that seem to be about the text, not about the key
    turned_down: AtomicU32,
    /// The first wait before asking again after a server error; it doubles
    pause: Duration,
}

/// What a server's refusal says.
enum Says {
    /// The server named what it does not accept
    Known(Way, &'static str),
    /// It did not say: a simpler request may work
    Try(Way),
    No,
}

impl Gateway {
    pub fn new(s: &Settings) -> Result<Self> {
        let mut h = HeaderMap::new();
        for (k, v) in &s.ai_extra_headers {
            h.insert(
                HeaderName::from_bytes(k.as_bytes())?,
                HeaderValue::from_str(v)?,
            );
        }
        // Local servers (Ollama, LM Studio, ...) usually need no key: then send no auth header.
        if !s.ai_api_key.is_empty() {
            let mut auth = HeaderValue::from_str(&format!("{}{}", s.ai_auth_prefix, s.ai_api_key))?;
            auth.set_sensitive(true);
            h.insert(HeaderName::from_bytes(s.ai_auth_header.as_bytes())?, auth);
        }
        let http = crate::http::builder()
            .default_headers(h)
            .timeout(Duration::from_secs(s.ai_timeout_s))
            .build()?;
        Ok(Self {
            http,
            s: s.clone(),
            known: Default::default(),
            turned_down: Default::default(),
            pause: Duration::from_secs(2),
        })
    }

    /// The first wait before asking again after a server error.
    pub fn with_pause(mut self, d: Duration) -> Self {
        self.pause = d;
        self
    }

    /// Start with what is known about this server, and write down what turns out.
    pub fn with_memory(mut self, m: &crate::learnt::Memory) -> Self {
        self.known = m.of(&self.s);
        self
    }

    fn anthropic(&self) -> bool {
        self.s.ai_api_style == ApiStyle::Anthropic
    }

    /// The usual way, before the server refused anything.
    fn usual(&self) -> Way {
        Way::usual(self.s.ai_json_mode)
    }

    fn way(&self, model: &str) -> Way {
        let w = self.known.ways.locked().get(model).cloned();
        w.unwrap_or_else(|| self.usual())
    }

    fn learn(&self, model: &str, w: &Way, what: &str) {
        tracing::warn!("requests to {model} adapted: {what}");
        self.known.ways.locked().insert(model.into(), w.clone());
    }

    /// The model for `tier` and the kind of question that is being asked.
    fn model_for(&self, tier: Tier) -> &str {
        self.s.model_for(tier, Work::now())
    }

    /// The thinking level set for the kind of question that is being asked.
    fn thinking(&self) -> Option<&'static str> {
        let set = self.s.ai_thinking.get(Work::now().name())?;
        ai_work::level(set)
    }

    /// The tokens a request has at most, going by what the server counted earlier.
    fn at_most(&self, model: &str, estimate: u64) -> u64 {
        let each = self.known.counts.locked().get(model).copied();
        (estimate as f64 * each.map_or(1.25, |c| c * 1.05)).ceil() as u64
    }

    /// The server counted `real` tokens where `estimate` were expected. Whether that is a good
    /// deal more than was known.
    fn counted(&self, model: &str, estimate: u64, real: u64) -> bool {
        if estimate < 200 || real == 0 {
            return false;
        }
        let now = real as f64 / estimate as f64;
        // not a count of this text
        if !(0.4..8.0).contains(&now) {
            return false;
        }
        let mut all = self.known.counts.locked();
        let old = all.get(model).copied();
        // texts differ: up at once, down slowly
        let new = old.map_or(now, |o| if now > o { now } else { o * 0.8 + now * 0.2 });
        all.insert(model.into(), new);
        new > old.unwrap_or(1.0) * 1.03
    }

    /// Room for the answer to a request of `input` tokens (None: the server decides).
    fn room(&self, w: &Way, input: u64) -> Option<u32> {
        let set = match (w.room, self.s.ai_max_tokens) {
            (Some(a), b) => Some(a.max(b.unwrap_or(0))),
            (None, b) => b.or(self.anthropic().then_some(32_000)),
        }?;
        let mut n = set.min(w.most.unwrap_or(u32::MAX));
        if let Some(c) = w.context {
            let left = i64::from(c) - input as i64 - 64;
            n = n.min(left.clamp(256, i64::from(u32::MAX)) as u32);
        }
        Some(n)
    }

    #[allow(clippy::too_many_arguments)]
    fn chat_request(
        &self,
        w: &Way,
        model: &str,
        system: &str,
        user: &str,
        pictures: &[Picture],
        schema: Option<&Value>,
        input: u64,
    ) -> Value {
        let content = |text: String| {
            if pictures.is_empty() {
                return json!(text);
            }
            let (word, picture) = match w.responses {
                true => ("input_text", "input_image"),
                false => ("text", "image_url"),
            };
            let shown = pictures.iter().map(|p| match w.responses {
                true => json!({"type": picture, "image_url": p.url()}),
                false => json!({"type": picture, "image_url": {"url": p.url()}}),
            });
            let mut all: Vec<Value> = shown.collect();
            all.push(json!({"type": word, "text": text}));
            json!(all)
        };
        let messages = match w.role {
            Role::User => {
                json!([{"role": "user", "content": content(format!("{system}\n\n{user}"))}])
            }
            r => json!([
                {"role": if r == Role::System { "system" } else { "developer" }, "content": system},
                {"role": "user", "content": content(user.to_string())}
            ]),
        };
        let mut b = json!({"model": model});
        if w.responses {
            b["input"] = messages;
        } else {
            b["messages"] = messages;
        }
        let limit = if w.responses {
            "max_output_tokens"
        } else {
            w.limit.as_str()
        };
        if let Some(n) = self.room(w, input) {
            b[limit] = json!(n);
        }
        if self.s.ai_prompt_cache {
            b["prompt_cache_key"] = json!(cache_key(model, system));
        }
        if let Some(l) = self.thinking().and_then(|l| w.level(l)) {
            if w.pass_level {
                b["allowed_openai_params"] = json!([LEVEL]);
            }
            match w.responses {
                true => b["reasoning"] = json!({"effort": l}),
                false => b[LEVEL] = json!(l),
            }
        }
        for (k, v) in &self.s.ai_extra_body {
            b[k] = v.clone();
        }
        if let Some(sch) = schema {
            let format = match w.format {
                JsonMode::Schema if w.responses => {
                    json!({"type": "json_schema", "name": "response", "schema": sch, "strict": false})
                }
                JsonMode::Schema => json!({"type": "json_schema",
                    "json_schema": {"name": "response", "schema": sch, "strict": false}}),
                JsonMode::Object => json!({"type": "json_object"}),
                JsonMode::Off => Value::Null,
            };
            if !format.is_null() {
                if w.responses {
                    b["text"] = json!({"format": format});
                } else {
                    b["response_format"] = format;
                }
            }
        }
        if w.stream {
            b["stream"] = json!(true);
            if !w.responses {
                b["stream_options"] = json!({"include_usage": true});
            }
        }
        b
    }

    fn anthropic_request(
        &self,
        w: &Way,
        model: &str,
        system: &str,
        user: &str,
        pictures: &[Picture],
        input: u64,
    ) -> (Value, Vec<(&'static str, &'static str)>) {
        let content = if pictures.is_empty() {
            json!(user)
        } else {
            let shown = pictures.iter().map(|p| {
                json!({"type": "image",
                    "source": {"type": "base64", "media_type": p.mime, "data": p.base64()}})
            });
            let mut all: Vec<Value> = shown.collect();
            all.push(json!({"type": "text", "text": user}));
            json!(all)
        };
        let mut b = json!({
            "model": model,
            "max_tokens": self.room(w, input),
            "system": system,
            "messages": [{"role": "user", "content": content}],
            "output_config": {"effort": self.thinking().unwrap_or("high")},
        });
        if self.s.ai_prompt_cache && !w.without.contains("cache_control") {
            // cache the instructions; the user message starts with what batches share (the brief)
            b["system"] =
                json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]);
        }
        let old = w.without.contains("anthropic-version");
        let mut extra = vec![(
            "anthropic-version",
            if old { "2023-06-01" } else { "2026-10-21" },
        )];
        if self.s.ai_anthropic_fallbacks && !w.without.contains("fallbacks") {
            // On a policy decline, the API re-runs the request on a fallback model in the same call.
            b["fallbacks"] = json!("default");
            extra.push(("anthropic-beta", "server-side-fallback-2026-07-01"));
        }
        if w.stream {
            b["stream"] = json!(true);
        }
        for (k, v) in &self.s.ai_extra_body {
            b[k] = v.clone();
        }
        (b, extra)
    }

    /// One POST. A busy gateway (429, 503, 529) is returned as a [`Busy`] error with the wait it
    /// asked for: the caller ([`crate::limits::Metered`]) pauses every request and retries for
    /// longer.
    async fn post(
        &self,
        url: &str,
        body: &Value,
        extra: &[(&str, &str)],
    ) -> Result<(u16, Value, Option<Duration>)> {
        let mut rb = self.http.post(url).json(body);
        for (k, v) in extra {
            rb = rb.header(*k, *v);
        }
        let resp = rb.send().await?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let text = resp.text().await?;
        let v: Value = serde_json::from_str(&text)
            .ok()
            .or_else(|| error_in_pieces(&text))
            .unwrap_or(Value::String(text));
        // some gateways put an error into an answer that says it is fine
        let inside = error_inside(&v);
        let status = match (status, inside) {
            (200..300, Some(code)) => code,
            _ => status,
        };
        let wait = retry_wait(&headers, &v);
        if ai_trouble::used_up(status, &v, wait) {
            return Err(UsedUp(format!("{} ({status})", said(&v))).into());
        }
        let blocked = || temporarily_blocked(status, &v) && !declined(&said(&v));
        if matches!(status, 429 | 503 | 529) || blocked() {
            return Err(Busy {
                status,
                wait,
                detail: said(&v),
            }
            .into());
        }
        Ok((status, v, wait))
    }

    async fn ask(
        &self,
        model: &str,
        system: &str,
        user: &str,
        pictures: &[Picture],
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        let estimate = estimate_tokens(system)
            + estimate_tokens(user)
            + PICTURE_TOKENS * pictures.len() as u64;
        let session = self.s.ai_session_header.trim().to_string();
        let key = cache_key(model, system);
        let base = &self.s.ai_base_url;
        let _turn = self.known.turn(model, self.pause * 2).await;
        let mut way = self.way(model);
        // a change the server did not ask for by name: kept only if it helps
        let mut trying = false;
        let (mut broken, mut errors, mut empty, mut grown, mut open) = (0u32, 0u32, 0, 0, 0u32);
        let mut first_refusal: Option<anyhow::Error> = None;
        // this once without the thinking level, although the model knows it
        let mut no_level = false;
        for _ in 0..MOST_TRIES {
            let input = self.at_most(model, estimate);
            let (url, body, mut extra) = if self.anthropic() {
                // Base URL may or may not already end in /v1
                let (b, extra) = self.anthropic_request(&way, model, system, user, pictures, input);
                (
                    format!("{}/v1/messages", base.trim_end_matches("/v1")),
                    b,
                    extra,
                )
            } else {
                let b = self.chat_request(&way, model, system, user, pictures, schema, input);
                let v1 = if way.v1 { "/v1" } else { "" };
                let end = if way.responses {
                    "responses"
                } else {
                    "chat/completions"
                };
                (format!("{base}{v1}/{end}"), b, vec![])
            };
            let mut body = body;
            if let Some(o) = body.as_object_mut() {
                way.without.iter().for_each(|k| drop(o.remove(k)));
                if no_level {
                    o.remove(LEVEL);
                }
                // a long answer broke off: with less thinking it is there sooner
                if open > 0 && o.contains_key(LEVEL) && !way.not_levels.contains("low") {
                    o.insert(LEVEL.into(), json!("low"));
                }
                // the level in the form that other gateways know
                if way.other_level && !no_level {
                    if let Some(l) = self.thinking().and_then(|l| way.level(l)) {
                        o.insert("reasoning".into(), json!({"effort": l}));
                    }
                }
            }
            if !session.is_empty() {
                extra.push((&session, &key));
            }
            let format = format_of(&body);
            let known = |s: &Self| {
                s.known
                    .proven
                    .locked()
                    .contains(&(model.into(), format.clone()))
            };

            let asked = Instant::now();
            let (status, v, wait) = match self.post(&url, &body, &extra).await {
                Ok(r) => r,
                Err(e) => {
                    let Some(net) = e.downcast_ref::<reqwest::Error>() else {
                        return Err(e);
                    };
                    if net.is_timeout() && !net.is_connect() {
                        return Err(e.context(TooBig::answer(format!(
                            "the AI did not answer within {} seconds",
                            self.s.ai_timeout_s
                        ))));
                    }
                    broken += 1;
                    let closed = !net.is_connect() && !net.is_builder();
                    // something in between closes connections on which nothing comes for a
                    // while: an answer in pieces keeps it open
                    let quiet = broken > 1 || asked.elapsed() > QUIET;
                    if closed && quiet && !way.stream && !way.without.contains("stream") {
                        way.stream = true;
                        trying = true;
                    } else if broken > if closed { 3 } else { 2 } {
                        return Err(ai_trouble::lost(net, &url, broken).into());
                    }
                    tokio::time::sleep(self.pause * broken / 2).await;
                    continue;
                }
            };

            if (200..300).contains(&status) {
                let a = Said::read(&v);
                let usage = usage_of(&v).or(a.usage);
                if let Some(why) = a.declined {
                    return Err(
                        anyhow!("model declined the request: {why}").context(Declined::ByFilter)
                    );
                }
                // the connection ended in the middle of the answer, unless this server never
                // says that an answer is finished
                if a.open && !way.endless && !a.cut {
                    open += 1;
                    let whole = finished(&a.text);
                    // a long answer that broke off twice does so again
                    let long = asked.elapsed() > LONG;
                    if open <= if long { 1 } else { 2 } {
                        tracing::warn!("the answer of {model} broke off; asking again");
                        tokio::time::sleep(self.pause * open / 4).await;
                        continue;
                    }
                    if !whole {
                        return Err(anyhow::Error::msg(TooBig::answer(format!("the connection to the AI gateway broke off in the middle of the answer, {open} times: {url}"))));
                    }
                    let mut w = way.clone();
                    w.endless = true;
                    self.learn(model, &w, "answers without an end mark");
                    way = w;
                }
                let sent = ["max_tokens", "max_completion_tokens", "max_output_tokens"]
                    .iter()
                    .find_map(|k| body[*k].as_u64());
                if a.cut && grown < 2 {
                    // all of it went into thinking, or the server's own limit is small
                    let used = usage.map_or_else(|| estimate_tokens(&a.text), |u| u.output);
                    let want = match (a.text.trim().is_empty(), sent) {
                        (true, Some(n)) => Some((n * 4).max(ROOM.into())),
                        (true, None) => Some(u64::from(ROOM) * 2),
                        (false, None) if used < 12_000 => Some(ROOM.into()),
                        _ => None,
                    };
                    let before = self.room(&way, input);
                    if let Some(n) = want {
                        let mut w = way.clone();
                        w.room = Some(n.min(100_000) as u32);
                        if self.room(&w, input) > before {
                            grown += 1;
                            self.learn(model, &w, "more room for the answer");
                            way = w;
                            continue;
                        }
                    }
                }
                if let (Some(u), true) = (usage, pictures.is_empty()) {
                    self.counted(model, estimate, u.input);
                }
                if !a.text.trim().is_empty() {
                    self.turned_down.store(0, Relaxed);
                    self.known.proven.locked().insert((model.into(), format));
                    if trying {
                        self.learn(model, &way, "a simpler request");
                    }
                    if let Some(l) = body[LEVEL].as_str() {
                        self.known.doubts.store(0, Relaxed);
                        let known = (model.to_string(), l.to_string());
                        self.known.levels.locked().insert(known);
                    }
                    self.known.keep(model);
                    self.count_thinking(&body, &a.text, &v, usage);
                    return Ok((a.text, usage));
                }
                if a.cut {
                    let n = sent.map_or(String::new(), |n| format!(" ({n})"));
                    return Err(anyhow!(
                        "the model used its whole answer limit{n} for thinking and wrote no answer"
                    )
                    .context(TooBig::answer("raise \"Max answer tokens\" in Settings → Speed and limits, or choose a model that thinks less")));
                }
                if let Value::String(t) = &v {
                    if t.trim_start().starts_with('<') {
                        bail!("the address answered with a web page instead of an AI answer; check it in Settings → AI server (it often ends in /v1): {url}");
                    }
                }
                empty += 1;
                tracing::warn!("empty answer from {model}: {}", clip(&v.to_string(), 500));
                match empty {
                    1 | 2 => tokio::time::sleep(self.pause / 4).await,
                    // enforcing the form can leave a model with nothing to say
                    3 if format != "-" => {
                        way.format = JsonMode::Off;
                        trying = true;
                    }
                    _ => bail!(
                        "empty or unexpected answer from the model server: {}",
                        clip(&v.to_string(), 600)
                    ),
                }
                continue;
            }

            let text = said(&v);
            // another request learnt it in the meantime
            let now = self.way(model);
            let started = self.known.ways.locked().contains_key(model);
            if !trying && started && now != way && matches!(status, 400 | 404 | 422) {
                way = now;
                continue;
            }
            match status {
                // a proxy that does not wait for a long answer passes one on that comes in pieces
                408 | 504 | 524 => {
                    errors += 1;
                    if !way.stream && !way.without.contains("stream") {
                        way.stream = true;
                        trying = true;
                    } else if errors > 2 {
                        return Err(anyhow!("AI gateway returned {status}: {text}").context(
                            TooBig::answer("the AI needed longer than the gateway waits"),
                        ));
                    } else {
                        tokio::time::sleep(self.pause).await;
                    }
                    continue;
                }
                413 => {
                    return Err(anyhow!("AI gateway returned {status}: {text}")
                        .context(TooBig::text("the request is too long for the AI gateway")))
                }
                500 | 502 | 520..=523 => {
                    errors += 1;
                    // some servers fail on a format they do not know instead of refusing it
                    if errors == 2 && format != "-" && !known(self) {
                        way.format = way.format.weaker().unwrap_or(JsonMode::Off);
                        trying = true;
                        errors = 0;
                    } else if errors > 3 {
                        return Err(ai_trouble::refused(status, &text, model, &url));
                    } else {
                        let wait = wait
                            .unwrap_or(self.pause * 2u32.pow(errors - 1))
                            .min(Duration::from_secs(60));
                        tracing::warn!("gateway returned {status}, retrying in {wait:?}");
                        tokio::time::sleep(wait).await;
                    }
                    continue;
                }
                400 | 403 | 404 | 405 | 415 | 422 | 446 | 451 | 501 => {}
                _ => return Err(ai_trouble::refused(status, &text, model, &url)),
            }
            let proven = self.known.answered(model);
            // the key worked a moment ago, so it is this text that a filter does not let through
            let text_alone = || proven && self.turned_down.fetch_add(1, Relaxed) < 8;
            let filter = match status {
                446 | 451 => Some(Declined::ByFilter),
                _ if declined(&text) => Some(Declined::ByFilter),
                403 if text_alone() => Some(Declined::Alone),
                _ => None,
            };
            if let Some(why) = filter {
                return Err(anyhow!("AI gateway returned {status}: {text}").context(why));
            }
            let refused = ai_trouble::refused(status, &text, model, &url);
            if status == 403 {
                return Err(refused);
            }
            first_refusal.get_or_insert(refused);
            let sent = body_limit(&body).and_then(|k| body[k].as_u64());
            let more = tokens_counted(&text.to_lowercase(), sent)
                .is_some_and(|real| self.counted(model, estimate, real));
            let input = self.at_most(model, estimate);
            // a level that the model has answered with is not given up after one refusal, which
            // may only repeat the request
            if let Some(l) = body[LEVEL].as_str().filter(|_| names(&text, LEVEL)) {
                let known = (model.to_string(), l.to_string());
                if self.known.levels.locked().contains(&known) {
                    tracing::warn!(
                        "{model} refused the thinking level it accepted before; the server said: {}",
                        clip(&text, 300)
                    );
                    if self.known.doubts.fetch_add(1, Relaxed) < 3 {
                        no_level = true;
                        continue;
                    }
                    self.known.levels.locked().remove(&known);
                }
            }
            let hopeless = proven || self.known.hopeless.locked().contains(model);
            match self.after_refusal(&way, &body, status, &text, (input, more), hopeless)? {
                Says::Known(w, what) => {
                    if !trying {
                        let said = clip(&text, 300);
                        self.learn(model, &w, &format!("{what}; the server said: {said}"));
                    }
                    way = w;
                }
                Says::Try(w) => {
                    trying = true;
                    way = w;
                }
                Says::No => {
                    if trying {
                        self.known.hopeless.locked().insert(model.into());
                    }
                    return Err(first_refusal.unwrap_or_else(|| anyhow!(text)));
                }
            }
        }
        Err(first_refusal.unwrap_or_else(|| anyhow!("the AI gateway did not answer")))
    }

    /// For the diagnostics: how much of what the model writes is thinking, and whether it is told
    /// how much to think.
    fn count_thinking(&self, body: &Value, text: &str, v: &Value, usage: Option<TokenUsage>) {
        use crate::diagnostics::{NO_LEVEL, THINKING, THOUGHT, WRITTEN};
        let sent = [LEVEL, "reasoning", "output_config"].iter();
        if self.thinking().is_some() && !sent.clone().any(|k| body.get(*k).is_some()) {
            count(THINKING, NO_LEVEL, 1);
        }
        let Some(u) = usage else { return };
        let details = ["completion_tokens_details", "output_tokens_details"];
        let told = (details.iter()).find_map(|d| v["usage"][*d]["reasoning_tokens"].as_u64());
        let answer = text.rsplit("</think>").next().unwrap_or(text);
        let about = || u.output.saturating_sub(estimate_tokens(answer));
        let thought = told.filter(|n| *n > 0).unwrap_or_else(about);
        count(THINKING, WRITTEN, u.output as usize);
        count(THINKING, THOUGHT, thought.min(u.output) as usize);
    }

    /// What to change after a refusal, from the server's message.
    fn after_refusal(
        &self,
        way: &Way,
        body: &Value,
        status: u16,
        text: &str,
        // the tokens of the request, and whether they are more than was known when it was made
        (input, more): (u64, bool),
        hopeless: bool,
    ) -> Result<Says> {
        let t = text.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
        let mut w = way.clone();
        let limit = body_limit(body);
        let sent = limit.and_then(|k| body[k].as_u64()).unwrap_or(0);
        let no = has(&[
            "not support",
            "unsupported",
            "unrecognized",
            "unrecognised",
            "unknown",
            "not permitted",
            "not allowed",
            "unexpected",
            "extra input",
            "deprecated",
            "not enabled",
            "instead",
            "invalid",
            "desteklenm",
        ]);
        let about_room = has(&[
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "max_new_tokens",
            "completion tokens",
            "output tokens",
        ]);

        // the request and the room for the answer together are more than the model can hold
        if let Some(c) = context_size(&t) {
            let room = limit.is_some() || t.contains("in the completion");
            if room && (way.context != Some(c) || more) && input + 300 < u64::from(c) {
                w.context = Some(c);
                w.room = w.room.or(limit.is_none().then_some(ROOM));
                return Ok(Says::Known(w, "the model's context size"));
            }
        }
        if too_long(&t) && !(about_room && has(&["at most", "maximum allowed number of output"])) {
            let mut big = TooBig::text("the request is too long for the model");
            big.fits = context_size(&t).map(|c| {
                let c = f64::from(c);
                let room = (sent as f64).clamp(512.0, (c / 4.0).max(512.0));
                (c - room) / input.max(1) as f64
            });
            return Err(anyhow!("AI gateway returned {status}: {text}").context(big));
        }
        if about_room {
            // "this model supports at most 8192 completion tokens"
            let most = numbers(&t)
                .into_iter()
                .filter(|n| (256..sent).contains(n))
                .max();
            if let Some(n) = most.filter(|_| limit.is_some()) {
                w.most = Some(n as u32);
                return Ok(Says::Known(w, "shorter answers"));
            }
            if limit.is_none() && has(&["required", "missing", "must be"]) {
                w.room = Some(ROOM);
                w.without.remove(&w.limit);
                return Ok(Says::Known(w, "a limit for the answer"));
            }
            if let (Some(k), true, false) = (limit, no, self.anthropic()) {
                if k == "max_tokens" && !way.without.contains("max_completion_tokens") {
                    w.limit = "max_completion_tokens".into();
                    // set by hand in the extra parameters
                    if self.s.ai_extra_body.contains_key(k) {
                        w.without.insert(k.into());
                        w.room = self.s.ai_extra_body[k].as_u64().map(|n| n as u32);
                    }
                } else {
                    w.without.insert(k.into());
                }
                return Ok(Says::Known(w, "the answer limit under its other name"));
            }
        }
        if !self.anthropic() && !way.responses && has(&["v1/responses", "responses api"]) {
            w.responses = true;
            return Ok(Says::Known(w, "the \"responses\" address"));
        }
        // the instructions' role
        let role = has(&["system", "developer", "role"])
            && has(&[
                "role",
                "system message",
                "system instruction",
                "system prompt",
            ])
            && (no || has(&["only", "must", "expected", "one of"]));
        if role && !self.anthropic() && way.role != Role::User {
            w.role = if has(&["developer"]) && way.role == Role::System {
                Role::Developer
            } else {
                Role::User
            };
            return Ok(Says::Known(w, "the instructions in another role"));
        }
        let format = body.get("response_format").is_some() || body.get("text").is_some();
        if format
            && has(&[
                "response_format",
                "response format",
                "json_schema",
                "json_object",
                "json schema",
                "json mode",
                "json_mode",
                "structured",
                "guided",
                "grammar",
                "schema",
                "text.format",
            ])
        {
            w.format = way.format.weaker().unwrap_or(JsonMode::Off);
            return Ok(Says::Known(w, "a weaker or no enforced answer format"));
        }
        if self.anthropic() {
            for (words, part) in [
                (&["cache_control"][..], "cache_control"),
                (&["anthropic-version"], "anthropic-version"),
                (&["fallback", "anthropic-beta", "beta header"], "fallbacks"),
                (&["output_config", "effort"], "output_config"),
            ] {
                if has(words) && w.without.insert(part.into()) {
                    return Ok(Says::Known(w, "without a newer parameter"));
                }
            }
        }
        // the thinking level: another one, or in the form this gateway wants
        let place = if way.responses { "reasoning" } else { LEVEL };
        let level = body[place]["effort"].as_str().or(body[place].as_str());
        if let (Some(l), true, false) = (
            level,
            names(&t, place),
            self.s.ai_extra_body.contains_key(place),
        ) {
            if t.contains("allowed_openai_params") && !way.pass_level && !way.responses {
                w.pass_level = true;
                return Ok(Says::Known(
                    w,
                    "the thinking level with allowed_openai_params",
                ));
            }
            let value = names(&t, l)
                || has(&["one of", "should be", "invalid value", "valid values"])
                || has(&["supported values", "invalid_value"]);
            if value && !self.anthropic() {
                w.not_levels.insert(l.into());
                if self.thinking().and_then(|l| w.level(l)).is_some() {
                    return Ok(Says::Known(w, "another thinking level"));
                }
            }
        }
        // the level is not known by this name: some gateways take it as "reasoning"
        if level.is_some()
            && names(&t, place)
            && !way.responses
            && !self.anthropic()
            && !way.other_level
            && !way.without.contains("reasoning")
        {
            w.without.insert(LEVEL.into());
            w.other_level = true;
            return Ok(Says::Known(w, "the thinking level as \"reasoning\""));
        }
        // also where the server does not say what it minds: this was the app's own guess
        if way.other_level {
            w.other_level = false;
            w.without.insert("reasoning".into());
            return Ok(Says::Known(w, "without a thinking level"));
        }
        // any other part it names, the longest name first ("stream_options" before "stream")
        let mut parts: Vec<&String> = body
            .as_object()
            .into_iter()
            .flat_map(|o| o.keys())
            .filter(|k| !["model", "messages", "input", "system"].contains(&k.as_str()))
            .collect();
        parts.sort_by_key(|k| std::cmp::Reverse(k.len()));
        if let Some(k) = parts.into_iter().find(|k| names(&t, k)) {
            w.without.insert(k.clone());
            if k == "stream" {
                w.stream = false;
            }
            return Ok(Says::Known(w, "without a parameter it does not know"));
        }
        if matches!(status, 404 | 405) {
            // the address without its "/v1"
            let base = &self.s.ai_base_url;
            let model = has(&["model", "deployment"]);
            if !self.anthropic() && !model && !way.v1 && !base.ends_with("/v1") && !hopeless {
                w.v1 = true;
                return Ok(Says::Try(w));
            }
            return Ok(Says::No);
        }
        let model = has(&["model"]) && has(&["not found", "not exist", "unknown model", "no such"]);
        if hopeless || model {
            return Ok(Says::No);
        }
        // "Bad Request" and no more: leave out what not every server knows, one kind at a time
        if format {
            w.format = way.format.weaker().unwrap_or(JsonMode::Off);
            return Ok(Says::Try(w));
        }
        let keep = ["model", "messages", "input", "system", "max_tokens"];
        let more: Vec<String> = body
            .as_object()
            .into_iter()
            .flat_map(|o| o.keys())
            .filter(|k| !keep.contains(&k.as_str()))
            .cloned()
            .collect();
        if !more.is_empty() || (self.anthropic() && !way.without.contains("cache_control")) {
            w.without.extend(more);
            w.without.insert("cache_control".into());
            w.stream = false;
            return Ok(Says::Try(w));
        }
        if !self.anthropic() {
            if limit.is_some() {
                w.without.insert("max_tokens".into());
                return Ok(Says::Try(w));
            }
            if way.role != Role::User {
                w.role = Role::User;
                return Ok(Says::Try(w));
            }
        }
        Ok(Says::No)
    }
}

/// The name of a request's limit for the answer.
fn body_limit(body: &Value) -> Option<&'static str> {
    ["max_tokens", "max_completion_tokens", "max_output_tokens"]
        .into_iter()
        .find(|k| body.get(*k).is_some())
}

/// How many tokens the server counted in a request it found too long: "you requested 8721 tokens
/// (4625 in the messages, 4096 in the completion)", "your request has 4625 input tokens".
/// `room`: what was asked for the answer.
fn tokens_counted(t: &str, room: Option<u64>) -> Option<u64> {
    static P: OnceLock<[Regex; 2]> = OnceLock::new();
    let [input, whole] = P.get_or_init(|| {
        [
            r"(\d[\d,]*)\s*(?:tokens?\s*)?(?:in (?:the|your) (?:messages|prompt|input)|input tokens|prompt tokens|of text input)|(?:prompt|input|messages)(?: is too long:?| contains?| (?:has|have)| resulted in)[^\d]{0,20}(\d[\d,]*)",
            r"(?:requested|resulted in)[^\d]{0,20}(\d[\d,]*)",
        ]
        .map(|p| Regex::new(p).unwrap())
    });
    let number = |m: regex::Match| m.as_str().replace(',', "").parse::<u64>().ok();
    if let Some(c) = input.captures(t) {
        return number(c.get(1).or(c.get(2))?).filter(|n| *n > 0);
    }
    let all = number(whole.captures(t)?.get(1)?)?;
    Some(all.saturating_sub(room.unwrap_or(0))).filter(|n| *n > 0)
}

/// The enforced format of a request, "-" for none.
fn format_of(body: &Value) -> String {
    let f = [&body["response_format"], &body["text"]["format"]];
    f.iter()
        .find_map(|f| f["type"].as_str())
        .unwrap_or("-")
        .to_string()
}

/// Whether a message names a parameter, as a word of its own.
fn names(text: &str, param: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    text.match_indices(param)
        .any(|(i, m)| !word(text[..i].chars().last()) && !word(text[i + m.len()..].chars().next()))
}

/// The numbers of a message, "8,192" included.
pub(crate) fn numbers(t: &str) -> Vec<u64> {
    static N: OnceLock<Regex> = OnceLock::new();
    let n = N.get_or_init(|| Regex::new(r"\d{1,3}(?:,\d{3})+|\d+").unwrap());
    n.find_iter(t)
        .filter_map(|m| m.as_str().replace(',', "").parse().ok())
        .collect()
}

/// "maximum context length is 8192 tokens".
fn context_size(t: &str) -> Option<u32> {
    static C: OnceLock<Regex> = OnceLock::new();
    let c = C.get_or_init(|| {
        Regex::new(r"(?:context (?:length|window|size)|n_ctx|context_length)[^\d]{0,40}(\d[\d,]*)")
            .unwrap()
    });
    let n: u32 = c.captures(t)?[1].replace(',', "").parse().ok()?;
    (n >= 512).then_some(n)
}

pub(crate) fn too_long(t: &str) -> bool {
    [
        "context length",
        "context window",
        "context_length",
        "context size",
        "maximum context",
        "exceed_context",
        "n_ctx",
        "too long",
        "too many tokens",
        "too many input tokens",
        "input tokens exceed",
        "reduce the length",
        "request too large",
        "payload too large",
        "input is too large",
        "token limit",
        "çok uzun",
    ]
    .iter()
    .any(|w| t.contains(w))
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect::<String>() + "…"
    }
}

/// The message of an error answer, without the JSON around it.
pub fn said(v: &Value) -> String {
    let text = match v {
        // a web page of a proxy: its text
        Value::String(s) if s.trim_start().starts_with('<') => {
            static T: OnceLock<Regex> = OnceLock::new();
            let tags = T.get_or_init(|| {
                Regex::new(r"(?is)<(?:script|style)\b.*?</(?:script|style)>|<[^>]*>").unwrap()
            });
            let t = tags.replace_all(s, " ");
            t.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        Value::String(s) => s.trim().to_string(),
        v => {
            let e = &v["error"];
            let message = [
                &e["message"],
                e,
                &v["message"],
                &v["detail"],
                &v["errors"][0]["message"],
                &v["msg"],
                &v["error_description"],
            ]
            .into_iter()
            .find_map(|m| m.as_str().filter(|m| !m.trim().is_empty()));
            match message {
                Some(m) => {
                    let code = e["code"].as_str().or(e["type"].as_str());
                    // what is behind a gateway's own message says more
                    let raw = e["metadata"]["raw"]
                        .as_str()
                        .or(e["innererror"]["message"].as_str());
                    let mut t = m.to_string();
                    for more in [code, raw, e["param"].as_str()].into_iter().flatten() {
                        if !t.contains(more) {
                            t.push_str(&format!(" ({more})"));
                        }
                    }
                    t
                }
                None => v.to_string(),
            }
        }
    };
    clip(&text, 600)
}

/// The status of an error inside an answer with status 200.
fn error_inside(v: &Value) -> Option<u16> {
    let e = v.get("error").filter(|e| !e.is_null())?;
    let whole = |c: &Value| c["finish_reason"] != "error" && c["error"].is_null();
    let answered = v["choices"].as_array().is_some_and(|c| c.iter().any(whole));
    if answered || v["content"].is_array() || e == &json!(false) || e == &json!("") {
        return None;
    }
    let code = [&e["code"], &e["status"], &v["code"], &v["status"]]
        .into_iter()
        .find_map(|c| c.as_u64().or_else(|| c.as_str()?.parse().ok()))
        .filter(|c| (400..600).contains(c));
    let kind = e["type"].as_str().or(e["code"].as_str());
    let kind = kind.unwrap_or_default().to_lowercase();
    let status = match () {
        _ if kind.contains("overloaded") => 529,
        _ if kind.contains("rate_limit") || said(v).to_lowercase().contains("rate limit") => 429,
        _ if kind.contains("content_filter") || kind == "invalid_request_error" => 400,
        _ => 502,
    };
    Some(code.map_or(status, |c| c as u16))
}

/// The parts of an answer in pieces: `data: {…}` lines, or one JSON object per line.
fn parts(s: &str) -> Vec<Value> {
    s.lines()
        .map(str::trim)
        .map(|l| l.strip_prefix("data:").map_or(l, str::trim))
        .filter(|l| l.starts_with('{'))
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The error an answer in pieces ends with: what came before it is not the whole answer.
fn error_in_pieces(s: &str) -> Option<Value> {
    let error = |p: Value| {
        let e = [
            &p["error"],
            &p["response"]["error"],
            &p["choices"][0]["error"],
        ]
        .into_iter()
        .find(|e| e.is_object() || e.as_str().is_some_and(|t| !t.is_empty()))?;
        Some(json!({"error": e, "code": p["code"], "status": p["status"]}))
    };
    parts(s).into_iter().find_map(error)
}

/// Why an answer ends before it is complete.
const CUT: &[&str] = &[
    "length",
    "max_tokens",
    "max_output_tokens",
    "model_length",
    "model_context_window_exceeded",
];
/// Why an answer ends when a filter stopped it.
const FILTERED: &[&str] = &["refusal", "content_filter", "safety", "prohibited_content"];
const STOPPED: &str = "its content filter stopped the answer";

/// Whether a text holds an answer up to its end.
fn finished(text: &str) -> bool {
    let end = text.trim_end().trim_end_matches('`').trim_end();
    end.ends_with('}') && crate::ai::extract_json(text).is_ok()
}

/// What an answer says, wherever the server put it.
#[derive(Debug, Default)]
struct Said {
    text: String,
    /// It ended at the limit for its length
    cut: bool,
    declined: Option<String>,
    usage: Option<TokenUsage>,
    /// It came in pieces, and the one that says it is finished is missing
    open: bool,
}

/// The text of a message's content: a text, or parts of which some are thoughts.
fn content(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter(|p| {
                !matches!(
                    p["type"].as_str(),
                    Some("thinking" | "reasoning" | "redacted_thinking" | "tool_use")
                ) && p["thought"] != true
            })
            .map(|p| match p {
                Value::String(s) => s.clone(),
                p => match &p["text"] {
                    Value::Null => content(&p["content"]),
                    // {"text": {"value": …}}
                    Value::Object(o) => content(o.get("value").unwrap_or(&Value::Null)),
                    t => content(t),
                },
            })
            .collect(),
        // the JSON itself instead of its text
        Value::Object(o) if !o.is_empty() => match (&v["text"], &v["parts"]) {
            (Value::String(s), _) => s.clone(),
            (_, p @ Value::Array(_)) => content(p),
            _ => v.to_string(),
        },
        _ => String::new(),
    }
}

/// The arguments of a function the model called instead of answering.
fn arguments(m: &Value) -> String {
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Object(_) => v.to_string(),
        _ => String::new(),
    };
    let call = &m["tool_calls"][0]["function"]["arguments"];
    let old = &m["function_call"]["arguments"];
    let part = m["content"]
        .as_array()
        .and_then(|a| a.iter().find(|p| p["type"] == "tool_use"))
        .map_or(&Value::Null, |p| &p["input"]);
    [call, old, part]
        .into_iter()
        .map(text)
        .find(|t| !t.is_empty())
        .unwrap_or_default()
}

impl Said {
    fn read(v: &Value) -> Self {
        if let Value::String(s) = v {
            return Self::pieces(s);
        }
        let roots = [
            v,
            &v["data"],
            &v["result"],
            &v["response"],
            &v["body"],
            &v[0],
        ];
        for r in roots {
            let a = Self::one(r);
            if !a.text.trim().is_empty() || a.cut || a.declined.is_some() {
                return a;
            }
        }
        Self::default()
    }

    fn one(v: &Value) -> Self {
        let c = &v["choices"][0];
        let google = &v["candidates"][0];
        let m = [&c["message"], &c["delta"], &v["message"]]
            .into_iter()
            .find(|m| m.is_object())
            .unwrap_or(v);
        let ended = [
            &c["finish_reason"],
            &c["native_finish_reason"],
            &v["stop_reason"],
            &v["done_reason"],
            &google["finishReason"],
            &v["incomplete_details"]["reason"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
        let is = |w: &[&str]| ended.iter().any(|e| w.contains(&e.as_str()));
        let mut text = content(&m["content"]);
        if text.trim().is_empty() {
            text = arguments(m);
        }
        if text.trim().is_empty() {
            text = [
                &m["parsed"],
                &c["text"],
                &v["output_text"],
                &google["content"],
                &v["generated_text"],
                &v["completion"],
            ]
            .into_iter()
            .map(content)
            .find(|t| !t.trim().is_empty())
            .unwrap_or_default();
        }
        if text.trim().is_empty() {
            // the "responses" address: messages among other output
            text = v["output"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|o| o["type"] != "reasoning")
                .map(|o| content(&o["content"]))
                .collect();
        }
        if text.trim().is_empty() {
            text = v["response"].as_str().unwrap_or_default().to_string();
        }
        let cut = is(CUT);
        // some servers take the whole answer for a thought
        if text.trim().is_empty() && !cut {
            text = ["reasoning_content", "reasoning", "thinking"]
                .iter()
                .filter_map(|k| m[*k].as_str())
                .find(|t| t.contains('{') && t.contains('}'))
                .unwrap_or_default()
                .to_string();
        }
        let refusal = m["refusal"]
            .as_str()
            .filter(|r| !r.is_empty() && text.trim().is_empty())
            .map(String::from);
        let filtered = is(FILTERED)
            .then(|| match &v["stop_details"] {
                Value::Null => STOPPED.to_string(),
                d => said(d),
            })
            .filter(|_| !finished(&text) || is(&["refusal"]));
        Self {
            text,
            cut,
            declined: refusal.or(filtered),
            usage: usage_of(v),
            open: false,
        }
    }

    /// An answer in pieces: `data: {…}` lines of a stream, or one JSON object per line.
    fn pieces(s: &str) -> Self {
        let parts = parts(s);
        let chat = |p: &Value| {
            [
                "choices",
                "message",
                "delta",
                "response",
                "type",
                "candidates",
            ]
            .iter()
            .any(|k| p.get(*k).is_some())
        };
        if !parts.iter().any(chat) {
            // the answer itself, without anything around it
            let page = s.trim_start().starts_with('<') && !s.trim_start().starts_with("<think");
            return Self {
                text: if page { String::new() } else { s.to_string() },
                ..Default::default()
            };
        }
        let mut out = Self::default();
        let (mut thoughts, mut args) = (String::new(), String::new());
        let mut done = String::new();
        let (mut ended, mut filtered) = (s.trim_end().ends_with("[DONE]"), false);
        for p in &parts {
            // the last event repeats the whole answer
            if p["type"] == "response.completed" || p["type"] == "response.incomplete" {
                let a = Self::one(&p["response"]);
                (done, out.cut, out.declined) = (a.text, a.cut, a.declined);
                out.usage = a.usage;
                ended = true;
                continue;
            }
            let c = &p["choices"][0];
            let d = [&c["delta"], &c["message"], &p["message"], &p["delta"]]
                .into_iter()
                .find(|d| !d.is_null())
                .unwrap_or(&Value::Null);
            match d {
                Value::String(t) if p["type"] == "response.output_text.delta" => out.text += t,
                d => {
                    if d["type"] != "thinking_delta" {
                        out.text += &content(if d["content"].is_null() {
                            &d["text"]
                        } else {
                            &d["content"]
                        });
                    }
                    for k in ["reasoning_content", "reasoning", "thinking"] {
                        thoughts += d[k].as_str().unwrap_or_default();
                    }
                    args += d["tool_calls"][0]["function"]["arguments"]
                        .as_str()
                        .or(d["partial_json"].as_str())
                        .unwrap_or_default();
                }
            }
            out.text += c["text"].as_str().unwrap_or_default();
            out.text += p["response"].as_str().unwrap_or_default();
            out.text += &content(&p["candidates"][0]["content"]);
            let why = [
                &c["finish_reason"],
                &d["stop_reason"],
                &p["done_reason"],
                &p["candidates"][0]["finishReason"],
            ];
            let why = why.into_iter().find_map(Value::as_str);
            let why = why.unwrap_or_default().to_lowercase();
            out.cut |= CUT.contains(&why.as_str());
            filtered |= FILTERED.contains(&why.as_str());
            ended |= !why.is_empty() || p["done"] == true || p["type"] == "message_stop";
            if let Some(u) = usage_of(p).or_else(|| usage_of(&p["message"])) {
                let before = out.usage.unwrap_or_default();
                out.usage = Some(TokenUsage {
                    input: u.input.max(before.input),
                    output: u.output.max(before.output),
                    cached: u.cached.max(before.cached),
                });
            }
        }
        for other in [done, args, thoughts] {
            if out.text.trim().is_empty() && (!out.cut || other.contains('{')) {
                out.text = other;
            }
        }
        if filtered && !finished(&out.text) {
            out.declined = Some(STOPPED.into());
        }
        out.open = !ended;
        out
    }
}

/// Usage from an OpenAI (`prompt_tokens`/`completion_tokens`) or Anthropic
/// (`input_tokens`/`output_tokens`) response.
pub(crate) fn usage_of(v: &Value) -> Option<TokenUsage> {
    let u = v.get("usage")?;
    let n = |a: &str, b: &str| u.get(a).or_else(|| u.get(b)).and_then(Value::as_u64);
    Some(TokenUsage {
        input: n("prompt_tokens", "input_tokens")?,
        output: n("completion_tokens", "output_tokens").unwrap_or(0),
        // OpenAI: prompt_tokens_details.cached_tokens (part of prompt_tokens); Anthropic:
        // cache_read_input_tokens (not part of input_tokens, so added to it)
        cached: u["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .or_else(|| u["cache_read_input_tokens"].as_u64())
            .unwrap_or(0),
    })
    .map(|mut t| {
        if u.get("cache_read_input_tokens").is_some()
            || u.get("cache_creation_input_tokens").is_some()
        {
            t.input += u["cache_read_input_tokens"].as_u64().unwrap_or(0)
                + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        }
        t
    })
}

#[async_trait]
impl Ai for Gateway {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        Ok(self.complete_usage(system, user, schema).await?.0)
    }

    async fn complete_tier(
        &self,
        tier: Tier,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        self.ask(self.model_for(tier), system, user, &[], schema)
            .await
    }

    async fn complete_with(
        &self,
        tier: Tier,
        system: &str,
        user: &str,
        pictures: &[Picture],
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        if pictures.is_empty() {
            return self.complete_tier(tier, system, user, schema).await;
        }
        let model = self.picture_model();
        self.ask(&model, system, user, pictures, schema).await
    }

    fn picture_model(&self) -> String {
        match self.s.ai_picture_model.is_empty() {
            true => self.s.ai_model.clone(),
            false => self.s.ai_picture_model.clone(),
        }
    }

    fn model_name(&self, tier: Tier) -> String {
        self.model_for(tier).to_string()
    }

    fn adapted(&self, model: &str) -> Vec<String> {
        let Some(w) = self.known.ways.locked().get(model).cloned() else {
            return vec![];
        };
        let usual = self.usual();
        let mut out: Vec<String> = vec![];
        if w.responses {
            out.push("it is asked at the \"responses\" address".into());
        }
        if w.other_level {
            out.push("the thinking level is sent as \"reasoning\"".into());
        }
        if w.v1 {
            out.push("\"/v1\" is added to the address".into());
        }
        if w.format != usual.format {
            out.push(match w.format {
                JsonMode::Off => "the server cannot enforce the form of an answer".into(),
                _ => "the server enforces JSON, but not its fields".into(),
            });
        }
        if w.role != usual.role {
            out.push("the instructions are sent in another role".into());
        }
        if w.limit != usual.limit {
            out.push(format!("the answer limit is sent as {}", w.limit));
        }
        if let Some(n) = w.room {
            out.push(format!("answers get room for {n} tokens"));
        }
        if let Some(n) = w.most {
            out.push(format!("answers have at most {n} tokens"));
        }
        if let Some(n) = w.context {
            out.push(format!("the model holds {n} tokens"));
        }
        if w.stream {
            out.push("answers are read as a stream".into());
        }
        if w.pass_level {
            out.push("the thinking level is sent with allowed_openai_params".into());
        }
        if !w.not_levels.is_empty() {
            let l: Vec<&str> = w.not_levels.iter().map(String::as_str).collect();
            out.push(format!("thinking levels it refuses: {}", l.join(", ")));
        }
        if !w.without.is_empty() {
            let l: Vec<&str> = w.without.iter().map(String::as_str).collect();
            out.push(format!("not sent: {}", l.join(", ")));
        }
        out
    }
}
