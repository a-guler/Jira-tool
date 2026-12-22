//! Lists the models a server offers (`GET /v1/models`), so the settings page can offer a choice.
use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Serialize;
use serde_json::Value;

use crate::config::{ApiStyle, Settings};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Chat,
    Embedding,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ModelEntry {
    pub id: String,
    /// The name suggests an embedding model (most servers do not say which is which).
    pub embedding: bool,
}

/// Names of common embedding model families.
pub fn looks_like_embedding(id: &str) -> bool {
    let id = id.to_lowercase();
    [
        "embed",
        "bge-",
        "bge:",
        "/bge",
        "e5-",
        "gte-",
        "minilm",
        "mxbai",
        "nomic",
        "arctic-embed",
        "jina-emb",
        "snowflake",
    ]
    .iter()
    .any(|k| id.contains(k))
        || id.starts_with("bge")
        || id.starts_with("e5")
        || id.starts_with("gte")
}

/// Address, key and auth header for the chat or embedding server, as the clients use them.
fn endpoint(s: &Settings, t: Target) -> (String, String, String, String) {
    let own_emb = t == Target::Embedding && !s.emb_base_url.is_empty();
    if own_emb {
        (
            s.emb_base_url.clone(),
            s.emb_api_key.clone(),
            "Authorization".into(),
            "Bearer ".into(),
        )
    } else {
        (
            s.ai_base_url.clone(),
            s.ai_api_key.clone(),
            s.ai_auth_header.clone(),
            s.ai_auth_prefix.clone(),
        )
    }
}

/// Parse the answer of `/models`. Accepts the OpenAI/Anthropic shape (`{"data":[{"id":..}]}`)
/// and the Ollama-native shape (`{"models":[{"name":..}]}`).
pub fn parse_models(v: &Value) -> Vec<ModelEntry> {
    let items = v
        .get("data")
        .or_else(|| v.get("models"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut ids: Vec<String> = items
        .iter()
        .filter_map(|m| {
            m.as_str()
                .or_else(|| m.get("id").and_then(Value::as_str))
                .or_else(|| m.get("name").and_then(Value::as_str))
                .or_else(|| m.get("model").and_then(Value::as_str))
                .map(String::from)
        })
        .collect();
    ids.sort_by_key(|a| a.to_lowercase());
    ids.dedup();
    ids.into_iter()
        .map(|id| ModelEntry {
            embedding: looks_like_embedding(&id),
            id,
        })
        .collect()
}

/// Ask the server which models it has.
pub async fn list_models(s: &Settings, t: Target) -> Result<(String, Vec<ModelEntry>)> {
    let (base, key, header, prefix) = endpoint(s, t);
    if base.is_empty() {
        bail!("Enter the server address first.");
    }
    let anthropic = t == Target::Chat && s.ai_api_style == ApiStyle::Anthropic;
    let url = if anthropic {
        format!(
            "{}/v1/models?limit=1000",
            base.trim_end_matches('/').trim_end_matches("/v1")
        )
    } else {
        format!("{}/models", base.trim_end_matches('/'))
    };
    let mut h = HeaderMap::new();
    for (k, v) in &s.ai_extra_headers {
        h.insert(
            HeaderName::from_bytes(k.as_bytes())?,
            HeaderValue::from_str(v)?,
        );
    }
    if !key.is_empty() {
        let mut v = HeaderValue::from_str(&format!("{prefix}{key}"))?;
        v.set_sensitive(true);
        h.insert(HeaderName::from_bytes(header.as_bytes())?, v);
    }
    let http = crate::http::builder()
        .default_headers(h)
        .timeout(Duration::from_secs(20))
        .build()?;
    // an older gateway knows only the version before
    let mut versions = vec!["2026-10-21", "2023-06-01"];
    let resp = loop {
        let mut ask = http.get(&url);
        if anthropic {
            ask = ask.header("anthropic-version", versions.remove(0));
        }
        let resp = ask
            .send()
            .await
            .with_context(|| format!("error sending request to {url}"))?;
        let status = resp.status();
        if status.is_success() {
            break resp;
        }
        let body = resp.text().await.unwrap_or_default();
        if anthropic && status == 400 && !versions.is_empty() && body.contains("version") {
            continue;
        }
        bail!(
            "{url} answered {}: {}",
            status.as_u16(),
            body.chars().take(300).collect::<String>()
        );
    };
    let v: Value = resp
        .json()
        .await
        .with_context(|| format!("{url} did not answer with JSON"))?;
    let models = parse_models(&v);
    if models.is_empty() {
        bail!("{url} answered, but listed no models");
    }
    Ok((url, models))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_common_shapes() {
        let openai = json!({"object":"list","data":[{"id":"qwen3:14b"},{"id":"nomic-embed-text:latest"},{"id":"bge-m3"}]});
        let m = parse_models(&openai);
        assert_eq!(
            m.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["bge-m3", "nomic-embed-text:latest", "qwen3:14b"]
        );
        assert_eq!(
            m.iter().map(|m| m.embedding).collect::<Vec<_>>(),
            [true, true, false]
        );
        let ollama = json!({"models":[{"name":"llama3.1:8b"},{"name":"mxbai-embed-large"}]});
        assert_eq!(parse_models(&ollama).len(), 2);
        assert!(parse_models(&json!({"error":"x"})).is_empty());
    }
}
