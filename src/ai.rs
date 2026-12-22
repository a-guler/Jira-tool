//! Client for the company AI gateway.
//!
//! `AI_API_STYLE=openai`    -> `POST {AI_BASE_URL}/chat/completions`
//! `AI_API_STYLE=anthropic` -> `POST {AI_BASE_URL}/v1/messages` (Anthropic Messages API)
use std::collections::BTreeSet;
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

/// Requests whose instructions (system prompt) are the same share a cache key: the server can
/// re-use the work on that shared start (instructions, project brief) instead of reading it again.
pub fn cache_key(model: &str, system: &str) -> String {
    format!(
        "jta-{}",
        &crate::analyzer::fingerprint(&[model, system])[..24]
    )
}

fn redactions() -> &'static [(Regex, &'static str)] {
    static R: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    R.get_or_init(|| {
        vec![
            // on the same line only: "password\n=== Group 2" is a word at a line end, not a secret
            (Regex::new(r"(?i)\b(password|passwd|secret|token|api[_-]?key)[ \t]*[:=][ \t]*[^\s=]\S*").unwrap(), "$1=<redacted>"),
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
    // as it is first: a code block may be inside one of its texts
    if let Ok(v @ Value::Object(_)) = serde_json::from_str(text.trim()) {
        return Ok(v);
    }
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
        (Some(a), Some(b)) if b > a => {
            let obj = &t[a..=b];
            serde_json::from_str(obj).or_else(|e| {
                // a Python-style answer ('single quotes', True/None) is read too
                serde_json::from_str(&balance(&pythonish_to_json(obj))).map_err(|_| e.into())
            })
        }
        _ => bail!("no JSON object in model answer"),
    }
}

/// Python-style literals ('single quotes', True / False / None, a comma before ] or }) as JSON.
/// Some models switch to this in the middle of an answer. A single quote ends a string only
/// before , : ] } or the end, so an apostrophe in a word ("Jira'da") stays part of the text.
pub fn pythonish_to_json(s: &str) -> String {
    let ch: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 16);
    let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    let mut i = 0;
    while i < ch.len() {
        let c = ch[i];
        if c == '"' {
            // a JSON string: as it is
            out.push('"');
            i += 1;
            while i < ch.len() {
                let d = ch[i];
                match d {
                    '\n' => out.push_str("\\n"),
                    '\r' | '\t' => out.push(' '),
                    _ => out.push(d),
                }
                i += 1;
                if d == '\\' && i < ch.len() {
                    out.push(ch[i]);
                    i += 1;
                } else if d == '"' {
                    break;
                }
            }
        } else if c == '\'' {
            out.push('"');
            i += 1;
            while i < ch.len() {
                let d = ch[i];
                if d == '\\' && i + 1 < ch.len() {
                    match ch[i + 1] {
                        '\'' => out.push('\''),
                        n => {
                            out.push('\\');
                            out.push(n);
                        }
                    }
                    i += 2;
                    continue;
                }
                if d == '\'' {
                    let next = ch[i + 1..].iter().find(|c| !c.is_whitespace());
                    if matches!(next, None | Some(',' | ':' | ']' | '}')) {
                        i += 1;
                        break;
                    }
                }
                match d {
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' | '\t' => out.push(' '),
                    _ => out.push(d),
                }
                i += 1;
            }
            out.push('"');
        } else {
            let at = |w: &str| {
                let n = w.chars().count();
                ch[i..].iter().take(n).copied().eq(w.chars())
                    && !word(i.checked_sub(1).and_then(|j| ch.get(j)))
                    && !word(ch.get(i + n))
            };
            if let Some((w, j)) = [("True", "true"), ("False", "false"), ("None", "null")]
                .into_iter()
                .find(|(w, _)| at(w))
            {
                out.push_str(j);
                i += w.len();
                continue;
            }
            if c == ']' || c == '}' {
                // a trailing comma
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.truncate(kept - 1);
                }
            }
            out.push(c);
            i += 1;
        }
    }
    out
}

