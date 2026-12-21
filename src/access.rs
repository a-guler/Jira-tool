//! Sign-in for a server that others can reach: one password, and a session cookie in each
//! browser that knows it. On this computer only (127.0.0.1) nothing is asked.
use std::sync::Arc;

use anyhow::{bail, Result};
use axum::http::{header, HeaderMap};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Map, Value};

use crate::store::Store;

/// A password this app made up, when none was set for a server others can reach.
pub const PASSWORD_KEY: &str = "access_password";
/// The sessions: a digest of token and password -> until when (Unix seconds).
pub const SESSIONS_KEY: &str = "access_sessions";
const COOKIE: &str = "jta_session";
/// Days until a browser has to sign in again.
const DAYS: i64 = 30;
const MIN_LENGTH: usize = 8;
/// Sessions kept; the oldest go first.
const MOST: usize = 1000;

pub struct Access {
    password: String,
    store: Arc<Store>,
    /// Passwords checked at the same time; a wrong one takes a second, so guessing is slow.
    checks: tokio::sync::Semaphore,
}

/// `n` random bytes as hex.
fn random(n: usize) -> Result<String> {
    let mut b = vec![0; n];
    if SystemRandom::new().fill(&mut b).is_err() {
        bail!("this computer gives no random numbers");
    }
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn digest(parts: &[&str]) -> String {
    let text = parts.join("\n");
    let d = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    d.as_ref().iter().map(|x| format!("{x:02x}")).collect()
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

impl Access {
    /// Whether to ask for a password, and which: `setting` is ACCESS_PASSWORD ("off": never),
    /// `local`: only this computer can reach the server. A server others can reach gets a
    /// password of its own when none is set; it is written to the log.
    pub fn from_setting(setting: &str, local: bool, store: Arc<Store>) -> Result<Option<Self>> {
        let setting = setting.trim();
        let password = match setting {
            "off" => {
                if !local {
                    tracing::warn!("ACCESS_PASSWORD=off: everybody who can reach this address can read the projects and change Jira");
                }
                return Ok(None);
            }
            "" if local => return Ok(None),
            "" => {
                let kept = store.get_setting(PASSWORD_KEY)?;
                let p = match kept.as_ref().and_then(Value::as_str) {
                    Some(p) => p.to_string(),
                    None => {
                        let p = random(10)?;
                        store.put_setting(PASSWORD_KEY, &json!(p))?;
                        p
                    }
                };
                tracing::warn!(
                    "Password to sign in: {p}  (set ACCESS_PASSWORD to choose your own)"
                );
                p
            }
            p if p.chars().count() < MIN_LENGTH => {
                bail!("ACCESS_PASSWORD must have at least {MIN_LENGTH} characters")
            }
            p => p.to_string(),
        };
        Ok(Some(Self {
            password,
            store,
            checks: tokio::sync::Semaphore::new(4),
        }))
    }

    fn is_password(&self, given: &str) -> bool {
        // digests: the time does not tell how much of it is right
        digest(&[given]) == digest(&[&self.password])
    }

    /// A new session's cookie when the password is right. `https`: the browser came over HTTPS.
    pub async fn sign_in(&self, given: &str, https: bool) -> Result<Option<String>> {
        let _one_of_few = self.checks.acquire().await?;
        if !self.is_password(given) {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            return Ok(None);
        }
        let token = random(32)?;
        let id = digest(&[&token, &self.password]);
        self.store.change_setting(SESSIONS_KEY, |old| {
            let mut m = sessions(old);
            m.insert(id.clone(), json!(now() + DAYS * 86400));
            while m.len() > MOST {
                let oldest = m
                    .iter()
                    .min_by_key(|(_, t)| t.as_i64())
                    .map(|x| x.0.clone());
                m.remove(&oldest.unwrap_or_default());
            }
            Ok(Value::Object(m))
        })?;
        Ok(Some(cookie(&token, DAYS * 86400, https)))
    }

    /// End the session of this browser; the cookie that removes the old one.
    pub fn sign_out(&self, h: &HeaderMap, https: bool) -> Result<String> {
        if let Some(token) = token_of(h) {
            let id = digest(&[token, &self.password]);
            self.store.change_setting(SESSIONS_KEY, |old| {
                let mut m = sessions(old);
                m.remove(&id);
                Ok(Value::Object(m))
            })?;
        }
        Ok(cookie("", 0, https))
    }

    /// Whether the request comes from a signed-in browser, or carries the password itself
    /// (`Authorization: Bearer …`, for scripts).
    pub fn allows(&self, h: &HeaderMap) -> bool {
        if let Some(token) = token_of(h) {
            let id = digest(&[token, &self.password]);
            let kept = self.store.get_setting(SESSIONS_KEY).ok().flatten();
            let until = kept.as_ref().and_then(|v| v[&id].as_i64());
            if until.is_some_and(|t| t > now()) {
                return true;
            }
        }
        h.get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|p| self.is_password(p))
    }
}

/// The sessions that have not ended.
fn sessions(old: Option<Value>) -> Map<String, Value> {
    let Some(Value::Object(mut m)) = old else {
        return Map::new();
    };
    let now = now();
    m.retain(|_, t| t.as_i64().is_some_and(|t| t > now));
    m
}

fn token_of(h: &HeaderMap) -> Option<&str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, v)| *k == COOKIE && !v.is_empty())
        .map(|(_, v)| v)
}

fn cookie(token: &str, seconds: i64, https: bool) -> String {
    let secure = if https { "; Secure" } else { "" };
    format!("{COOKIE}={token}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Lax{secure}")
}
