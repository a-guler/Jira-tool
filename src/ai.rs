//! Questions to the AI. The requests are made by [`Gateway`]:
//!
//! `AI_API_STYLE=openai`    -> `POST {AI_BASE_URL}/chat/completions`
//! `AI_API_STYLE=anthropic` -> `POST {AI_BASE_URL}/v1/messages` (Anthropic Messages API)
//!
//! Answers are read by [`crate::answer`], however the model wrote them.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use regex::Regex;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

pub use crate::ai_trouble::UsedUp;
use crate::ai_work;
use crate::answer::{self, End, Read, Unread};
pub use crate::gateway::Gateway;
use crate::limits::{estimate_tokens, Meter, Problem, TokenUsage};
use crate::progress::{or_cancelled, Cancelled};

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

    /// Like `complete_tier`, with pictures the text is about. Backends that cannot send pictures
    /// say so.
    async fn complete_with(
        &self,
        tier: Tier,
        system: &str,
        user: &str,
        pictures: &[Picture],
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        if !pictures.is_empty() {
            anyhow::bail!("this AI cannot read pictures");
        }
        self.complete_tier(tier, system, user, schema).await
    }

    /// The model that gets requests with pictures.
    fn picture_model(&self) -> String {
        self.model_name(Tier::Main)
    }

    /// Name of the model used for `tier` (for caching and the report).
    fn model_name(&self, _tier: Tier) -> String {
        String::new()
    }

    /// Token counters, when this backend keeps them (see [`crate::limits::Metered`]).
    fn meter(&self) -> Option<Arc<Meter>> {
        None
    }

    /// What was changed in the requests because the server or this model refused it.
    fn adapted(&self, _model: &str) -> Vec<String> {
        vec![]
    }
}

/// A picture for a model that can read them.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    /// "image/png" or "image/jpeg"
    pub mime: &'static str,
    pub data: Vec<u8>,
}

impl Picture {
    pub fn png(data: Vec<u8>) -> Self {
        let mime = "image/png";
        Self { mime, data }
    }
    pub fn base64(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }
    /// As an address that holds the picture itself
    pub fn url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64())
    }
}

/// Which model a request should go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tier {
    /// The configured model: story analysis.
    Main,
    /// The light model (if set) for simple jobs: the project brief, short stories.
    Light,
    /// The model that answers while another one is not available. Its name is empty if none is set.
    Backup,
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
    fn adapted(&self, model: &str) -> Vec<String> {
        self.0.adapted(model)
    }
}

/// Requests whose instructions (system prompt) are the same share a cache key: the server can
/// re-use the work on that shared start (instructions, project brief) instead of reading it again.
pub fn cache_key(model: &str, system: &str) -> String {
    format!(
        "jta-{}",
        &crate::analyzer::fingerprint(&[model, system])[..24]
    )
}

/// The JSON object of a model answer, whatever is around it: thoughts, prose, ```json fences.
pub fn extract_json(text: &str) -> Result<Value> {
    answer::candidates(text, &BTreeSet::new())
        .into_iter()
        .next_back()
        .map(|c| c.0)
        .ok_or_else(|| anyhow!("no JSON object in model answer"))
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

/// The request (its text, its answer or the time it takes) is too big for the model or the server;
/// a smaller one may work.
#[derive(Clone, Debug)]
pub struct TooBig {
    pub why: String,
    /// It is the text of the request that is too long
    pub text: bool,
    /// The share of the request that fits, when the server said enough to tell
    pub fits: Option<f64>,
}

impl TooBig {
    pub fn text(why: &str) -> Self {
        let (why, text, fits) = (why.into(), true, None);
        Self { why, text, fits }
    }
    pub fn answer(why: impl Into<String>) -> Self {
        let (why, text, fits) = (why.into(), false, None);
        Self { why, text, fits }
    }
}

/// A filter of the model, the provider or the company turned the request down.
#[derive(Clone, Debug)]
pub enum Declined {
    /// The answer says so
    ByFilter,
    /// Refused, while other requests are answered: most likely because of this text
    Alone,
}

/// Whether an error is about the AI (and not about Jira, which a feature reads too).
pub fn from_ai(e: &anyhow::Error) -> bool {
    let typed = e.downcast_ref::<TooBig>().is_some()
        || e.downcast_ref::<Declined>().is_some()
        || e.downcast_ref::<BadAnswer>().is_some()
        || e.downcast_ref::<NoAnswers>().is_some()
        || e.downcast_ref::<UsedUp>().is_some()
        || e.downcast_ref::<crate::ai_trouble::Away>().is_some()
        || e.downcast_ref::<Busy>().is_some();
    typed || format!("{e:#}").contains("AI gateway")
}

/// The model answered, but not in a form that can be read, also when asked again.
#[derive(Clone, Debug)]
pub struct BadAnswer(pub String);

impl std::fmt::Display for TooBig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}
impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ByFilter => "a content filter turned the request down",
            Self::Alone => "the AI gateway refused this request, although it answered others: a filter may have stopped the text, or the access has ended",
        })
    }
}
impl std::fmt::Display for BadAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the AI's answer could not be read: {}", self.0)
    }
}