/// Close what a cut-off JSON text left open: a string, then its arrays and objects.
pub fn balance(s: &str) -> String {
    let mut stack = vec![];
    let (mut in_str, mut esc) = (false, false);
    for c in s.chars() {
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' => {
                stack.pop();
            }
            _ => {}
        }
    }
    let mut out = s.trim_end().trim_end_matches(',').to_string();
    if in_str {
        out.push('"');
    }
    while let Some(c) = stack.pop() {
        out.push(c);
    }
    out
}

/// The property names of a JSON schema, at every depth.
fn schema_keys(schema: &Value, keys: &mut BTreeSet<String>) {
    match schema {
        Value::Object(o) => {
            if let Some(Value::Object(props)) = o.get("properties") {
                keys.extend(props.keys().cloned());
            }
            o.values().for_each(|v| schema_keys(v, keys));
        }
        Value::Array(a) => a.iter().for_each(|v| schema_keys(v, keys)),
        _ => {}
    }
}

/// Some models put the rest of the answer, or all of it, inside one string:
/// - after switching to Python-style quotes in the middle of an answer, under a JSON grammar:
///   `"user_story": "As a … .','description':'…','acceptance_criteria':[{'text': …}]}"`
/// - the same with escaped double quotes: `"summary": "…\", \"steps\": [\"…\"]}"`
/// - the whole object: `"summary": "{\"summary\": \"…\", \"steps\": […]}"`
///
/// Such a string is read again and its fields are put in place (the string itself, and the
/// fields that are missing or empty). Objects at every depth are checked.
pub fn fix_mixed_quotes(v: &mut Value, keys: &BTreeSet<String>) {
    if keys.is_empty() {
        return;
    }
    let alt = keys
        .iter()
        .map(|k| regex::escape(k))
        .collect::<Vec<_>>()
        .join("|");
    let Ok(starts) = Regex::new(&format!(r#"['"]\s*,\s*['"]({alt})['"]\s*:"#)) else {
        return;
    };
    let Ok(field) = Regex::new(&format!(r#"(['"\]}}]?)\s*,\s*['"]({alt})['"]\s*:"#)) else {
        return;
    };
    fix_mixed(
        v,
        &Mixed {
            keys,
            starts,
            field,
        },
    );
}

struct Mixed<'a> {
    keys: &'a BTreeSet<String>,
    /// A text ends and another field begins.
    starts: Regex,
    /// Any value ends (its last character is captured) and another field begins.
    field: Regex,
}

impl Mixed<'_> {
    /// The fields in the text of field `f`, when it holds more than its own.
    fn unpack(&self, f: &str, text: &str) -> Option<serde_json::Map<String, Value>> {
        let several = |v: Value| match v {
            Value::Object(o) if o.contains_key(f) => {
                let known = o.keys().filter(|k| self.keys.contains(*k)).count();
                (known > 1).then_some(o)
            }
            _ => None,
        };
        let t = text.trim_start();
        if t.starts_with('{') || t.starts_with("```") {
            return several(extract_json(t).ok()?);
        }
        if !self.starts.is_match(text) {
            return None;
        }
        ["'", "\""]
            .iter()
            .find_map(|q| {
                let whole = format!("{{'{f}':{q}{text}");
                several(first_json(&balance(&pythonish_to_json(&whole)))?)
            })
            .or_else(|| self.by_field(f, text))
    }

    /// Cut the text where its fields begin and read each value on its own: an apostrophe that
    /// looks like the end of a text spoils only that value.
    fn by_field(&self, f: &str, text: &str) -> Option<serde_json::Map<String, Value>> {
        // one match alone may be a text that only looks like it (code, a quoted example)
        if self.field.find_iter(text).count() < 2 {
            return None;
        }
        let mut out = serde_json::Map::new();
        let (mut name, mut from) = (f.to_string(), 0);
        for c in self.field.captures_iter(text) {
            let end = c.get(1)?.end();
            let raw = text.get(from..end).unwrap_or_default();
            out.entry(std::mem::replace(&mut name, c[2].to_string()))
                .or_insert_with(|| loose_value(raw));
            from = c.get(0)?.end();
        }
        out.entry(name)
            .or_insert_with(|| loose_value(text.get(from..).unwrap_or_default()));
        Some(out)
    }
}

/// The first JSON value of a text; what follows it is left out.
fn first_json(s: &str) -> Option<Value> {
    serde_json::Deserializer::from_str(s)
        .into_iter::<Value>()
        .next()?
        .ok()
}

