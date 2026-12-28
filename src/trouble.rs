//! What went wrong when Jira, Xray or Confluence was asked, in words the user can act on. The
//! answer itself (JSON, or a whole web page) goes to the log, never into a message.
use anyhow::{Error, Result};
use reqwest::{Response, StatusCode};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 401: the token (or the email and the token) is not accepted
    Token,
    /// 403 after failed sign-ins: Jira wants a person to sign in first
    Captcha,
    /// A web page where data was expected
    Page,
    /// 403
    Access,
    /// 404
    Missing,
    /// 429
    Limited,
    /// 502, 503, 504
    Down,
    /// Any other status
    Refused,
    /// No answer: the name is not known, nothing answers there, not in time, a certificate this
    /// computer does not trust, or the connection broke
    NoHost,
    NoAnswer,
    Slow,
    Certificate,
    Broken,
}

/// Jira (or Confluence) did not give what was asked for.
#[derive(Debug)]
pub struct Refused {
    pub kind: Kind,
    pub status: Option<StatusCode>,
    /// The whole answer
    pub text: String,
    /// Its own words, without JSON and without a web page around them
    pub said: String,
    server: &'static str,
    host: String,
    /// It signs in with an email and a token
    cloud: bool,
    /// For the technical line of a connection test
    detail: String,
}

/// Longest part of a server's own words in a message.
const LONGEST: usize = 300;

/// The reasons a server gives in its answer; empty when there are none to show.
pub fn said(text: &str) -> String {
    let all = match serde_json::from_str::<Value>(text) {
        Ok(v) => together(&reasons(&v)),
        Err(_) if is_page(text) => title(text),
        Err(_) => text.split_whitespace().collect::<Vec<_>>().join(" "),
    };
    crate::analyzer::clip(&all, LONGEST)
}

/// The reasons in an answer of Jira or Xray, each once.
pub fn reasons(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut add = |v: &Value| {
        let t = v.as_str().unwrap_or_default().trim();
        if !t.is_empty() && !out.iter().any(|o| o == t) {
            out.push(t.to_string());
        }
    };
    v["errorMessages"]
        .as_array()
        .into_iter()
        .flatten()
        .for_each(&mut add);
    match &v["errors"] {
        Value::Object(o) => o.values().for_each(&mut add),
        Value::Array(a) => a.iter().for_each(|e| {
            add(e);
            add(&e["message"]);
        }),
        _ => {}
    }
    for k in ["message", "error", "errorMessage"] {
        add(&v[k]);
    }
    out
}

/// Reasons as one text: sentences follow each other, others are set apart.
pub fn together(all: &[String]) -> String {
    let mut out = String::new();
    for r in all {
        if !out.is_empty() {
            out += if out.ends_with(['.', '!', '?']) {
                " "
            } else {
                "; "
            };
        }
        out += r;
    }
    out
}

fn is_page(text: &str) -> bool {
    let start: String = text.trim_start().chars().take(300).collect();
    let start = start.to_lowercase();
    start.starts_with('<') || start.contains("<html")
}

/// The title of a web page; empty when it only repeats the status.
fn title(page: &str) -> String {
    let low = page.to_ascii_lowercase();
    let Some(from) = low.find("<title>").map(|i| i + 7) else {
        return String::new();
    };
    let Some(len) = low[from..].find("</title>") else {
        return String::new();
    };
    let t = page[from..from + len]
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&amp;", "&");
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let status = t.chars().any(|c| c.is_ascii_digit());
    if status {
        String::new()
    } else {
        t
    }
}

/// The host as the user typed it, with a port of its own.
fn place(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.into(),
    }
}

fn on_cloud(url: &reqwest::Url) -> bool {
    url.host_str()
        .is_some_and(|h| h.ends_with(".atlassian.net") || h.ends_with(".atlassian.com"))
}

impl Refused {
    /// An answer with an error status.
    pub fn answer(
        server: &'static str,
        url: &reqwest::Url,
        status: StatusCode,
        captcha: bool,
        text: String,
    ) -> Self {
        let page = is_page(&text);
        let kind = match status.as_u16() {
            401 => Kind::Token,
            403 if captcha => Kind::Captcha,
            403 => Kind::Access,
            404 => Kind::Missing,
            429 => Kind::Limited,
            502..=504 => Kind::Down,
            // only for an answer that should have been data
            200..=299 => Kind::Page,
            _ => Kind::Refused,
        };
        let mut said = said(&text);
        let detail = match said.is_empty() {
            true => format!("{} answered {status}", url.path()),
            false => format!("{} answered {status}: {said}", url.path()),
        };
        // the title of an error page says no more than the message
        if page {
            said.clear();
        }
        Self {
            kind,
            status: Some(status),
            text,
            said,
            server,
            host: place(url),
            cloud: on_cloud(url),
            detail,
        }
    }

