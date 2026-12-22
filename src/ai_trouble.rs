//! What went wrong when the AI server was asked, in words the user can act on, and which of it
//! waiting, a smaller request or somebody else can help with.
use std::time::Duration;

use serde_json::Value;

use crate::gateway::said;
use crate::trouble::{Kind, Refused};

/// The quota or the budget is used up: asking again in a moment does not help.
#[derive(Clone, Debug)]
pub struct UsedUp(pub String);

impl std::fmt::Display for UsedUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the quota or budget of the AI gateway is used up. Ask the person who manages it, or \
             continue when it is renewed. Its answer: {}",
            self.0
        )
    }
}
impl std::error::Error for UsedUp {}

/// The server cannot be reached, is out of order, or does not let the app in: this says nothing
/// about the request.
#[derive(Clone, Debug)]
pub struct Away {
    why: String,
    /// It may be about this model only: another one on the same server may answer
    this_model: bool,
}

impl std::fmt::Display for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}
impl std::error::Error for Away {}

/// Why a model gives no answer, when another one on the same server may give one.
pub fn unavailable(e: &anyhow::Error) -> Option<&'static str> {
    if e.is::<UsedUp>() {
        return Some("has used up its quota");
    }
    let away = e.downcast_ref::<Away>()?;
    away.this_model.then_some("is not available")
}

fn has(t: &str, words: &[&str]) -> bool {
    words.iter().any(|w| t.contains(w))
}

/// Whether a refusal says that the quota or the budget is used up. `wait`: how long the server
/// asked to wait; per-minute quotas are worded the same way, but come with one.
pub fn used_up(status: u16, v: &Value, wait: Option<Duration>) -> bool {
    if status == 402 {
        return true;
    }
    if !matches!(status, 400 | 401 | 403 | 429) {
        return false;
    }
    let e = &v["error"];
    let mut t = said(v);
    for k in [&e["code"], &e["type"], &v["code"]] {
        t = format!("{t} {}", k.as_str().unwrap_or_default());
    }
    let t = t.to_lowercase();
    let sure = [
        "insufficient_quota",
        "budget_exceeded",
        "budget has been exceeded",
        "exceeded budget",
        "over budget",
        "billing_hard_limit",
        "billing hard limit",
        "billing_not_active",
        "credit balance is too low",
        "insufficient credit",
        "insufficient balance",
        "insufficient_balance",
        "bütçe",
    ];
    let maybe = [
        "exceeded your current quota",
        "exceeded your quota",
        "quota exceeded",
        "quota has been",
        "out of quota",
        "kotanız",
        "kota aş",
        "kota dol",
    ];
    has(&t, &sure) || (wait.is_none() && has(&t, &maybe))
}

/// A filter of the company or the provider did not let the text through.
pub fn declined(text: &str) -> bool {
    let t = text.to_lowercase();
    let filter = [
        "content_filter",
        "content filter",
        "content management policy",
        "content policy",
        "content_policy",
        "responsibleai",
        "safety system",
        "guardrail",
        "data loss prevention",
        "sensitive information",
        "sensitive data",
        "içerik filtre",
        "içerik politika",
        "hassas veri",
        "hassas bilgi",
    ];
    let prompt = has(&t, &["prompt", "content", "message", "input", "içerik"]);
    has(&t, &filter) || (prompt && has(&t, &["blocked by", "was blocked", "engellendi"]))
}

