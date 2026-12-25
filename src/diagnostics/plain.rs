//! Texts for a report that leaves the company: only words of the app itself stay. Names, keys,
//! addresses and whatever else comes from Jira, a document or the AI is replaced by "…".
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

/// Texts of the app: every word in them may be in a report.
const OWN: [&str; 2] = [
    include_str!("../../static/index.html"),
    include_str!("../../static/i18n/tr.js"),
];

/// Words of servers and libraries when something goes wrong.
const TECHNICAL: &str = "
    abort aborted bounds len slice overflowed divide accept accepted acknowledged address allowed array authenticate authentication
    authorization backend bad blocking body boolean broken buffer builder byte bytes canceled captcha cause
    certificate chain channel char chars chunk chunked client closed closing column completions compressed
    conflict connect connected connecting connection constraint content context cookie cors corrupt
    credentials database deadline decode decoding decompress denied deserialize directory disk disconnected dns domain
    duplicate element embeddings empty encode encoding endpoint eof error errors exceeded exceeds exist
    expected expired failed failure fatal file finish_reason forbidden format found frame gateway gone
    handshake header headers host hyper identifier incomplete incorrect index input insufficient integer
    internal invalid io issuer json key kind length limit limited line local locked lookup malformed map match
    max_completion_tokens max_tokens memory message messages method mismatch missing model network not null
    number object offline operation os out output overflow overloaded param parameter parse parser parsing
    path payload peer permission pipe port premature prompt property protocol provided proxy quota range rate
    reasoning_effort receive received redirect refused reject rejected remote request requests reqwest
    required reset resolve resource response response_format retry revoked role root rustls schema self send
    sending sequence server service signature signed size socket sql sqlite status stop stream string
    supported syntax system table temperature temporarily temporary terminated thinking throttled timed
    timeout tls token tokens tool tools total truncated trust type unable unauthorized unavailable unexpected
    unique unknown unprocessable unreachable unrecognized unsupported untrusted upstream url usage user utf
    simpler weaker broke halves entries level levels nearest accepted trying allowed_openai_params stream_options said low medium high
    valid value variant version violated wait window write written zero
    customfield issuetype issuelinks fixversions reporter assignee components screen appropriate
    execution executions raven jql xray testexec testrun testruns teststep teststeps testplan rest api
    jira https http get post put delete patch panicked unwrap called option none some result ok err
    ";

/// Words in capitals that say nothing about a project.
const CAPITALS: &[&str] = &[
    "AI", "API", "BOM", "CSRF", "CSV", "DNS", "EOF", "GET", "HTML", "HTTP", "HTTPS", "ID", "JQL",
    "JSON", "NCR", "NCRS", "OK", "PAT", "PDF", "POST", "PUT", "DELETE", "SQL", "SSL", "TLS", "TCP",
    "URL", "UTF", "XML", "CAPTCHA", "I", "A", "VPN", "OS", "UI", "OAUTH",
];

static WORDS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let mut all = HashSet::new();
    for text in OWN.iter().copied().chain([TECHNICAL]) {
        for w in text.split(|c: char| !c.is_alphabetic() && c != '_') {
            all.insert(w.to_lowercase());
            all.extend(w.split('_').map(str::to_lowercase));
        }
    }
    all
});

/// What is replaced as a whole, in this order.
static WHOLE: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let all = [
        (r"[A-Za-z][A-Za-z0-9+.-]*://[^\s\x22'<>)\]]+", "(address)"),
        (r"[\w.+-]+@[\w-]+(\.[\w-]+)+", "(email)"),
        (r"\b\d{1,3}(\.\d{1,3}){3}(:\d+)?\b", "(address)"),
        (r"[A-Za-z]:\\[^\s\x22']+|\\\\[^\s\x22']+", "(path)"),
        (r"\b[A-Z][A-Z0-9_]*-\d+\b", "(issue)"),
        // what is in quotes was put there as it is
        (r#""[^"\n]*""#, "\"…\""),
        (r"“[^”\n]*”", "“…”"),
        (r"«[^»\n]*»", "«…»"),
        (r"‘[^’\n]*’", "‘…’"),
        (r"`[^`\n]*`", "`…`"),
        // a.b.c is a server
        (r"\b[\w-]+(\.[\w-]+)*\.[A-Za-z]{2,}(:\d+)?\b", "(address)"),
    ];
    let of = |(re, to)| (Regex::new(re).expect("a pattern of its own"), to);
    all.into_iter().map(of).collect()
});