/// A value with whatever quotes: a list, a text, or a number, true, false or null.
fn loose_value(raw: &str) -> Value {
    let quotes = |c: char| c == '\'' || c == '"' || c.is_whitespace();
    let t = raw.trim();
    if t.starts_with('[') {
        if let Some(v @ Value::Array(_)) = first_json(&balance(&pythonish_to_json(t))) {
            return v;
        }
        let inner = t
            .trim_start_matches('[')
            .trim_end_matches(['}', ']', ' ', '\n']);
        static NEXT: OnceLock<Regex> = OnceLock::new();
        let next = NEXT.get_or_init(|| Regex::new(r#"['"]\s*,\s*['"]"#).unwrap());
        return next
            .split(inner)
            .map(|x| x.trim_matches(quotes))
            .filter(|x| !x.is_empty())
            .collect();
    }
    if !t.starts_with(['\'', '"']) {
        if let Some(v) = first_json(&pythonish_to_json(t)).filter(|v| !v.is_string()) {
            return v;
        }
    }
    let t = t.trim_end_matches(|c| c == '}' || quotes(c));
    json!(t.trim_start_matches(quotes).replace("\\n", "\n"))
}

fn fix_mixed(v: &mut Value, m: &Mixed) {
    match v {
        Value::Object(obj) => {
            let packed: Vec<(String, serde_json::Map<String, Value>)> = obj
                .iter()
                .filter_map(|(k, x)| Some((k.clone(), m.unpack(k, x.as_str()?)?)))
                .collect();
            for (f, found) in packed {
                for (k, x) in found {
                    let empty = match obj.get(&k) {
                        None | Some(Value::Null) => true,
                        Some(Value::String(t)) => k == f || t.trim().is_empty(),
                        Some(Value::Array(a)) => a.is_empty(),
                        _ => false,
                    };
                    if empty && m.keys.contains(&k) {
                        obj.insert(k, x);
                    }
                }
            }
            obj.values_mut().for_each(|x| fix_mixed(x, m));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| fix_mixed(x, m)),
        _ => {}
    }
}

/// Mark every property of every object in a schema as required, so a server that turns the
/// schema into a grammar cannot let the model leave a field out.
pub fn require_all(schema: &mut Value) {
    match schema {
        Value::Object(o) => {
            if let Some(Value::Object(props)) = o.get("properties") {
                let names: Vec<Value> = props.keys().map(|k| json!(k)).collect();
                o.insert("required".into(), Value::Array(names));
            }
            o.values_mut().for_each(require_all);
        }
        Value::Array(a) => a.iter_mut().for_each(require_all),
        _ => {}
    }
}

/// JSON schema for `T` with all sub-schemas inlined (no `$ref`), which local servers
/// that turn schemas into grammars (llama.cpp, Ollama, vLLM) handle best.
pub fn json_schema_for<T: JsonSchema>() -> Value {
    let gen = schemars::generate::SchemaSettings::draft07()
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
    complete_json_with(ai, system, user, redact_pii, false).await
}

/// [`complete_json`]; with `all_required` every field of the schema is required, so a JSON
/// grammar makes the model write each one (a story draft without its acceptance criteria).
pub async fn complete_json_with<T: DeserializeOwned + JsonSchema>(
    ai: &dyn Ai,
    system: &str,
    user: &str,
    redact_pii: bool,
    all_required: bool,
) -> Result<T> {
    let user = if redact_pii {
        redact(user)
    } else {
        user.to_string()
    };
    let mut schema = json_schema_for::<T>();
    if all_required {
        require_all(&mut schema);
    }
    let mut keys = BTreeSet::new();
    schema_keys(&schema, &mut keys);
    let read = |text: &str| {
        extract_json(text).and_then(|mut v| {
            fix_mixed_quotes(&mut v, &keys);
            serde_json::from_value::<T>(v).map_err(Into::into)
        })
    };
    let system = format!(
        "{system}\n\nRespond with a single JSON object only, matching this JSON schema:\n{schema}"
    );
    let text = ai.complete(&system, &user, Some(&schema)).await?;
    match read(&text) {
        Ok(v) => Ok(v),
        Err(e) => {
            tracing::warn!("invalid JSON from model, asking it to repair: {e}");
            let snippet: String = text.chars().take(4000).collect();
            let repair = format!("{user}\n\nYour previous answer did not match the schema.\nError: {e}\n\
                                  Previous answer:\n{snippet}\nReturn the corrected JSON object only.");
            let text = ai.complete(&system, &repair, Some(&schema)).await?;
            read(&text).context("model answer did not match schema")
        }
    }
}

pub struct Gateway {
    http: Client,
    s: Settings,
    /// The server refused `prompt_cache_key`: not sent again.
    no_cache_key: std::sync::atomic::AtomicBool,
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
            no_cache_key: Default::default(),
        })
    }

    /// POST with a few quick retries on 500 / 502 / 504. A busy gateway (429, 503, 529) is
    /// returned as a [`Busy`] error with the wait it asked for: the caller ([`crate::limits::Metered`])
    /// pauses every request and retries for longer.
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
            let headers = resp.headers().clone();
            let text = resp.text().await.unwrap_or_default();
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
            if matches!(status, 429 | 503 | 529) || temporarily_blocked(status, &v) {
                return Err(Busy {
                    status,
                    wait: retry_wait(&headers, &v),
                    detail: v.to_string(),
                }
                .into());
            }
            if matches!(status, 500 | 502 | 504) && attempt < 3 {
                let wait = retry_wait(&headers, &v)
                    .unwrap_or(Duration::from_secs(2u64.pow(attempt + 1)))
                    .min(Duration::from_secs(60));
                tracing::warn!("gateway returned {status}, retrying in {wait:?}");
                tokio::time::sleep(wait).await;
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
        let key = cache_key(model, system);
        if self.s.ai_prompt_cache && !self.no_cache_key.load(std::sync::atomic::Ordering::Relaxed) {
            base["prompt_cache_key"] = json!(key);
        }
        for (k, v) in &self.s.ai_extra_body {
            base[k] = v.clone();
        }
        let session = self.s.ai_session_header.trim();
        let extra: Vec<(&str, &str)> = if session.is_empty() {
            vec![]
        } else {
            vec![(session, key.as_str())]
        };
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
            let (status, v) = self.post(&url, &body, &extra).await?;
            // Server doesn't know prompt_cache_key: send without it from now on.
            if (status == 400 || status == 422)
                && body.get("prompt_cache_key").is_some()
                && v.to_string().contains("prompt_cache_key")
            {
                tracing::warn!("server refused prompt_cache_key; not sending it again");
                self.no_cache_key
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                base.as_object_mut().map(|o| o.remove("prompt_cache_key"));
                continue;
            }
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
        if self.s.ai_prompt_cache {
            // cache the instructions; the user message starts with what batches share (the brief)
            body["system"] =
                json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]);
        }
        let key = cache_key(model, system);
        let session = self.s.ai_session_header.trim();
        let mut extra = vec![("anthropic-version", "2026-10-21")];
        if !session.is_empty() {
            extra.push((session, key.as_str()));
        }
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

