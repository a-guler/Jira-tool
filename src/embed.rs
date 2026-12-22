//! Embedding model client (OpenAI-compatible `POST {base}/embeddings`) and similarity helpers.
//!
//! Used to find tests that belong to a story but are not linked in Jira, to skip suggested
//! tests that duplicate existing ones, and to give the AI the most relevant tests as context.
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Client;
use serde_json::{json, Value};

use crate::config::Settings;
use crate::models::Issue;
use crate::store::Store;

#[async_trait]
pub trait Embedder: Send + Sync {
    /// Model name, used as the cache key namespace.
    fn model(&self) -> &str;
    /// One vector per input text, in the same order.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}

/// Text that represents an issue for similarity search.
pub fn issue_text(i: &Issue) -> String {
    let mut t = i.summary.clone();
    for part in [&i.description, &i.acceptance_criteria] {
        if !part.trim().is_empty() {
            t.push('\n');
            t.push_str(part.trim());
        }
    }
    t.chars().take(2000).collect()
}

pub fn normalize(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

/// Cosine similarity of two normalised vectors.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn text_key(text: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    format!("{:016x}-{}", h.finish(), text.len())
}

/// Embed `texts`, reusing vectors cached in the database; only new texts are sent to the model.
pub async fn embed_cached(
    e: &dyn Embedder,
    store: &Store,
    texts: &[String],
) -> Result<Vec<Vec<f32>>> {
    let keys: Vec<String> = texts.iter().map(|t| text_key(t)).collect();
    let mut found: HashMap<String, Vec<f32>> = store.get_embeddings(e.model(), &keys)?;
    let mut missing: Vec<(String, String)> = Vec::new();
    for (k, t) in keys.iter().zip(texts) {
        if !found.contains_key(k) && !missing.iter().any(|(mk, _)| mk == k) {
            missing.push((k.clone(), t.clone()));
        }
    }
    for chunk in missing.chunks(32) {
        let inputs: Vec<String> = chunk.iter().map(|(_, t)| t.clone()).collect();
        let vecs = e.embed(&inputs).await?;
        if vecs.len() != inputs.len() {
            bail!(
                "embedding server returned {} vectors for {} texts",
                vecs.len(),
                inputs.len()
            );
        }
        let rows: Vec<(String, Vec<f32>)> = chunk
            .iter()
            .map(|(k, _)| k.clone())
            .zip(vecs.into_iter().map(normalize))
            .collect();
        store.put_embeddings(e.model(), &rows)?;
        found.extend(rows);
    }
    keys.iter()
        .map(|k| {
            found
                .get(k)
                .cloned()
                .ok_or_else(|| anyhow!("missing embedding"))
        })
        .collect()
}

/// OpenAI-compatible embeddings endpoint (Ollama, vLLM, LM Studio, llama.cpp, TEI, gateways).
pub struct OpenAiEmbedder {
    http: Client,
    url: String,
    model: String,
}

impl OpenAiEmbedder {
    pub fn new(s: &Settings) -> Result<Self> {
        // An empty embedding address means "same server (and key) as the chat model".
        let same_server = s.emb_base_url.is_empty();
        let base = if same_server {
            &s.ai_base_url
        } else {
            &s.emb_base_url
        };
        let key = if same_server {
            &s.ai_api_key
        } else {
            &s.emb_api_key
        };
        let mut h = HeaderMap::new();
        for (k, v) in &s.ai_extra_headers {
            h.insert(
                HeaderName::from_bytes(k.as_bytes())?,
                HeaderValue::from_str(v)?,
            );
        }
        if !key.is_empty() {
            let (name, prefix) = if same_server {
                (s.ai_auth_header.as_str(), s.ai_auth_prefix.as_str())
            } else {
                ("Authorization", "Bearer ")
            };
            let mut v = HeaderValue::from_str(&format!("{prefix}{key}"))?;
            v.set_sensitive(true);
            h.insert(HeaderName::from_bytes(name.as_bytes())?, v);
        }
        Ok(Self {
            http: crate::http::builder()
                .default_headers(h)
                .timeout(Duration::from_secs(s.ai_timeout_s))
                .build()?,
            url: format!("{}/embeddings", base.trim_end_matches('/')),
            model: s.emb_model.clone(),
        })
    }
}

#[async_trait]
impl Embedder for OpenAiEmbedder {
    fn model(&self) -> &str {
        &self.model
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let body = json!({ "model": self.model, "input": texts });
        let mut attempt = 0u32;
        let v: Value = loop {
            let resp = self
                .http
                .post(&self.url)
                .json(&body)
                .send()
                .await
                .with_context(|| format!("embedding server unreachable: {}", self.url))?;
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            // busy (rate limit / overloaded): wait as asked, for up to about 15 minutes in all
            let busy = matches!(status, 429 | 503 | 529);
            if (busy && attempt < 30) || (matches!(status, 500 | 502 | 504) && attempt < 3) {
                let wait = crate::ai::retry_wait(&headers, &v)
                    .unwrap_or(Duration::from_secs((5u64 << attempt.min(4)).min(60)))
                    .min(Duration::from_secs(120));
                tracing::warn!("embedding server returned {status}, retrying in {wait:?}");
                attempt += 1;
                tokio::time::sleep(wait).await;
                continue;
            }
            if !(200..300).contains(&status) {
                bail!("embedding server returned {status}: {v}");
            }
            break v;
        };
        let mut data: Vec<(usize, Vec<f32>)> = v["data"]
            .as_array()
            .ok_or_else(|| anyhow!("unexpected embedding response: {v}"))?
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let idx = d["index"].as_u64().map(|x| x as usize).unwrap_or(i);
                let vec = d["embedding"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_f64().map(|f| f as f32))
                    .collect();
                (idx, vec)
            })
            .collect();
        data.sort_by_key(|(i, _)| *i);
        let out: Vec<Vec<f32>> = data.into_iter().map(|(_, v)| v).collect();
        if out.iter().any(|v| v.is_empty()) {
            bail!("embedding server returned an empty vector");
        }
        Ok(out)
    }
}

/// Demo embedder: hashed bag of words. Crude, but similar wording gives similar vectors.
pub struct DemoEmbedder;

const STOP: &[&str] = &[
    "the", "a", "an", "and", "or", "to", "of", "is", "are", "be", "for", "with", "on", "in",
    "verify", "shop", "test", "user", "when", "that", "this", "it", "can", "by",
];

#[async_trait]
impl Embedder for DemoEmbedder {
    fn model(&self) -> &str {
        "demo-bag-of-words"
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0f32; 512];
                for w in t.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
                    let w = w.trim_end_matches('s');
                    if w.len() < 3 || STOP.contains(&w) {
                        continue;
                    }
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    w.hash(&mut h);
                    v[(h.finish() % 512) as usize] += 1.0;
                }
                v
            })
            .collect())
    }
}

pub fn build(
    s: &Settings,
    sent: &Arc<crate::privacy::SentLog>,
) -> Result<Option<Arc<dyn Embedder>>> {
    let private = |e: Arc<dyn Embedder>| -> Option<Arc<dyn Embedder>> {
        let e = crate::privacy::PrivateEmbedder::new(e, s, sent.clone());
        Some(Arc::new(e))
    };
    if s.demo_mode {
        return Ok(private(Arc::new(DemoEmbedder)));
    }
    if s.emb_model.is_empty() || (s.emb_base_url.is_empty() && s.ai_base_url.is_empty()) {
        return Ok(None);
    }
    Ok(private(Arc::new(OpenAiEmbedder::new(s)?)))
}