    /// No answer arrived.
    pub fn lost(server: &'static str, e: &reqwest::Error) -> Self {
        let mut detail = e.to_string();
        let mut cause = std::error::Error::source(e);
        while let Some(c) = cause {
            detail = format!("{detail}: {c}");
            cause = c.source();
        }
        let has = |words: &[&str]| words.iter().any(|w| detail.contains(w));
        let kind = if has(&["certificate", "UnknownIssuer", "CertExpired"]) {
            Kind::Certificate
        } else if has(&["dns error", "failed to lookup"]) {
            Kind::NoHost
        } else if e.is_timeout() {
            Kind::Slow
        } else if e.is_connect() || e.is_builder() {
            Kind::NoAnswer
        } else {
            Kind::Broken
        };
        Self {
            kind,
            status: None,
            text: String::new(),
            said: String::new(),
            server,
            host: e.url().map(place).unwrap_or_default(),
            cloud: e.url().is_some_and(on_cloud),
            detail,
        }
    }

    /// It concerns the connection, not only this one request.
    pub fn general(&self) -> bool {
        !matches!(self.kind, Kind::Access | Kind::Missing | Kind::Refused)
    }

    /// The fields it complains about: their ids, and what it says in words (names them, maybe).
    pub fn about_fields(&self) -> (Vec<String>, String) {
        let v: Value = match self.status {
            Some(StatusCode::BAD_REQUEST) => serde_json::from_str(&self.text).unwrap_or_default(),
            _ => Value::Null,
        };
        let ids = v["errors"].as_object().into_iter().flatten();
        let ids = ids.map(|(id, _)| id.clone()).collect();
        let said = v["errorMessages"].as_array().into_iter().flatten();
        let said = said.filter_map(Value::as_str).collect::<Vec<_>>();
        (ids, said.join(" "))
    }

    /// `testing`: for a connection test, where the address and the token are being entered.
    fn say(&self, testing: bool) -> String {
        let (s, host) = (self.server, &self.host);
        // "(400): why" or "(400)."
        let why = |code: StatusCode| match self.said.as_str() {
            "" => format!("({}).", code.as_u16()),
            t if t.ends_with(['.', '!', '?', '…']) => format!("({}): {t}", code.as_u16()),
            t => format!("({}): {t}.", code.as_u16()),
        };
        let status = self.status.unwrap_or_default();
        match self.kind {
            Kind::Token if self.cloud && testing => format!("{s} did not accept the email and API token (401). Check both, and that the token has not expired."),
            Kind::Token if self.cloud => format!("{s} did not accept the email and API token (401). The token may have expired: check both in Settings → {s}."),
            Kind::Token if testing => format!("{s} did not accept the access token (401). Check that it was copied completely and has not expired."),
            Kind::Token => format!("{s} did not accept the access token (401). It may have expired: enter a new one in Settings → {s}."),
            Kind::Captcha => format!("{s} asks for a CAPTCHA after failed sign-ins (403). Sign in to {s} once in the browser, then try again."),
            Kind::Page if !self.said.is_empty() => format!("{s} answered with a message instead of data: {}", self.said),
            Kind::Page if testing => format!("This address answers with a web page instead of data from {s}. Enter the start address of {s}. If it is correct, a sign-in page may be in between: ask your administrator whether {s} can be read with an access token."),
            Kind::Page => format!("{s} answered with a web page instead of data, usually a sign-in page. Check the address in Settings → {s}, and whether your network requires a sign-in."),
            Kind::Access => format!("{s} did not allow this {} The owner of the token may lack the permission.", why(status)),
            Kind::Missing if testing => format!("{s} was not found at this address (404). Enter the start address of {s}, without the name of a page."),
            Kind::Missing if self.said.is_empty() && is_page(&self.text) => format!("{s} did not find this (404). Check the address in Settings → {s}."),
            Kind::Missing => format!("{s} did not find this {}", why(status)),
            Kind::Limited if testing => format!("{s} is limiting requests right now (429). Try again in a few minutes."),
            Kind::Limited => format!("{s} is limiting requests right now (429). Several retries were made: try again in a few minutes."),
            Kind::Down => format!("{s} is not available right now ({}). Try again in a few minutes.", status.as_u16()),
            Kind::Refused if status.is_server_error() => format!("{s} reported an internal error {}", why(status)),
            Kind::Refused => format!("{s} did not accept the request {}", why(status)),
            Kind::NoHost if testing => format!("The address {host} was not found. Check the address, and your network or VPN connection."),
            Kind::NoHost => format!("The address {host} was not found. Check your network or VPN connection, and the address in Settings → {s}."),
            Kind::NoAnswer if testing => format!("{s} could not be reached at {host}. Check the address, and your network or VPN connection."),
            Kind::NoAnswer => format!("{s} could not be reached at {host}. Check your network or VPN connection, and the address in Settings → {s}."),
            Kind::Slow => format!("{s} did not answer in time. Try again, and check your network or VPN connection if it happens again."),
            Kind::Certificate => format!("This computer does not trust the certificate of {host}. Ask your IT department to install the company's certificate on this computer."),
            Kind::Broken => format!("The connection to {s} was interrupted. Try again."),
        }
    }

    /// For a connection test: what to do, then the technical line for an administrator.
    pub fn for_test(&self) -> String {
        format!("{}\n\nDetails: {}", self.say(true), self.detail)
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.say(false))
    }
}
impl std::error::Error for Refused {}