/// The gateway is busy: rate limited (429) or overloaded (503 / 529). `wait` is how long it asked
/// us to wait, if it said.
#[derive(Debug)]
pub struct Busy {
    pub status: u16,
    pub wait: Option<Duration>,
    pub detail: String,
}

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AI gateway returned {}: {}", self.status, self.detail)
    }
}

impl std::error::Error for Busy {}

/// How long a busy gateway asks us to wait, from (in this order) the `retry-after-ms` and
/// `retry-after` headers (seconds or an HTTP date), OpenAI-style `x-ratelimit-reset-*` headers
/// ("20s", "1m30s", "250ms"), or the error message ("Retry after 20 seconds", "try again in 1.5s").
pub fn retry_wait(headers: &reqwest::header::HeaderMap, body: &Value) -> Option<Duration> {
    let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).map(str::trim);
    if let Some(ms) = h("retry-after-ms").and_then(|v| v.parse::<f64>().ok()) {
        return Some(Duration::from_secs_f64(ms.max(0.0) / 1000.0));
    }
    if let Some(v) = h("retry-after") {
        if let Ok(s) = v.parse::<f64>() {
            return Some(Duration::from_secs_f64(s.max(0.0)));
        }
        if let Ok(t) = jiff::fmt::rfc2822::DateTimeParser::new().parse_timestamp(v) {
            let wait = -crate::dates::since(t).as_millis();
            return Some(Duration::from_millis(wait.max(0) as u64));
        }
    }
    let resets = [
        "x-ratelimit-reset-requests",
        "x-ratelimit-reset-tokens",
        "x-ratelimit-reset",
    ]
    .iter()
    .filter_map(|k| h(k).and_then(parse_duration))
    .max();
    if resets.is_some() {
        return resets;
    }
    let msg = match body {
        Value::String(s) => s.clone(),
        v => [&v["error"]["message"], &v["message"], &v["error"]]
            .iter()
            .find_map(|m| m.as_str().map(String::from))
            .unwrap_or_else(|| v.to_string()),
    };
    wait_in_text(&msg)
}