static SINGLE_QUOTES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[\s(:=\[])'[^'\n]*'").expect("a pattern of its own"));
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}_]+").expect("a pattern of its own"));
static HIDDEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"…([\s,;/&+-]*…)+").expect("a pattern of its own"));
/// 12s, 1.5h: a time; customfield_10070: a field by its number, which says nothing
static MEASURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d+(ms|s|m|h|k|d|kb|mb|gb)|customfield_\d+|v\d|utf8|sha256|int4|http2)$")
        .expect("a pattern of its own")
});

fn is_own(w: &str) -> bool {
    if w.chars().all(|c| c.is_ascii_digit()) {
        // longer ones may be somebody's number
        return w.len() <= 7;
    }
    if w.chars().any(|c| c.is_numeric()) {
        return MEASURE.is_match(&w.to_lowercase());
    }
    let letters = w.chars().filter(|c| c.is_alphabetic());
    if letters.clone().count() > 1 && letters.clone().all(char::is_uppercase) {
        return CAPITALS.contains(&w);
    }
    let low = w.to_lowercase();
    WORDS.contains(&low) || (low.contains('_') && low.split('_').all(|p| WORDS.contains(p)))
}

/// The names of the user's projects. They can be ordinary words.
#[derive(Clone, Debug, Default)]
pub struct Names(Option<Regex>);

impl Names {
    pub fn of(names: &[String]) -> Self {
        let long = names
            .iter()
            .map(|n| n.trim())
            .filter(|n| n.chars().count() > 1);
        let mut all: Vec<&str> = long.collect();
        // the longest first: "Map Viewer" before "Map"
        all.sort_unstable_by_key(|n| (std::cmp::Reverse(n.len()), *n));
        all.dedup();
        let any: Vec<String> = all.iter().map(|n| regex::escape(n)).collect();
        let re = format!(r"(?i)(^|[^\p{{L}}\p{{N}}])(?:{})", any.join("|"));
        Self((!any.is_empty()).then(|| Regex::new(&re).ok()).flatten())
    }
}

/// A text without anything that is not the app's own.
pub fn plain(text: &str, names: &Names) -> String {
    let mut out = text.to_string();
    for (re, to) in WHOLE.iter() {
        out = re.replace_all(&out, *to).into_owned();
    }
    if let Some(re) = &names.0 {
        out = re.replace_all(&out, "${1}…").into_owned();
    }
    out = SINGLE_QUOTES.replace_all(&out, "${1}'…'").into_owned();
    // the replacements themselves stay
    let own = |w: &str| ["address", "email", "path", "issue"].contains(&w) || is_own(w);
    out = WORD
        .replace_all(&out, |c: &regex::Captures| match own(&c[0]) {
            true => c[0].to_string(),
            false => "…".to_string(),
        })
        .into_owned();
    HIDDEN.replace_all(&out, "…").into_owned()
}

