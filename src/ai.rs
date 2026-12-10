//! Client for the company AI gateway.
//!
//! `AI_API_STYLE=openai`    -> `POST {AI_BASE_URL}/chat/completions`
//! `AI_API_STYLE=anthropic` -> `POST {AI_BASE_URL}/v1/messages` (Anthropic Messages API)
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Client;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::config::{ApiStyle, JsonMode, Settings};
use crate::limits::{Meter, TokenUsage};

/// A text-completion backend. Implemented by [`Gateway`] and the demo fake.
#[async_trait]
pub trait Ai: Send + Sync {
    /// `schema` is the JSON schema the answer must match, for servers that can enforce it.
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String>;

    /// Like `complete`, plus the token usage the server reported (None if it reports none).
    async fn complete_usage(
        &self,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        self.complete_tier(Tier::Main, system, user, schema).await
    }

    /// Complete with the main or the light model. Backends without a light model use the main one.
    async fn complete_tier(
        &self,
        _tier: Tier,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        Ok((self.complete(system, user, schema).await?, None))
    }

    /// Name of the model used for `tier` (for caching and the report).
    fn model_name(&self, _tier: Tier) -> String {
        String::new()
    }

    /// Token counters, when this backend keeps them (see [`crate::limits::Metered`]).
    fn meter(&self) -> Option<Arc<Meter>> {
        None
    }
}

/// Which model a request should go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tier {
    /// The configured model: story analysis.
    Main,
    /// The light model (if set) for simple jobs: the project brief, short stories.
    Light,
}

/// An [`Ai`] that sends everything to the light model of `0` (or its main model if none is set).
pub struct Light<'a>(pub &'a dyn Ai);

#[async_trait]
impl Ai for Light<'_> {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        Ok(self
            .0
            .complete_tier(Tier::Light, system, user, schema)
            .await?
            .0)
    }
    async fn complete_tier(
        &self,
        _tier: Tier,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        self.0
            .complete_tier(Tier::Light, system, user, schema)
            .await
    }
    fn meter(&self) -> Option<Arc<Meter>> {
        self.0.meter()
    }
    fn model_name(&self, _tier: Tier) -> String {
        self.0.model_name(Tier::Light)
    }
}

/// Usage from an OpenAI (`prompt_tokens`/`completion_tokens`) or Anthropic
/// (`input_tokens`/`output_tokens`) response.
fn usage_of(v: &Value) -> Option<TokenUsage> {
    let u = v.get("usage")?;
    let n = |a: &str, b: &str| u.get(a).or_else(|| u.get(b)).and_then(Value::as_u64);
    Some(TokenUsage {
        input: n("prompt_tokens", "input_tokens")?,
        output: n("completion_tokens", "output_tokens").unwrap_or(0),
    })
}

fn redactions() -> &'static [(Regex, &'static str)] {
    static R: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    R.get_or_init(|| {
        vec![
            (Regex::new(r"(?i)\b(password|passwd|secret|token|api[_-]?key)\s*[:=]\s*\S+").unwrap(), "$1=<redacted>"),
            (Regex::new(r"\b(?:eyJ[\w-]{10,}\.[\w-]{10,}\.[\w-]{10,}|sk-[A-Za-z0-9_-]{16,}|AKIA[0-9A-Z]{16})\b").unwrap(), "<secret>"),
            (Regex::new(r"[\w.+-]+@[\w-]+\.[\w.-]+").unwrap(), "<email>"),
            (Regex::new(r"\b\d{1,3}(?:\.\d{1,3}){3}\b").unwrap(), "<ip>"),
            (Regex::new(r"\b(?:\d[ -]?){13,19}\b").unwrap(), "<number>"),
        ]
    })
}

/// Remove obvious secrets and personal data before text leaves the company network.
pub fn redact(text: &str) -> String {
    redactions().iter().fold(text.to_string(), |t, (re, rep)| {
        re.replace_all(&t, *rep).into_owned()
    })
}