/// "20s", "1m30s", "250ms", "1h", "1.5" (seconds).
fn parse_duration(v: &str) -> Option<Duration> {
    let re = regex::Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*(ms|h|m|s)?").ok()?;
    let mut total = 0.0;
    let mut any = false;
    for c in re.captures_iter(v) {
        let n: f64 = c[1].parse().ok()?;
        total += n * match c.get(2).map(|u| u.as_str().to_ascii_lowercase()).as_deref() {
            Some("ms") => 0.001,
            Some("m") => 60.0,
            Some("h") => 3600.0,
            _ => 1.0,
        };
        any = true;
    }
    any.then(|| Duration::from_secs_f64(total))
}

/// Some gateways answer a rate limit with 403 (or 400/401) and a code or message such as
/// `account_temporarily_restricted` / "Hesabınız geçici olarak kısıtlandı". Those are treated
/// like 429: wait and retry. Other 403s (no permission) fail at once.
pub fn temporarily_blocked(status: u16, body: &Value) -> bool {
    if !matches!(status, 400 | 401 | 403 | 420) {
        return false;
    }
    let text = [
        &body["error"]["code"],
        &body["error"]["type"],
        &body["error"]["message"],
        &body["code"],
        &body["message"],
    ]
    .iter()
    .filter_map(|v| v.as_str())
    .collect::<Vec<_>>()
    .join(" ")
    .to_lowercase();
    let text = if text.is_empty() {
        body.to_string().to_lowercase()
    } else {
        text
    };
    [
        "temporar",
        "rate_limit",
        "rate limit",
        "ratelimit",
        "rate-limit",
        "too many requests",
        "too_many_requests",
        "throttl",
        "try again later",
        "slow down",
        // Turkish: geçici (temporary), kısıtla (restricted), limit aşım (limit exceeded), çok fazla istek
        "geçici",
        "kısıtla",
        "limit aşım",
        "çok fazla istek",
        "çok sayıda istek",
    ]
    .iter()
    .any(|k| text.contains(k))
}

/// A wait named in an error message, e.g. "Retry after 20 seconds", "try again in 1.5s",
/// "Please retry in 500ms", "wait 2 minutes", "reopens in 2 minutes", "2 dakika sonra".
fn wait_in_text(msg: &str) -> Option<Duration> {
    let re = regex::Regex::new(
        r"(?i)(?:retry|try again|wait)\w*\s+(?:after|in|for)?\s*(\d+(?:\.\d+)?)\s*(ms|milliseconds?|s|secs?|seconds?|m|mins?|minutes?|h|hours?)?\b",
    )
    .ok()?;
    // otherwise any "<number> <time word>", in English or Turkish (saniye/sn, dakika/dk, saat)
    let any = regex::Regex::new(
        r"(?i)(\d+(?:[.,]\d+)?)\s*(milliseconds?|seconds?|secs?|minutes?|mins?|hours?|hrs?|saniye|sn|dakika|dk|saat)\b",
    )
    .ok()?;
    let c = re.captures(msg).or_else(|| any.captures(msg))?;
    let n: f64 = c[1].replace(',', ".").parse().ok()?;
    let unit = c
        .get(2)
        .map(|u| u.as_str().to_ascii_lowercase())
        .unwrap_or_default();
    let secs = if unit.starts_with("ms") || unit.starts_with("milli") {
        n / 1000.0
    } else if unit.starts_with("sa") && unit != "saniye" {
        n * 3600.0 // saat
    } else if unit.starts_with('m') || unit.starts_with('d') {
        n * 60.0 // minutes, dakika, dk
    } else if unit.starts_with('h') {
        n * 3600.0
    } else {
        n
    };
    Some(Duration::from_secs_f64(secs))
}