/// The failed answer behind an error.
pub fn of(e: &Error) -> Option<&Refused> {
    e.chain().find_map(|c| c.downcast_ref::<Refused>())
}

/// The error for the user. When the connection itself is the problem, which request noticed it
/// ("reading Jira's fields") is left out; what it left behind stays.
pub fn text(e: &Error) -> String {
    if !of(e).is_some_and(Refused::general) {
        return format!("{e:#}");
    }
    let doing = |p: &String| {
        ["reading ", "asking ", "finding ", "looking "]
            .iter()
            .any(|w| p.starts_with(w))
            || p.ends_with(" search failed")
    };
    let parts = e.chain().map(ToString::to_string).filter(|p| !doing(p));
    parts.collect::<Vec<_>>().join(": ")
}

/// `rb.send_via(&gate).await.reached("Jira")?`: an answer, or why there is none.
pub trait Reached {
    fn reached(self, server: &'static str) -> Result<Response>;
}
impl Reached for reqwest::Result<Response> {
    fn reached(self, server: &'static str) -> Result<Response> {
        self.map_err(|e| Refused::lost(server, &e).into())
    }
}

/// Xray Server: "The search did not return any execution results or you do not have permissions
/// to view them."
const NOTHING_FOUND: &str = "The search did not return any";

/// The JSON of an answer (Null when empty), or why there is none.
pub async fn json_of(server: &'static str, resp: Response) -> Result<Value> {
    let (status, url) = (resp.status(), resp.url().clone());
    let captcha = resp
        .headers()
        .get("x-authentication-denied-reason")
        .is_some_and(|v| v.as_bytes().starts_with(b"CAPTCHA"));
    let text = resp.text().await.map_err(|e| Refused::lost(server, &e))?;
    if status.is_success() {
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        if let Ok(v) = serde_json::from_str(&text) {
            return Ok(v);
        }
        // Xray says so in words where a list ends, or where it has nothing
        if text.trim_start().starts_with(NOTHING_FOUND) {
            return Ok(Value::Null);
        }
    }
    let r = Refused::answer(server, &url, status, captcha, text);
    let start: String = r.text.chars().take(500).collect();
    tracing::warn!("{server}: {} answered {status}: {start}", url.path());
    Err(r.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    fn answer(status: u16, text: &str) -> Refused {
        let url = "https://jira.example.com/rest/api/2/field".parse().unwrap();
        let status = StatusCode::from_u16(status).unwrap();
        Refused::answer("Jira", &url, status, false, text.into())
    }
    const PAGE: &str = "<!DOCTYPE html>\n<html><head><title>Unauthorized (401)</title></head><body>long</body></html>";

    #[test]
    fn neither_json_nor_a_page_is_shown() {
        for status in [400, 401, 403, 404, 409, 429, 500, 502, 503, 200] {
            for text in [
                PAGE,
                r#"{"errorMessages":[],"errors":{}}"#,
                r#"{"errorMessages":["No."],"errors":{"summary":"Too long."}}"#,
                "",
            ] {
                let r = answer(status, text);
                for t in [r.to_string(), r.for_test()] {
                    assert!(!t.contains(['{', '<', '[']), "{status} {text}: {t}");
                    assert!(t.contains("Jira"), "{t}");
                    assert!(!t.contains("..") && !t.contains(": ."), "{t}");
                }
            }
        }
    }

    #[test]
    fn what_jira_said_stays() {
        let r = answer(
            400,
            r#"{"errorMessages":["No such project"],"errors":{"summary":"Too long."}}"#,
        );
        assert_eq!(
            r.to_string(),
            "Jira did not accept the request (400): No such project; Too long."
        );
        let two = r#"{"errors":{"a":"A is required.","b":"B is required."}}"#;
        assert_eq!(said(two), "A is required. B is required.");
        // Xray, and an answer that is only text
        assert_eq!(
            said(r#"{"error":"Issue is not a Test"}"#),
            "Issue is not a Test"
        );
        assert_eq!(said("not\n allowed"), "not allowed");
        assert!(said(&"x".repeat(5000)).chars().count() < LONGEST + 20);
        assert_eq!(
            said("<html><title>Dead link &amp; more</title>"),
            "Dead link & more"
        );
    }

    #[test]
    fn the_request_is_named_only_when_it_matters() {
        let e = |status| Error::from(answer(status, "")).context("reading Jira's fields");
        assert!(text(&e(401)).starts_with("Jira did not accept the access token (401)."));
        assert_eq!(
            text(&e(404)),
            "reading Jira's fields: Jira did not find this (404)."
        );
        // what is left behind is said in any case
        let half: Result<()> = Err(answer(503, PAGE).into());
        let half = half.context("the new link was added, the old one is still there");
        assert_eq!(
            text(&half.unwrap_err()),
            "the new link was added, the old one is still there: Jira is not available right now (503). Try again in a few minutes."
        );
        assert_eq!(
            text(&anyhow::anyhow!("SHOP-401 was not found in Jira")),
            "SHOP-401 was not found in Jira"
        );
    }
}