/// Parse a JSON object out of a model answer, tolerating ```json fences or surrounding prose.
pub fn extract_json(text: &str) -> Result<Value> {
    // Reasoning models (Qwen3, DeepSeek-R1, ...) may prefix the answer with <think>...</think>.
    static THINK: OnceLock<Regex> = OnceLock::new();
    let think = THINK.get_or_init(|| Regex::new(r"(?s)<think>.*?(</think>|$)").unwrap());
    let stripped = think.replace_all(text, "");
    let text = stripped.as_ref();
    static FENCE: OnceLock<Regex> = OnceLock::new();
    let fence = FENCE.get_or_init(|| Regex::new(r"(?s)```(?:json)?\s*(.*?)```").unwrap());
    let t = fence
        .captures(text)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| text.trim().to_string());
    if let Ok(v) = serde_json::from_str(&t) {
        return Ok(v);
    }
    match (t.find('{'), t.rfind('}')) {
        (Some(a), Some(b)) if b > a => Ok(serde_json::from_str(&t[a..=b])?),
        _ => bail!("no JSON object in model answer"),
    }
}

/// JSON schema for `T` with all sub-schemas inlined (no `$ref`), which local servers
/// that turn schemas into grammars (llama.cpp, Ollama, vLLM) handle best.
pub fn json_schema_for<T: JsonSchema>() -> Value {
    let gen = schemars::gen::SchemaSettings::draft07()
        .with(|s| {
            s.inline_subschemas = true;
            s.meta_schema = None;
        })
        .into_generator();
    serde_json::to_value(gen.into_root_schema_for::<T>()).unwrap_or_default()
}

/// Ask for JSON matching `T`'s schema; one repair round-trip if the answer doesn't validate.
pub async fn complete_json<T: DeserializeOwned + JsonSchema>(
    ai: &dyn Ai,
    system: &str,
    user: &str,
    redact_pii: bool,
) -> Result<T> {
    let user = if redact_pii {
        redact(user)
    } else {
        user.to_string()
    };
    let schema = json_schema_for::<T>();
    let system = format!(
        "{system}\n\nRespond with a single JSON object only, matching this JSON schema:\n{schema}"
    );
    let text = ai.complete(&system, &user, Some(&schema)).await?;
    let first =
        extract_json(&text).and_then(|v| serde_json::from_value::<T>(v).map_err(Into::into));
    match first {
        Ok(v) => Ok(v),
        Err(e) => {
            tracing::warn!("invalid JSON from model, asking it to repair: {e}");
            let snippet: String = text.chars().take(4000).collect();
            let repair = format!("{user}\n\nYour previous answer did not match the schema.\nError: {e}\n\
                                  Previous answer:\n{snippet}\nReturn the corrected JSON object only.");
            let text = ai.complete(&system, &repair, Some(&schema)).await?;
            Ok(serde_json::from_value(extract_json(&text)?)
                .context("model answer did not match schema")?)
        }
    }
}