/// Reads an answer as a `T`; gets the text and the JSON schema of `T`.
pub type Reader<T> = fn(&str, &Value) -> Result<Read<T>, Unread>;

/// Ask for JSON matching `T`'s schema. An answer that cannot be read is asked for again.
pub async fn complete_json<T: DeserializeOwned + JsonSchema>(
    ai: &dyn Ai,
    system: &str,
    user: &str,
) -> Result<T> {
    complete_json_with(ai, system, user, false).await
}

/// [`complete_json`]; with `all_required` every field of the schema is required, so a JSON
/// grammar makes the model write each one (a story draft without its acceptance criteria).
pub async fn complete_json_with<T: DeserializeOwned + JsonSchema>(
    ai: &dyn Ai,
    system: &str,
    user: &str,
    all_required: bool,
) -> Result<T> {
    complete_read(ai, system, user, all_required, answer::read).await
}

/// [`complete_json_with`], with a reader for answers of its own.
pub async fn complete_read<T: JsonSchema>(
    ai: &dyn Ai,
    system: &str,
    user: &str,
    all_required: bool,
    read: Reader<T>,
) -> Result<T> {
    let (r, _) = ask(ai, system, user, &[], all_required, read, Of::One).await?;
    Ok(r.value)
}

/// [`complete_json`] about pictures.
pub async fn complete_pictures<T: DeserializeOwned + JsonSchema>(
    ai: &dyn Ai,
    system: &str,
    user: &str,
    pictures: &[Picture],
) -> Result<T> {
    let (r, _) = ask(ai, system, user, pictures, true, answer::read, Of::One).await?;
    Ok(r.value)
}

/// What a question is about, which decides what to do when it is too big.
#[derive(Clone, Copy, PartialEq)]
enum Of {
    /// One thing: its text is shortened
    One,
    /// Several entries together: asked in halves
    Together,
    /// Several entries, each with its answer: what is missing is asked again
    Each,
}

/// The share `keep` of a text that is too long for the model: its start, and some of its end,
/// where the question often is.
fn shortened(t: &str, keep: f64) -> String {
    let n = t.chars().count();
    let kept = (n as f64 * keep) as usize;
    let (start, end) = (kept - kept / 5, kept / 5);
    let first: String = t.chars().take(start).collect();
    let last: String = t.chars().skip(n - end).collect();
    format!("{first}\n[… left out, as the text is too long …]\n{last}")
}

/// How often one question is asked in all, when the answer cannot be read or is cut off.
const ROUNDS: usize = 3;