/// "2 hours", "45 minutes".
pub fn words(d: Duration) -> String {
    let (n, unit) = match d.as_secs() {
        s if s >= 36 * 3600 => (s.div_ceil(24 * 3600), "day"),
        s if s >= 90 * 60 => (s.div_ceil(3600), "hour"),
        s if s >= 90 => (s.div_ceil(60), "minute"),
        s => (s.max(1), "second"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// Why the AI server refused a request.
pub fn refused(status: u16, text: &str, model: &str, url: &str) -> anyhow::Error {
    let t = text.to_lowercase();
    let about_model = has(&t, &["model", "deployment"]);
    let why = match status {
        401 => "the AI gateway did not accept the API key (401). Check it in Settings → AI server.".to_string(),
        403 => format!("the AI gateway refused access (403). The API key may not be allowed to use \"{model}\": check both in Settings → AI server."),
        404 if about_model => format!("the AI gateway does not know the model \"{model}\" (404). Choose another one in Settings → AI server."),
        404 | 405 => format!("the AI gateway has nothing at the address {url} ({status}). Check the server address in Settings → AI server: it often ends in /v1."),
        500.. => format!("the AI gateway reported an internal error ({status}), also when asked again. Try again in a few minutes."),
        _ => format!("the AI gateway did not accept the request ({status})."),
    };
    let why = match text.trim() {
        "" => why,
        t => format!("{why} Its answer: {t}"),
    };
    let model = status == 404 && about_model;
    if model || matches!(status, 401 | 403 | 500..) {
        let this_model = status != 401;
        return Away { why, this_model }.into();
    }
    anyhow::anyhow!(why)
}

/// Why no answer arrived. `times`: how often it was tried.
pub fn lost(e: &reqwest::Error, url: &str, times: u32) -> Away {
    let host = reqwest::Url::parse(url).ok();
    let host = host.as_ref().map_or(url.to_string(), |u| {
        let port = u.port().map_or(String::new(), |p| format!(":{p}"));
        format!("{}{port}", u.host_str().unwrap_or_default())
    });
    let check = "Check your network or VPN connection, and the address in Settings → AI server.";
    let why = match Refused::lost("AI server", e).kind {
        Kind::NoHost => format!("the address {host} of the AI gateway was not found. {check}"),
        Kind::Certificate => format!("this computer does not trust the certificate of the AI gateway ({host}). Ask your IT department to install the company's certificate on this computer."),
        Kind::Broken => format!("the connection to the AI gateway ({host}) was closed before its answer arrived, {times} times. Try again; if it happens again, a proxy in between may close connections too early."),
        _ => format!("the AI gateway could not be reached at {host}. {check}"),
    };
    Away {
        why,
        this_model: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quota_or_only_busy() {
        let e = |m: &str, c: &str| json!({"error": {"message": m, "code": c, "type": c}});
        let quota = "You exceeded your current quota, please check your plan and billing details.";
        let minute = Some(Duration::from_secs(20));
        assert!(used_up(429, &e(quota, "insufficient_quota"), minute));
        assert!(used_up(429, &e(quota, "429"), None));
        // the same words for a limit per minute
        assert!(!used_up(429, &e(quota, "RESOURCE_EXHAUSTED"), minute));
        let budget = "Budget has been exceeded! Current cost: 50.2, Max budget: 50.0";
        assert!(used_up(400, &e(budget, "400"), None));
        assert!(used_up(402, &json!({"detail": "Payment required"}), None));
        assert!(used_up(
            429,
            &json!({"message": "Aylık kotanız doldu"}),
            None
        ));
        assert!(!used_up(
            429,
            &e("Rate limit reached for requests", "rate_limit_exceeded"),
            None
        ));
        assert!(!used_up(500, &e("budget has been exceeded", ""), None));
    }

    #[test]
    fn filters() {
        for t in [
            "Request blocked by guardrail: data loss prevention",
            "The prompt was blocked by the company's rules",
            "content policy violation",
            "Mesaj içerik politikası nedeniyle engellendi",
        ] {
            assert!(declined(t), "{t}");
        }
        for t in [
            "This key is blocked by the administrator",
            "Your IP address was blocked",
            "You do not have access to this model",
        ] {
            assert!(!declined(t), "{t}");
        }
    }

    #[test]
    fn times_in_words() {
        let w = |s| words(Duration::from_secs(s));
        assert_eq!(w(7200), "2 hours");
        assert_eq!(w(45 * 60), "45 minutes");
        assert_eq!(w(1), "1 second");
        assert_eq!(w(3 * 86400), "3 days");
    }
}