pub struct Gateway {
    http: Client,
    s: Settings,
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
        let http = Client::builder()
            .default_headers(h)
            .timeout(Duration::from_secs(s.ai_timeout_s))
            .build()?;
        Ok(Self { http, s: s.clone() })
    }

    /// POST with retries on 429 / 5xx, honouring `retry-after`.
    async fn post(&self, url: &str, body: &Value, extra: &[(&str, &str)]) -> Result<(u16, Value)> {
        let mut attempt = 0u32;
        loop {
            let mut rb = self.http.post(url).json(body);
            for (k, v) in extra {
                rb = rb.header(*k, *v);
            }
            let resp = rb
                .send()
                .await
                .with_context(|| format!("AI gateway unreachable: {url}"))?;
            let status = resp.status().as_u16();
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            if matches!(status, 429 | 500 | 502 | 503 | 504 | 529) && attempt < 3 {
                let wait = retry_after.unwrap_or(2u64.pow(attempt + 1));
                tracing::warn!("gateway returned {status}, retrying in {wait}s");
                tokio::time::sleep(Duration::from_secs(wait)).await;
                attempt += 1;
                continue;
            }
            return Ok((status, v));
        }
    }

    /// The model for `tier`: the light model when one is set, otherwise the main model.
    fn model_for(&self, tier: Tier) -> &str {
        match tier {
            Tier::Light if !self.s.ai_light_model.is_empty() => &self.s.ai_light_model,
            _ => &self.s.ai_model,
        }
    }

    async fn openai(
        &self,
        model: &str,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        let url = format!("{}/chat/completions", self.s.ai_base_url);
        let mut base = json!({
            "model": model,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        });
        if let Some(m) = self.s.ai_max_tokens {
            base["max_tokens"] = json!(m);
        }
        for (k, v) in &self.s.ai_extra_body {
            base[k] = v.clone();
        }
        let mut mode = Some(self.s.ai_json_mode);
        loop {
            let mut body = base.clone();
            match (mode, schema) {
                (Some(JsonMode::Schema), Some(sch)) => {
                    body["response_format"] = json!({
                        "type": "json_schema",
                        "json_schema": {"name": "response", "schema": sch, "strict": false},
                    });
                }
                (Some(JsonMode::Schema | JsonMode::Object), _) => {
                    body["response_format"] = json!({"type": "json_object"});
                }
                _ => {}
            }
            let (status, v) = self.post(&url, &body, &[]).await?;
            // Server doesn't support this response_format: fall back to a weaker one.
            let rejected = (status == 400 || status == 422)
                && body.get("response_format").is_some()
                && v.to_string().to_lowercase().contains("response_format");
            if rejected {
                let current = if body["response_format"]["type"] == "json_schema" {
                    JsonMode::Schema
                } else {
                    JsonMode::Object
                };
                tracing::warn!("server rejected response_format {current:?}; trying a weaker mode");
                mode = current.weaker();
                continue;
            }
            if !(200..300).contains(&status) {
                bail!("AI gateway returned {status}: {v}");
            }
            let msg = &v["choices"][0]["message"];
            if v["choices"][0]["finish_reason"] == "length" {
                tracing::warn!("answer hit the max answer tokens limit and may be cut off");
            }
            let text = msg["content"]
                .as_str()
                .filter(|c| !c.trim().is_empty())
                .map(String::from)
                .ok_or_else(|| anyhow!("empty or unexpected answer from the model server: {v}"))?;
            return Ok((text, usage_of(&v)));
        }
    }

    async fn anthropic(
        &self,
        model: &str,
        system: &str,
        user: &str,
    ) -> Result<(String, Option<TokenUsage>)> {
        // Base URL may or may not already end in /v1
        let base = self.s.ai_base_url.trim_end_matches("/v1");
        let url = format!("{base}/v1/messages");
        let mut body = json!({
            "model": model,
            "max_tokens": self.s.ai_max_tokens.unwrap_or(32000),
            "system": system,
            "messages": [{"role": "user", "content": user}],
            "output_config": {"effort": "high"},
        });
        let mut extra = vec![("anthropic-version", "2026-10-21")];
        if self.s.ai_anthropic_fallbacks {
            // On a policy decline, the API re-runs the request on a fallback model in the same call.
            body["fallbacks"] = json!("default");
            extra.push(("anthropic-beta", "server-side-fallback-2026-07-01"));
        }
        let (status, v) = self.post(&url, &body, &extra).await?;
        if !(200..300).contains(&status) {
            bail!("AI gateway returned {status}: {v}");
        }
        match v["stop_reason"].as_str() {
            Some("refusal") => bail!("model declined the request: {}", v["stop_details"]),
            Some("max_tokens") => tracing::warn!("answer hit max_tokens and may be truncated"),
            _ => {}
        }
        let text = v["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        Ok((text, usage_of(&v)))
    }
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
        let model = self.model_for(tier);
        match self.s.ai_api_style {
            ApiStyle::OpenAi => self.openai(model, system, user, schema).await,
            ApiStyle::Anthropic => self.anthropic(model, system, user).await,
        }
    }

    fn model_name(&self, tier: Tier) -> String {
        self.model_for(tier).to_string()
    }
}