/// The answer, and whether the text had to be shortened for it.
async fn ask<T: JsonSchema>(
    ai: &dyn Ai,
    system: &str,
    user: &str,
    pictures: &[Picture],
    all_required: bool,
    read: Reader<T>,
    of: Of,
) -> Result<(Read<T>, bool)> {
    let mut user = user.to_string();
    let schema = json_schema_for::<T>();
    let mut strict = schema.clone();
    if all_required {
        require_all(&mut strict);
    }
    let rule = crate::addressed::RULE;
    let system = format!(
        "{system}\n\n{rule}\n\nRespond with a single JSON object only, matching this JSON schema:\n{strict}"
    );
    for of in crate::addressed::whose(&user) {
        crate::fit::addressed(&of);
    }
    let kind = T::schema_name();
    let mut question = user.clone();
    let mut part: Option<Read<T>> = None;
    let mut bad: Vec<Problem> = vec![];
    let mut why = String::new();
    let model = ai_work::asking(&kind, async { ai.model_name(Tier::Main) }).await;
    let meter = ai.meter();
    let note = |bad: Vec<Problem>, solved: bool| {
        if let Some(m) = &meter {
            m.unread(
                &kind,
                &model,
                bad.iter().filter(|p| !p.answer.is_empty()).count(),
            );
            m.answers.note(bad, solved);
        }
    };
    let mut less = false;
    for round in 1..=ROUNDS {
        // the last time without an enforced form: enforcing it can spoil an answer
        let form = (round < ROUNDS).then_some(&strict);
        let mut shorter = 0;
        let text = loop {
            let asked = async {
                match pictures.is_empty() {
                    true => ai.complete(&system, &question, form).await,
                    false => {
                        let ask = ai.complete_with(Tier::Main, &system, &question, pictures, form);
                        ask.await.map(|r| r.0)
                    }
                }
            };
            let answer = ai_work::asking(&kind, or_cancelled(asked)).await;
            let e = match answer {
                Ok(t) => break t,
                Err(e) => e,
            };
            if e.is::<Cancelled>() {
                return Err(e);
            }
            let big = e.downcast_ref::<TooBig>().filter(|t| t.text);
            if let Some(big) =
                big.filter(|_| of == Of::One && round == 1 && shorter < 3 && user.len() > 2000)
            {
                shorter += 1;
                // the instructions stay whole
                let (s, u) = (
                    estimate_tokens(&system) as f64,
                    estimate_tokens(&user) as f64,
                );
                let fits = big.fits.map_or(0.5, |f| ((s + u) * f * 0.95 - s) / u);
                if !less {
                    less = true;
                    crate::fit::cut("");
                }
                user = shortened(&user, fits.clamp(0.1, 0.9));
                question = user.clone();
                let why = "the text was too long for the model: only part of it was sent";
                tracing::warn!("{why} ({} characters)", user.len());
                bad.push(Problem::new(&model, &system, why, ""));
                continue;
            }
            note(bad, part.is_some());
            return part.map(|p| (p, less)).ok_or(e);
        };
        let (end, problem) = match read(&text, &schema) {
            Ok(r) if r.end == End::Complete => {
                note(bad, true);
                return Ok((r, less));
            }
            Ok(r) => {
                let end = r.end;
                // the fullest one is kept
                if part.is_none() || end == End::SomeMissing {
                    part = Some(r);
                }
                (Some(end), "the answer was cut off".to_string())
            }
            Err(u) if u.cut => (Some(End::Partial), "the answer was cut off".to_string()),
            Err(u) => (None, u.why),
        };
        tracing::warn!("answer {round} of {ROUNDS} not usable as it is: {problem}");
        bad.push(Problem::new(&model, &system, &problem, &text));
        why = problem;
        if end.is_some() {
            if of != Of::One || round > 1 {
                break;
            }
            question = format!(
                "{user}\n\nYour previous answer was too long and was cut off. Answer again, shorter: \
                 one short sentence per text, no extra spaces or line breaks, only the most \
                 important entries."
            );
            continue;
        }
        let shape = answer::outline(&schema);
        let previous = if text.contains(['{', '[']) {
            let t: String = text.chars().take(4000).collect();
            format!("\nPrevious answer:\n{t}\n")
        } else {
            String::new()
        };
        question = format!(
            "{user}\n\nYour previous answer did not match the schema.\nError: {why}\n{previous}\
             Return only the corrected JSON object, in this form and with these names, without \
             any text before or after it:\n{shape}"
        );
    }
    let usable = part.as_ref().is_some_and(|p| match of {
        Of::One => true,
        Of::Together => false,
        Of::Each => p.end == End::SomeMissing,
    });
    note(bad, usable);
    match part {
        Some(p) if usable => Ok((p, less)),
        Some(_) => Err(anyhow!(TooBig::answer(why))),
        None if why.contains("cut off") => Err(anyhow!(TooBig::answer(why))),
        None => Err(anyhow!(BadAnswer(why))),
    }
}

/// What the batches of one run learnt about the model, so later ones start with it.
#[derive(Default)]
pub struct Learned {
    /// Requests longer than this did not work (characters; 0: no limit known)
    longest: AtomicUsize,
    /// Entries it says nothing about have nothing to say: asked again without a result
    omits: AtomicBool,
    /// An answer had no more entries than this, although more were asked for (0: none was short)
    most: AtomicUsize,
}

/// Fewer entries in a request than this do not make an answer more complete.
const FEWEST: usize = 5;