/// The form of an answer of the AI without its texts: `{"items": [{"n": 1, "verdict": "…"}]}`.
pub fn form(answer: &str, most: usize) -> String {
    static PARTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?x) (?P<s>"(?:[^"\\]|\\.)*"?) (?P<c>\s*:)? | (?P<w>[\p{L}_][\p{L}\p{N}_-]*) | (?P<n>-?\d[\d.]*)"#)
            .expect("a pattern of its own")
    });
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^\"[a-z][a-z_]{0,29}\"$").expect("a pattern of its own"));
    let kept = ["true", "false", "null", "json", "think", "thinking", "xml"];
    let out = PARTS.replace_all(answer, |c: &regex::Captures| {
        if let Some(s) = c.name("s") {
            let s = s.as_str();
            let colon = c.name("c").map_or("", |c| c.as_str());
            return match !colon.is_empty() && NAME.is_match(s) && is_own(s.trim_matches('"')) {
                true => format!("{s}{colon}"),
                false if s == "\"\"" => format!("\"\"{colon}"),
                false if s.len() > 1 && s.ends_with('"') => format!("\"…\"{colon}"),
                // it breaks off within a text
                false => "\"…".into(),
            };
        }
        match (c.name("w"), c.name("n")) {
            (Some(w), _) if kept.contains(&w.as_str()) => w.as_str().into(),
            (Some(_), _) => "…".into(),
            _ => "0".to_string(),
        }
    });
    let out = HIDDEN.replace_all(&out, "…");
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = out.chars().count();
    if n <= most {
        return out;
    }
    // how it ends tells as much as how it starts
    let start: String = out.chars().take(most * 2 / 3).collect();
    let end: String = out.chars().skip(n - most / 3).collect();
    format!("{start} [… {} characters …] {end}", n - most)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_of_the_app_stay() {
        let names = Names::of(&["Harbour".into(), "HRB".into(), "Map Viewer".into()]);
        let p = |t: &str| plain(t, &names);
        assert_eq!(
            p("HRB not read for the portfolio: Jira answered 403 Forbidden"),
            "… not read for the portfolio: Jira answered 403 Forbidden"
        );
        assert_eq!(
            p("Map Viewer was not compared: https://jira.acme.example/rest/api/2/x?jql=a timed out after 30s"),
            "… was not compared: (address) timed out after 30s"
        );
        assert_eq!(
            p("Field 'Zorblax Grade' cannot be set on HRB-12, customfield_10070 by zoe@acme.example"),
            "Field '…' cannot be set on (issue), customfield_10070 by (email)"
        );
        assert_eq!(
            p("could not open C:\\Users\\zoe\\a.db"),
            "could not open (path)"
        );
        // not in the list of names, and still not told
        let t = p("Zorblax Quuxifier 3000X does not answer at quux.acme.example:8443 or 10.1.2.3");
        assert_eq!(t, "… does not answer at (address) or (address)");
        assert!(!p("PROJECTX and \"the secret plan\" and Çağrıbey").contains("PROJECTX"));
        assert!(!p("PROJECTX and \"the secret plan\" and Çağrıbey").contains("plan"));
        assert!(!p("PROJECTX and \"the secret plan\" and Çağrıbey").contains("Çağrıbey"));
        // the user's own language of the page is one of the app's
        assert_eq!(p("Proje yok"), "Proje yok");
        assert_eq!(p("Jira's answer: 502"), "Jira's answer: 502");
        let t = "index out of bounds: the len is 0 but the index is 191";
        assert_eq!(p(t), t);
    }

    #[test]
    fn the_form_of_an_answer_has_no_texts() {
        let f = |t: &str| form(t, 300);
        assert_eq!(
            f(
                r#"Sure, here it is: ```json {"items": [{"n": 12, "verdict": "covered", "zorblax_area": "x"}], "ok": true}```"#
            ),
            r#"…: ```json {"items": [{"n": 0, "verdict": "…", "…": "…"}], "ok": true}```"#
        );
        assert_eq!(
            f(r#"{"by": [{"key": "MAP-1", "quote": "draws are"#),
            r#"{"by": [{"key": "…", "quote": "…"#
        );
        assert_eq!(
            f("<think>The user wants it</think> I cannot"),
            "<think>…</think> …"
        );
        assert_eq!(f(""), "");
        let long = format!("[{}]", vec!["{\"n\": 1}"; 200].join(", "));
        let short = f(&long);
        assert!(
            short.chars().count() < 360 && short.contains("characters …]"),
            "{short}"
        );
        assert!(short.ends_with("{\"n\": 0}]"));
    }
}