#[cfg(test)]
mod busy_tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue};

    fn hm(k: &'static str, v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(k, HeaderValue::from_str(v).unwrap());
        h
    }

    #[test]
    fn reads_cached_tokens() {
        let o = usage_of(
            &serde_json::json!({"usage": {"prompt_tokens": 100, "completion_tokens": 5,
            "prompt_tokens_details": {"cached_tokens": 64}}}),
        )
        .unwrap();
        assert_eq!((o.input, o.output, o.cached), (100, 5, 64));
        // Anthropic: cache reads and writes are not part of input_tokens
        let a = usage_of(
            &serde_json::json!({"usage": {"input_tokens": 10, "output_tokens": 5,
            "cache_read_input_tokens": 80, "cache_creation_input_tokens": 20}}),
        )
        .unwrap();
        assert_eq!((a.input, a.output, a.cached), (110, 5, 80));
        let none = usage_of(&serde_json::json!({"usage": {"prompt_tokens": 7}})).unwrap();
        assert_eq!(none.cached, 0);
        assert_ne!(cache_key("m", "a"), cache_key("m", "b"));
        assert_ne!(cache_key("m", "a"), cache_key("n", "a"));
    }

    #[test]
    fn reads_the_wait_from_headers_and_messages() {
        let none = HeaderMap::new();
        let body = serde_json::json!({"error":{"code":"rate_limit_exceeded","message":"Per-minute rate limit exceeded. Retry after 20 seconds.","param":null,"type":"requests"}});
        assert_eq!(retry_wait(&none, &body), Some(Duration::from_secs(20)));
        assert_eq!(
            retry_wait(&hm("retry-after", "7"), &body),
            Some(Duration::from_secs(7))
        );
        assert_eq!(
            retry_wait(&hm("retry-after-ms", "1500"), &body),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(
            retry_wait(&hm("x-ratelimit-reset-requests", "1m30s"), &Value::Null),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            wait_in_text("Rate limit reached. Please try again in 1.5s."),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(
            wait_in_text("Please retry in 250ms"),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            wait_in_text("wait 2 minutes"),
            Some(Duration::from_secs(120))
        );
        assert_eq!(wait_in_text("Too many requests"), None);
        assert_eq!(retry_wait(&none, &Value::String("overloaded".into())), None);
        // a 403 "temporarily restricted" in Turkish: "access reopens in 2 minutes"
        let tr = serde_json::json!({"error":{"code":"account_temporarily_restricted","message":"Hesabınız geçici olarak kısıtlandı. Kısa sürede çok sayıda istek limit aşımına uğradı. Erişiminiz 2 dakika sonra otomatik olarak yeniden açılacaktır.","param":null,"type":"permission_error"}});
        assert!(temporarily_blocked(403, &tr));
        assert_eq!(retry_wait(&none, &tr), Some(Duration::from_secs(120)));
        assert_eq!(
            wait_in_text("30 saniye sonra tekrar deneyin"),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            wait_in_text("1 saat sonra"),
            Some(Duration::from_secs(3600))
        );
        assert_eq!(
            wait_in_text("Access is restored in 3 minutes"),
            Some(Duration::from_secs(180))
        );
        // a real permission error is not retried
        let denied = serde_json::json!({"error":{"code":"permission_denied","message":"You do not have access to model x","type":"permission_error"}});
        assert!(!temporarily_blocked(403, &denied));
        assert!(!temporarily_blocked(500, &tr));
        let big = serde_json::json!({"error":{"message":"too many tokens in the prompt","type":"invalid_request_error"}});
        assert!(!temporarily_blocked(400, &big));
    }
}

#[cfg(test)]
mod quote_tests {
    use super::*;

    fn keys(k: &[&str]) -> BTreeSet<String> {
        k.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn rest_of_the_answer_inside_one_field_is_put_back() {
        // what a model wrote under a JSON grammar after switching to Python quotes
        let mut v = json!({
            "summary": "RYB hattını kaldırma",
            "user_story": "Harita kullanıcısı olarak, haritada sergilenen bir RYB hattını kaldırabilmek istiyorum; böylece artık ihtiyaç duymadığım hattı görünümden temizleyebilirim.','description':'Kullanıcı, haritada sergilenen bir RYB hattını kaldırabiliyor. Bu davranış KASIFW-488 numaralı test ile doğrulanmaktadır; halihazırda kullanıcı hikâyesi olarak belgelenmemiştir.','acceptance_criteria':[{ 'text': 'Diyelim ki haritada sergilenen bir RYB hattı var, kullanıcı hattı kaldırma işlemini gerçekleştirdiğinde, o zaman hat haritadan kaldırılır.', 'evidence': ['CXX-488']}],'open_questions':['RYB hattı kaldırma işlemi hangi kullanıcı eylemiyle (menü, sağ tık, araç çubuğu vb.) tetikleniyor?','Kaldırılan hat kalıcı olarak siliniyor mu, yoksa yalnızca görünümden mi kaldırılıyor?','Kaldırma işleminde kullanıcıya onay mesajı gösteriliyor mu?','Kaldırma işlemi geri alınabilir mi?'],'split':[]}"
        });
        let k = keys(&[
            "summary",
            "user_story",
            "description",
            "acceptance_criteria",
            "open_questions",
            "split",
            "text",
            "evidence",
        ]);
        fix_mixed_quotes(&mut v, &k);
        assert_eq!(v["summary"], "RYB hattını kaldırma");
        assert!(v["user_story"]
            .as_str()
            .unwrap()
            .ends_with("görünümden temizleyebilirim."));
        assert!(v["description"]
            .as_str()
            .unwrap()
            .starts_with("Kullanıcı, haritada"));
        assert_eq!(v["acceptance_criteria"][0]["evidence"], json!(["CXX-488"]));
        assert!(v["acceptance_criteria"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("kaldırılır."));
        assert_eq!(v["open_questions"].as_array().unwrap().len(), 4);
        assert_eq!(v["split"], json!([]));
        // a cut-off answer is closed and read as far as it goes
        let mut cut = json!({"summary": "S", "user_story": "As a user, I want x.','description':'Shown on the map','acceptance_criteria':[{'text': 'Given a line"});
        fix_mixed_quotes(&mut cut, &k);
        assert_eq!(cut["user_story"], "As a user, I want x.");
        assert_eq!(cut["description"], "Shown on the map");
        assert_eq!(cut["acceptance_criteria"][0]["text"], "Given a line");
        // a normal answer is left alone, apostrophes included
        let mut fine =
            json!({"summary": "Jira'da hat kaldırma", "user_story": "As a user, I can't, can I?"});
        let before = fine.clone();
        fix_mixed_quotes(&mut fine, &k);
        assert_eq!(fine, before);
    }

    #[test]
    fn python_style_answers_are_read() {
        let v = extract_json(
            "{'summary': 'Hattı Jira'da kaldır', 'ok': True, 'n': None, 'tags': ['a', 'b',],}",
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"summary": "Hattı Jira'da kaldır", "ok": true, "n": null, "tags": ["a", "b"]})
        );
        // double quotes inside single-quoted text, and an escaped quote
        let v = extract_json(r#"{'t': 'say "hi"', 'u': 'it\'s'}"#).unwrap();
        assert_eq!(v, json!({"t": "say \"hi\"", "u": "it's"}));
        // words that only contain True/None stay as they are
        assert_eq!(
            pythonish_to_json("{'a': 'Nonetheless', 'b': TrueColor}"),
            "{\"a\": \"Nonetheless\", \"b\": TrueColor}"
        );
    }

    #[test]
    fn every_field_can_be_required() {
        let mut s = json!({"type": "object", "properties": {"a": {"type": "string"},
            "b": {"type": "array", "items": {"type": "object", "properties": {"x": {}, "y": {}}}}}});
        require_all(&mut s);
        assert_eq!(s["required"], json!(["a", "b"]));
        assert_eq!(s["properties"]["b"]["items"]["required"], json!(["x", "y"]));
    }
}