impl Learned {
    fn too_long(&self, text: &str) -> bool {
        let n = self.longest.load(Relaxed);
        n > 0 && text.len() > n
    }

    /// Entries in a request that the model answers completely.
    fn most(&self) -> usize {
        match self.most.load(Relaxed) {
            0 => usize::MAX,
            n => n,
        }
    }

    /// An answer had only `n` of the entries.
    fn answered(&self, n: usize) {
        let n = n.max(FEWEST);
        let _ = self
            .most
            .fetch_update(Relaxed, Relaxed, |m| (m == 0 || n < m).then_some(n));
    }

    /// A request of this length did not work.
    fn shorter_than(&self, text: &str) {
        let less = text.len() * 2 / 3;
        let _ = self
            .longest
            .fetch_update(Relaxed, Relaxed, |l| (l == 0 || less < l).then_some(less));
    }
}

/// A question about several entries (stories, tests, requirements) in one request. A request that
/// is too big for the model, or that a filter turned down, is asked again in halves, so one entry
/// does not take the others with it.
pub struct Entries<'a> {
    pub ai: &'a dyn Ai,
    pub system: &'a str,
    /// The text before the entries
    pub head: &'a str,
    /// What the model calls each entry (a Jira key, a number), and its text
    pub entries: Vec<(String, String)>,
    pub learned: &'a Learned,
    /// Ask no more (cancelled, over the budget)
    pub stop: &'a (dyn Fn() -> bool + Sync),
}

/// The answers about each entry of a question.
pub struct Each<V> {
    /// By the entry's place in the question
    pub found: BTreeMap<usize, V>,
    /// Entries the model says nothing about, also when asked again
    pub silent: BTreeSet<usize>,
    /// Entries of which it saw only a part
    pub cut: BTreeSet<usize>,
    /// Entries that an answer left out, so that they were asked again
    pub again: usize,
    /// Answers that ended before the last entry, such as at the server's limit
    pub ended: usize,
    /// Why the first entry without an answer has none
    pub error: Option<anyhow::Error>,
}

/// The text of a request about some of the entries, by their places.
pub type Write<'a> = dyn Fn(&[usize]) -> String + Sync + 'a;

/// The answers about the entries together, one per request that was needed.
pub struct Together<T> {
    pub answers: Vec<T>,
    /// Entries without an answer
    pub failed: usize,
    pub error: Option<anyhow::Error>,
}

/// What to do after a request that failed.
enum Next {
    Halves,
    Skip,
    /// The server is down or refuses everything: the rest would fail too
    Stop,
}

impl Entries<'_> {
    fn text(&self, of: &[usize]) -> String {
        let mut t = self.head.to_string();
        for i in of {
            t.push('\n');
            t.push_str(&self.entries[*i].1);
        }
        t
    }

    /// The question about all entries.
    pub fn whole(&self) -> String {
        self.text(&(0..self.entries.len()).collect::<Vec<_>>())
    }

    /// `whole`: the number of entries in a request adapts as well.
    fn after(
        &self,
        e: &anyhow::Error,
        (user, of): (&str, usize),
        whole: bool,
        halved: usize,
    ) -> Next {
        let several = of > 1;
        let too_big = e.downcast_ref::<TooBig>();
        let big = too_big.is_some();
        let declined = e.downcast_ref::<Declined>().is_some();
        let bad = e.downcast_ref::<BadAnswer>().is_some();
        if big && several {
            // the next requests need not try it
            match too_big.is_some_and(|b| b.text) || !whole {
                true => self.learned.shorter_than(user),
                // how long an answer takes depends on what it is about, not on the text
                false => self.learned.answered(of / 2),
            }
        }
        match (big || declined, bad) {
            (true, _) if several => Next::Halves,
            // a shorter answer may be easier to get right; much shorter ones are not
            (_, true) if several && halved == 0 => Next::Halves,
            (false, false) => Next::Stop,
            _ => Next::Skip,
        }
    }

    /// An answer about each entry. What the answer leaves out is asked again; `may_omit`: the
    /// model may leave out entries it has nothing to say about, so it is not asked again for
    /// them in every request. `split`: an answer's entries with their names.
    pub async fn each<T: DeserializeOwned + JsonSchema, V>(
        &self,
        may_omit: bool,
        split: fn(T) -> Vec<(String, V)>,
    ) -> Each<V> {
        self.each_of(may_omit, None, split).await
    }

    /// Like [`Self::each`], with every field of an entry asked for: some models leave out all that
    /// the schema does not call required, also what the instructions ask for. `write` puts the
    /// request together, as entries can have texts in common. After an answer that left out
    /// entries, fewer of them go into the next requests.
    pub async fn each_whole<T: DeserializeOwned + JsonSchema, V>(
        &self,
        write: &Write<'_>,
        split: fn(T) -> Vec<(String, V)>,
    ) -> Each<V> {
        self.each_of(false, Some(write), split).await
    }

    async fn each_of<T: DeserializeOwned + JsonSchema, V>(
        &self,
        may_omit: bool,
        write: Option<&Write<'_>>,
        split: fn(T) -> Vec<(String, V)>,
    ) -> Each<V> {
        let whole = write.is_some();
        let mut out = Each {
            found: BTreeMap::new(),
            silent: BTreeSet::new(),
            cut: BTreeSet::new(),
            again: 0,
            ended: 0,
            error: None,
        };
        // the entries of a request, whether they were asked before, and halved as unreadable
        let mut open = vec![((0..self.entries.len()).collect::<Vec<_>>(), false, 0usize)];
        while let Some((batch, again, halved)) = open.pop() {
            if batch.is_empty() {
                continue;
            }
            if (self.stop)() {
                break;
            }
            let most = self.learned.most();
            if whole && batch.len() > most {
                let (a, b) = batch.split_at(most);
                open.push((b.to_vec(), again, halved));
                open.push((a.to_vec(), again, halved));
                continue;
            }
            let several = batch.len() > 1;
            let mut halves = |halved: usize| {
                let (a, b) = batch.split_at(batch.len().div_ceil(2));
                open.push((b.to_vec(), again, halved));
                open.push((a.to_vec(), again, halved));
            };
            let mut user = match write {
                Some(write) => write(&batch),
                None => self.text(&batch),
            };
            if whole && again {
                user.push_str("\n\n===\nAn earlier answer said nothing about these, or left fields out. Fill in every field of every entry.");
            }
            if several && self.learned.too_long(&user) {
                halves(halved);
                continue;
            }
            let r = ask::<T>(
                self.ai,
                self.system,
                &user,
                &[],
                whole,
                answer::read,
                if several { Of::Each } else { Of::One },
            )
            .await;
            let r = match r {
                Ok((r, less)) => {
                    if let (true, [i]) = (less, batch.as_slice()) {
                        crate::fit::cut(&self.entries[*i].0);
                        out.cut.insert(*i);
                    }
                    r
                }
                // the job was cancelled: no failure of these entries
                Err(e) if e.is::<Cancelled>() => break,
                Err(e) => {
                    let next = self.after(&e, (&user, batch.len()), whole, halved);
                    if matches!(next, Next::Halves) {
                        tracing::warn!("asking about {} entries in halves: {e:#}", batch.len());
                        let bad = e.downcast_ref::<BadAnswer>().is_some();
                        halves(halved + usize::from(bad));
                        continue;
                    }
                    tracing::warn!("no answer about {} entries: {e:#}", batch.len());
                    out.error.get_or_insert(e);
                    if matches!(next, Next::Stop) {
                        break;
                    }
                    continue;
                }
            };
            let mut left = batch.clone();
            let mut unnamed = vec![];
            for (name, v) in split(r.value) {
                match left
                    .iter()
                    .position(|i| is_named(&self.entries[*i].0, &name))
                {
                    Some(p) => drop(out.found.insert(left.remove(p), v)),
                    None => unnamed.push(v),
                }
            }
            // the only entry, whatever it is called
            if let ([i], false, 1) = (left.as_slice(), several, unnamed.len()) {
                out.found.extend(unnamed.pop().map(|v| (*i, v)));
                left.clear();
            }
            if left.is_empty() {
                continue;
            }
            let complete = r.end == End::Complete;
            let none = left.len() == batch.len();
            out.ended += usize::from(!complete);
            if !none {
                self.learned.answered(batch.len() - left.len());
            }
            if complete && may_omit && self.learned.omits.load(Relaxed) {
                out.silent.extend(left);
            } else if none && again {
                if complete {
                    self.learned.omits.store(true, Relaxed);
                    out.silent.extend(left);
                }
            } else {
                out.again += left.len();
                open.push((left, true, halved));
            }
        }
        out
    }

    /// Answers about the entries together, such as groups of them. Entries that had to be asked
    /// apart are not compared with each other.
    pub async fn together<T: DeserializeOwned + JsonSchema>(&self) -> Together<T> {
        let mut out = Together {
            answers: vec![],
            failed: 0,
            error: None,
        };
        let mut open = vec![((0..self.entries.len()).collect::<Vec<_>>(), 0usize)];
        while let Some((batch, halved)) = open.pop() {
            if (self.stop)() {
                out.failed += batch.len() + open.iter().map(|b| b.0.len()).sum::<usize>();
                break;
            }
            let several = batch.len() > 1;
            let mut halves = |halved: usize| {
                let (a, b) = batch.split_at(batch.len().div_ceil(2));
                open.push((b.to_vec(), halved));
                open.push((a.to_vec(), halved));
            };
            let user = self.text(&batch);
            if several && self.learned.too_long(&user) {
                halves(halved);
                continue;
            }
            let of = if several { Of::Together } else { Of::One };
            match ask::<T>(self.ai, self.system, &user, &[], false, answer::read, of).await {
                Ok((r, _)) => out.answers.push(r.value),
                Err(e) => {
                    let next = self.after(&e, (&user, batch.len()), false, halved);
                    if matches!(next, Next::Halves) {
                        let bad = e.downcast_ref::<BadAnswer>().is_some();
                        halves(halved + usize::from(bad));
                        continue;
                    }
                    tracing::warn!("no answer about {} entries: {e:#}", batch.len());
                    out.failed += batch.len();
                    out.error.get_or_insert(e);
                    if matches!(next, Next::Stop) {
                        out.failed += open.iter().map(|b| b.0.len()).sum::<usize>();
                        break;
                    }
                }
            }
        }
        out
    }
}

/// The AI answered about none of the entries: what was found earlier is kept.
#[derive(Debug)]
pub struct NoAnswers {
    /// "issues", "stories"
    pub what: &'static str,
    pub of: usize,
    pub why: String,
}
impl std::fmt::Display for NoAnswers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the AI could not check any of the {} {}, so the earlier results are kept. {}",
            self.of, self.what, self.why
        )
    }
}
impl std::error::Error for NoAnswers {}

/// Whether an answer's name means this entry: "SHOP-1", "shop-1: Register", "Group 3", "3.0".
pub fn is_named(entry: &str, name: &str) -> bool {
    let (e, n) = (entry.trim().to_uppercase(), name.trim().to_uppercase());
    if e == n {
        return true;
    }
    let number = |s: &str| {
        let digits: String = s
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse::<u64>().ok()
    };
    if e.chars().all(|c| c.is_ascii_digit()) {
        return number(&n) == number(&e);
    }
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_');
    n.match_indices(&e)
        .any(|(i, m)| !word(n[..i].chars().last()) && !word(n[i + m.len()..].chars().next()))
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
    let limits = ["-requests", "-tokens", ""].map(|k| {
        let left = h(&format!("x-ratelimit-remaining{k}")).and_then(|v| v.parse::<f64>().ok());
        let reset = h(&format!("x-ratelimit-reset{k}")).and_then(until);
        (left, reset)
    });
    // the limit that is used up, when the server says which one it is
    let used = limits.iter().filter(|(left, _)| *left == Some(0.0));
    let resets = used.filter_map(|l| l.1).max();
    let resets = resets.or_else(|| limits.iter().filter_map(|l| l.1).max());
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

/// When a limit starts again: how long that takes ("20s"), or the time itself (seconds or
/// milliseconds since 1970, or a date).
fn until(v: &str) -> Option<Duration> {
    let from_now = |ms: f64| {
        let now = jiff::Timestamp::now().as_millisecond() as f64;
        Duration::from_secs_f64((ms - now).max(0.0) / 1000.0)
    };
    match v.parse::<f64>() {
        Ok(n) if n > 1e11 => Some(from_now(n)),
        Ok(n) if n > 1e9 => Some(from_now(n * 1000.0)),
        Ok(n) => Some(Duration::from_secs_f64(n.max(0.0))),
        Err(_) => match v.parse::<jiff::Timestamp>() {
            Ok(t) => Some(from_now(t.as_millisecond() as f64)),
            Err(_) => parse_duration(v),
        },
    }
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
    use crate::gateway::usage_of;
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
