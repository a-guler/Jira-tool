//! What leaves this computer for the AI. Every request, also to the embedding model, passes
//! through here: personal data, secrets and the words the user names are replaced before it is
//! sent, and put back into the answer, so a draft reads as if nothing had been hidden. Secrets
//! are not put back. What was sent is written down ([`SentLog`]).
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{Ai, Picture, Tier};
use crate::config::Settings;
use crate::embed::Embedder;
use crate::limits::{Meter, TokenUsage};
use crate::store::Store;
use crate::sync::Locked;

/// What can be masked, each with a switch of its own.
pub const MASK_KINDS: [&str; 4] = ["secrets", "emails", "ips", "numbers"];
/// What a word of the user's list stands for: its kind, and how the AI sees it.
pub const WORD_KINDS: [(&str, &str); 6] = [
    ("customer", "CUSTOMER"),
    ("project", "PROJECT"),
    ("system", "SYSTEM"),
    ("person", "PERSON"),
    ("document", "DOCUMENT"),
    ("other", "NAME"),
];
/// Words in the user's list.
pub const MAX_WORDS: usize = 500;

/// A word the user wants to hide. `#` stands for a digit, `*` for more letters or digits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaskWord {
    pub text: String,
    pub kind: String,
}

impl MaskWord {
    /// Why it cannot be used, if it cannot.
    pub fn wrong(&self) -> Option<&'static str> {
        let own = self.text.chars().filter(|c| c.is_alphanumeric()).count();
        let digits = self.text.chars().filter(|c| *c == '#').count();
        if own + digits < 2 {
            return Some("needs at least 2 letters or digits");
        }
        let known = WORD_KINDS.iter().any(|(k, _)| *k == self.kind);
        (!known).then_some("has an unknown kind")
    }
}

/// "Acme = customer; Atlas = project", as in the environment.
pub fn words_of(text: &str) -> Vec<MaskWord> {
    let one = |w: &str| {
        let (text, kind) = w.rsplit_once('=').unwrap_or((w, "other"));
        let kind = kind.trim().to_lowercase();
        MaskWord {
            text: text.trim().to_string(),
            kind,
        }
    };
    let all = text.split([';', '\n']).filter(|w| !w.trim().is_empty());
    all.map(one).filter(|w| w.wrong().is_none()).collect()
}

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("a valid pattern"));
    };
}
// on the same line only: "password\n=== Group 2" is a word at a line end, not a secret
pattern!(
    SECRET,
    r"(?i)\b(?:password|passwd|pwd|secret|token|api[_-]?key|şifre|parola)[ \t]*[:=][ \t]*([^\s=]\S*)"
);
pattern!(
    KEY,
    r"\b(?:eyJ[\w-]{10,}\.[\w-]{10,}\.[\w-]{10,}|sk-[A-Za-z0-9_-]{16,}|AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{20,}|glpat-[\w-]{16,})\b"
);
// "Password: at least 8 characters" describes a password, it is none
pattern!(
    SAYS_WHAT,
    r#"(?i)^["'(]?(at|min|minimum|max|maximum|must|shall|should|is|are|the|an?|not|no|required|optional|mandatory|field|text|string|en|az|fazla|asgari|azami|zorunlu|gerekli|boş|alan|metin|bir)\b"#
);
pattern!(EMAIL, r"[\w.+-]+@[\w-]+\.[\w.-]*\w");
pattern!(DOTTED, r"\d+(?:\.\d+)+");
pattern!(
    LONG_NUMBER,
    r"\d{13,19}|\d{4}[ -]\d{4}[ -]\d{4}[ -]\d{1,7}|\d{4}[ -]\d{6}[ -]\d{5}"
);
pattern!(
    IBAN,
    r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,4})?\b"
);
pattern!(CITIZEN, r"\d{11}");
pattern!(PHONE, r"\+\d{1,3}[ -]?\(?\d{2,4}\)?(?:[ -]?\d{2,4}){2,4}\b");
// what stands before a number that is the place of something in a document
pattern!(
    PLACE_BEFORE,
    r"(?i)(?:\b(?:section|sections|clause|clauses|paragraphs?|paras?|chapter|appendix|annex|table|figure|step|item|requirement|req|version|ver|v|rev|madde|bölüm|bölümü|kısım|tablo|şekil|ek|adım|gereksinim|sürüm|and|to|through|ve|ile|see|bkz)\.?|§|\()\s*[:#-]?\s*$"
);
pattern!(
    ADDRESS_BEFORE,
    r"(?i)(?:\b(?:ip|ipv4|ip[ -]?address|address|host|hostname|server|gateway|subnet|dns|ping|connect to|adres|adresi|sunucu|sunucusu)\b\s*(?:is|=|:|at)?|://|@)\s*$"
);

/// A place in a text that is hidden.
struct Hit {
    from: usize,
    to: usize,
    label: Label,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Label {
    /// Never put back
    Secret,
    Email,
    Ip,
    Number,
    /// The place in the user's list
    Word(usize),
}

/// A number like 5.3.1.1 is an address or the place of something in a document.
fn is_address(text: &str, from: usize, to: usize) -> bool {
    let parts: Vec<Option<u16>> = text[from..to].split('.').map(|p| p.parse().ok()).collect();
    let &[Some(a), Some(b), Some(c), Some(d)] = parts.as_slice() else {
        return false;
    };
    let all = [a, b, c, d];
    if all.iter().any(|p| *p > 255) {
        return false;
    }
    let line = text[..from].rfind('\n').map_or(0, |i| i + 1);
    let mut start = from.saturating_sub(40).max(line);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let before = &text[start..from];
    if ADDRESS_BEFORE.is_match(before) {
        return true;
    }
    // a port or a mask
    let mut after = text[to..].chars();
    let sign = after.next();
    let digit = after.next().is_some_and(|c| c.is_ascii_digit());
    if matches!(sign, Some(':' | '/')) && digit {
        return true;
    }
    if PLACE_BEFORE.is_match(before) {
        return false;
    }
    if all.iter().any(|p| *p >= 100) || b == 0 || c == 0 {
        return true;
    }
    // at the start of a line it is the number of a clause
    a == 10 && !text[line..from].trim().is_empty()
}

/// A card: what its kind starts with, and the last digit made from the others.
fn is_card(digits: &[u32]) -> bool {
    let start = digits.iter().take(4).fold(0, |n, d| n * 10 + d);
    if !matches!(start, 2221..=2720 | 3000..=6999 | 9792) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, d)| match i % 2 {
            1 if d * 2 > 9 => d * 2 - 9,
            1 => d * 2,
            _ => *d,
        })
        .sum();
    sum.is_multiple_of(10)
}

fn is_iban(t: &str) -> bool {
    let t: Vec<char> = t.chars().filter(|c| *c != ' ').collect();
    if !(15..=34).contains(&t.len()) {
        return false;
    }
    let rest = t[4..].iter().chain(&t[..4]).try_fold(0u32, |r, c| {
        let v = c.to_digit(36)?;
        Some(if v > 9 { r * 100 + v } else { r * 10 + v } % 97)
    });
    rest == Some(1)
}

/// The number of a Turkish identity card: its last two digits are made from the others.
fn is_citizen(d: &[u32]) -> bool {
    let odd: u32 = d.iter().take(9).step_by(2).sum();
    let even: u32 = d.iter().skip(1).take(7).step_by(2).sum();
    d.len() == 11
        && d[0] != 0
        && (odd * 7 + 1000 - even) % 10 == d[9]
        && d[..10].iter().sum::<u32>() % 10 == d[10]
}

fn digits(t: &str) -> Vec<u32> {
    t.chars().filter_map(|c| c.to_digit(10)).collect()
}

/// The character before and after a place.
fn around(text: &str, from: usize, to: usize) -> (Option<char>, Option<char>) {
    (text[..from].chars().next_back(), text[to..].chars().next())
}

/// Which words and kinds are hidden, ready to use.
#[derive(Default)]
pub struct Masks {
    kinds: HashSet<&'static str>,
    /// The longest first: "Acme Defence" before "Acme"
    words: Vec<Word>,
}

struct Word {
    re: Regex,
    /// As in the list; None when it stands for several
    text: Option<String>,
    label: &'static str,
    /// Its number among the words of its kind
    n: usize,
    /// A short word is hidden only when nothing follows it
    whole: bool,
}

impl Masks {
    pub fn new(kinds: &[String], words: &[MaskWord]) -> Self {
        let on = |k: &&str| kinds.iter().any(|x| x == *k);
        let kinds = MASK_KINDS.into_iter().filter(|k| on(k)).collect();
        let mut count: HashMap<&str, usize> = HashMap::new();
        let mut all: Vec<(usize, Word)> = words
            .iter()
            .filter(|w| w.wrong().is_none())
            .filter_map(|w| {
                let label = WORD_KINDS.iter().find(|(k, _)| *k == w.kind)?.1;
                let n = count.entry(label).or_default();
                *n += 1;
                let text = w.text.trim();
                Some((
                    text.chars().count(),
                    Word {
                        re: Regex::new(&word_pattern(text)).ok()?,
                        text: (!text.contains(['#', '*'])).then(|| one_line(text)),
                        label,
                        n: *n,
                        whole: text.chars().count() < 4 || text.contains(['#', '*']),
                    },
                ))
            })
            .collect();
        all.sort_by_key(|(len, _)| std::cmp::Reverse(*len));
        Self {
            kinds,
            words: all.into_iter().map(|w| w.1).collect(),
        }
    }

    pub fn of(s: &Settings) -> Self {
        match s.redact_pii {
            true => Self::new(&s.mask_kinds, &s.mask_words),
            false => Self::default(),
        }
    }

    fn nothing(&self) -> bool {
        self.kinds.is_empty() && self.words.is_empty()
    }

    /// Every place of a text to hide, in order and without overlaps.
    fn hits(&self, text: &str) -> Vec<Hit> {
        let mut all: Vec<Hit> = vec![];
        let on = |k: &str| self.kinds.contains(k);
        let mut add = |from: usize, to: usize, label: Label| {
            // the first kind that finds a place has it
            if !all.iter().any(|h| from < h.to && to > h.from) {
                all.push(Hit { from, to, label });
            }
        };
        if on("secrets") {
            for c in SECRET.captures_iter(text) {
                let m = c.get(1).expect("the value");
                if !SAYS_WHAT.is_match(m.as_str()) {
                    add(m.start(), m.end(), Label::Secret);
                }
            }
            for m in KEY.find_iter(text) {
                add(m.start(), m.end(), Label::Secret);
            }
        }
        if on("emails") {
            for m in EMAIL.find_iter(text) {
                add(m.start(), m.end(), Label::Email);
            }
        }
        for (i, w) in self.words.iter().enumerate() {
            for m in w.re.find_iter(text) {
                let (before, after) = around(text, m.start(), m.end());
                let free = !before.is_some_and(char::is_alphanumeric);
                let ends = !after.is_some_and(char::is_alphanumeric);
                if free && (ends || !w.whole) {
                    add(m.start(), m.end(), Label::Word(i));
                }
            }
        }
        if on("ips") {
            for m in DOTTED.find_iter(text) {
                let (before, _) = around(text, m.start(), m.end());
                let free = !before.is_some_and(|c| c.is_alphanumeric() || c == '.' || c == '-');
                if free && is_address(text, m.start(), m.end()) {
                    add(m.start(), m.end(), Label::Ip);
                }
            }
        }
        if on("numbers") {
            for m in IBAN.find_iter(text).filter(|m| is_iban(m.as_str())) {
                add(m.start(), m.end(), Label::Number);
            }
            for m in PHONE.find_iter(text) {
                if digits(m.as_str()).len() >= 9 {
                    add(m.start(), m.end(), Label::Number);
                }
            }
            // a longer number is a code of something else, and so are digits in a word
            let alone = |from: usize, to: usize| {
                let (before, after) = around(text, from, to);
                let joined = |c: Option<char>| {
                    c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '-')
                };
                let goes_on = |t: &str| {
                    let mut c = t.chars();
                    c.next() == Some(' ') && c.next().is_some_and(|c| c.is_ascii_digit())
                };
                let led = {
                    let mut c = text[..from].chars().rev();
                    c.next() == Some(' ') && c.next().is_some_and(|c| c.is_ascii_digit())
                };
                let point = |c: Option<char>| c == Some('.');
                let end = !joined(after) || (point(after) && !goes_on(&text[to..]));
                !joined(before) && end && !led && !goes_on(&text[to..])
            };
            for m in LONG_NUMBER.find_iter(text) {
                let plain = m.as_str().chars().all(|c| c.is_ascii_digit());
                // several numbers next to each other in a table look like groups of one
                if alone(m.start(), m.end()) && (plain || is_card(&digits(m.as_str()))) {
                    add(m.start(), m.end(), Label::Number);
                }
            }
            for m in CITIZEN.find_iter(text) {
                if alone(m.start(), m.end()) && is_citizen(&digits(m.as_str())) {
                    add(m.start(), m.end(), Label::Number);
                }
            }
        }
        all.sort_by_key(|h| h.from);
        all
    }

    /// For one question and its answer.
    pub fn session(&self) -> Session<'_> {
        Session {
            masks: self,
            names: HashMap::new(),
            back: HashMap::new(),
            taken: HashSet::new(),
            next: HashMap::new(),
            counts: BTreeMap::new(),
        }
    }

    /// Hidden for good, the same word always in the same way: for texts that are only compared.
    pub fn plain(&self, text: &str) -> String {
        if self.nothing() {
            return text.to_string();
        }
        replace(text, &self.hits(text), |h| match h.label {
            Label::Secret => "[HIDDEN]".into(),
            Label::Email => "[EMAIL]".into(),
            Label::Ip => "[IP]".into(),
            Label::Number => "[NUMBER]".into(),
            Label::Word(i) => format!("[{}_{}]", self.words[i].label, self.words[i].n),
        })
    }
}

/// Matches a word however it is written: capital letters, Turkish i, several spaces.
fn word_pattern(text: &str) -> String {
    let mut out = String::from("(?i)");
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if std::mem::take(&mut space) {
            out.push_str(r"\s+");
        }
        match c {
            '#' => out.push_str(r"\d"),
            '*' => out.push_str(r"[\p{L}\p{N}_-]*"),
            'i' | 'I' | 'ı' | 'İ' => out.push_str("(?:[iIıİ]\u{307}?)"),
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out
}

fn replace(text: &str, hits: &[Hit], mut with: impl FnMut(&Hit) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for h in hits {
        out.push_str(&text[at..h.from]);
        out.push_str(&with(h));
        at = h.to;
    }
    out.push_str(&text[at..]);
    out
}

// how a hidden text can come back: [EMAIL_1], also without its brackets or in small letters
pattern!(
    HIDDEN_NAME,
    r"(?i)\[?\s?\b(EMAIL|IP|NUMBER|CUSTOMER|PROJECT|SYSTEM|PERSON|DOCUMENT|NAME)[_ -]?(\d+)([a-z]?)\b\s?\]?"
);

/// What is hidden in one question.
pub struct Session<'a> {
    masks: &'a Masks,
    names: HashMap<(Label, String), String>,
    /// EMAIL_1 → bob@example.com
    back: HashMap<String, String>,
    /// Names like these that the texts have anyway
    taken: HashSet<String>,
    next: HashMap<&'static str, usize>,
    counts: BTreeMap<&'static str, usize>,
}

impl Session<'_> {
    pub fn mask(&mut self, text: &str) -> String {
        if self.masks.nothing() {
            return text.to_string();
        }
        for c in HIDDEN_NAME.captures_iter(text) {
            self.taken.insert(core(&c));
        }
        let hits = self.masks.hits(text);
        replace(text, &hits, |h| self.name(h.label, &text[h.from..h.to]))
    }

    fn name(&mut self, label: Label, text: &str) -> String {
        let (kind, name, n) = match label {
            Label::Secret => {
                *self.counts.entry("secrets").or_default() += 1;
                return "[HIDDEN]".into();
            }
            Label::Email => ("emails", "EMAIL", 0),
            Label::Ip => ("ips", "IP", 0),
            Label::Number => ("numbers", "NUMBER", 0),
            Label::Word(i) => ("words", self.masks.words[i].label, self.masks.words[i].n),
        };
        *self.counts.entry(kind).or_default() += 1;
        if let Some(n) = self.names.get(&(label, text.to_string())) {
            return n.clone();
        }
        let listed = match label {
            Label::Word(i) => self.masks.words[i].text.clone(),
            _ => None,
        };
        if let Some(l) = listed {
            // the plain name is the word as it is in the list, also when a text writes it differently
            let c = format!("{name}_{n}");
            if !self.taken.contains(&c) {
                self.back.entry(c.clone()).or_insert_with(|| l.clone());
                if one_line(text) == l {
                    return format!("[{c}]");
                }
            }
        }
        let found = if n > 0 {
            // another way to write the same word: CUSTOMER_1b
            let ways = std::iter::once(String::new()).chain(('b'..='z').map(String::from));
            let mut ways = ways.map(|w| format!("{name}_{n}{w}"));
            ways.find(|c| !self.back.contains_key(c) && !self.taken.contains(c))
        } else {
            None
        };
        let core = found.unwrap_or_else(|| loop {
            let next = self.next.entry(name).or_default();
            *next += 1;
            // apart from the words of the list
            let n = if n > 0 { *next + 1000 } else { *next };
            let c = format!("{name}_{n}");
            if !self.back.contains_key(&c) && !self.taken.contains(&c) {
                break c;
            }
        });
        self.back.insert(core.clone(), text.to_string());
        let shown = format!("[{core}]");
        self.names.insert((label, text.to_string()), shown.clone());
        shown
    }

    /// Put back what was hidden into an answer.
    pub fn restore(&self, answer: &str) -> String {
        if self.back.is_empty() {
            return answer.to_string();
        }
        let json = answer.contains('{');
        let put = |c: &regex::Captures| match self.back.get(&core(c)) {
            Some(t) if json => {
                let quoted = json!(t).to_string();
                spaced(&c[0], &quoted[1..quoted.len() - 1])
            }
            Some(t) => spaced(&c[0], t),
            None => c[0].to_string(),
        };
        HIDDEN_NAME.replace_all(answer, put).into_owned()
    }

    /// How often something of each kind was hidden.
    pub fn counts(&self) -> &BTreeMap<&'static str, usize> {
        &self.counts
    }

    fn anything_to_restore(&self) -> bool {
        !self.back.is_empty()
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The spaces around a hidden name stay when it had no brackets there.
fn spaced(found: &str, text: &str) -> String {
    let left = found.starts_with(char::is_whitespace);
    let right = found.ends_with(char::is_whitespace);
    format!(
        "{}{text}{}",
        if left { " " } else { "" },
        if right { " " } else { "" }
    )
}

fn core(c: &regex::Captures) -> String {
    format!("{}_{}{}", c[1].to_uppercase(), &c[2], c[3].to_lowercase())
}

/// Hide what is to be hidden in a text and nothing more, as the default settings do.
pub fn redact(text: &str) -> String {
    static ALL: LazyLock<Masks> = LazyLock::new(|| Masks::new(&MASK_KINDS.map(String::from), &[]));
    ALL.plain(text)
}

/// What the AI would get instead of a text, for the page.
pub fn preview(s: &Settings, text: &str) -> Value {
    let masks = Masks::of(s);
    let mut session = masks.session();
    let masked = session.mask(text);
    json!({ "masked": masked, "counts": session.counts() })
}

/// What a request is for, when the feature that asks says so.
#[derive(Clone, Debug, Default)]
pub struct About {
    pub project: String,
    /// The document and its parts
    pub source: String,
}

tokio::task_local! {
    static ABOUT: About;
}

/// Everything `work` asks the AI is written down as being about this.
pub async fn about<F: std::future::Future>(what: About, work: F) -> F::Output {
    ABOUT.scope(what, work).await
}

/// What the work going on is about, to pass on to work that is started from it.
pub fn now_about() -> About {
    ABOUT.try_with(Clone::clone).unwrap_or_default()
}

/// The project in an address: /api/projects/KEY/…
pub fn project_in(path: &str) -> String {
    let rest = path.strip_prefix("/api/projects/").unwrap_or_default();
    let key = rest.split('/').next().unwrap_or_default();
    let is_key = key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if is_key { key } else { "" }.to_string()
}

/// A request as it is written down.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Sent {
    pub id: i64,
    pub at: String,
    /// Which feature asked
    pub purpose: String,
    pub project: String,
    pub source: String,
    pub server: String,
    pub model: String,
    pub characters: u64,
    pub pictures: u64,
    pub masked: BTreeMap<String, usize>,
}

/// The requests of late, the last ones with their text (in memory only).
#[derive(Default)]
pub struct SentLog {
    store: Option<Arc<Store>>,
    texts: Mutex<VecDeque<(i64, String)>>,
}

const KEEP_TEXTS: usize = 50;
const LONGEST_TEXT: usize = 200_000;

impl SentLog {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store: Some(store),
            texts: Default::default(),
        }
    }

    fn note(&self, mut sent: Sent, text: impl FnOnce() -> String) {
        let Some(store) = &self.store else { return };
        let about = ABOUT.try_with(Clone::clone).unwrap_or_default();
        (sent.project, sent.source) = (about.project, about.source);
        sent.at = crate::dates::stamp_exact();
        match store.note_sent(&sent) {
            Ok(id) => {
                let mut texts = self.texts.locked();
                texts.push_front((id, text().chars().take(LONGEST_TEXT).collect()));
                texts.truncate(KEEP_TEXTS);
            }
            Err(e) => tracing::warn!("a request to the AI was not written down: {e:#}"),
        }
    }

    /// The text of a request, while it is remembered.
    pub fn text(&self, id: i64) -> Option<String> {
        let texts = self.texts.locked();
        texts.iter().find(|t| t.0 == id).map(|t| t.1.clone())
    }

    /// The requests whose text is remembered.
    pub fn with_text(&self) -> HashSet<i64> {
        self.texts.locked().iter().map(|t| t.0).collect()
    }
}

/// The host of an address: all that is written down of it.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host.rsplit('@').next().unwrap_or_default().to_string()
}

/// Which feature asks, from the form of the answer it wants.
fn purpose(system: &str) -> String {
    let schema = system.rsplit_once("JSON schema:\n").map(|x| x.1);
    let schema = schema.and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());
    let title = schema.as_ref().and_then(|s| s["title"].as_str());
    let name = match title.unwrap_or_default() {
        "ProjectBrief" => "Project brief",
        "GapAnalysis" => "Story analysis",
        "FieldReview" => "Field review",
        "BugDraft" => "Bug or NCR draft",
        "EpicAnswer" | "EpicGaps" => "Epics",
        "RevisedTest" | "RevisedStory" | "RevisedReport" => "Feedback on a draft",
        "Script" => "Test automation",
        "Lessons" => "Learning from rejected drafts",
        "Questions" => "Questions about the project",
        "Readiness" => "Story readiness",
        "CategoryGaps" | "Naming" | "Split" => "Missing stories",
        "StoryDraft" => "Story draft",
        "Grouping" => "Test sets",
        "Verdicts" => "NCR verification",
        "SpecVerdicts" => "Specification check",
        "StoryPlan" => "Stories from a specification",
        "StoryTexts" => "Story drafts",
        "TestDesign" => "Test design",
        "Journeys" => "End-to-end tests",
        "Pong" | "TryOut" | "SeenPicture" => "Connection test",
        "" => "Other",
        t => return words(t),
    };
    name.to_string()
}

/// "BugAnswer" → "Bug answer"
fn words(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Hides what is to be hidden from the AI behind it, and writes down what is sent.
pub struct Private {
    inner: Arc<dyn Ai>,
    masks: Masks,
    server: String,
    log: Arc<SentLog>,
}

impl Private {
    pub fn new(inner: Arc<dyn Ai>, s: &Settings, log: Arc<SentLog>) -> Self {
        Self {
            inner,
            masks: Masks::of(s),
            server: match s.demo_mode {
                true => "demo".into(),
                false => host_of(&s.ai_base_url),
            },
            log,
        }
    }
}

/// Told to the model when something was hidden.
const KEEP_NAMES: &str =
    "\n\nNames in square brackets such as [CUSTOMER_1] or [EMAIL_1] stand for \
texts that were hidden. Use them exactly as they are written.";

#[async_trait]
impl Ai for Private {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        let r = self.complete_tier(Tier::Main, system, user, schema).await?;
        Ok(r.0)
    }

    async fn complete_tier(
        &self,
        tier: Tier,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        self.complete_with(tier, system, user, &[], schema).await
    }

    async fn complete_with(
        &self,
        tier: Tier,
        system: &str,
        user: &str,
        pictures: &[Picture],
        schema: Option<&Value>,
    ) -> Result<(String, Option<TokenUsage>)> {
        let mut session = self.masks.session();
        // the instructions first: their names stay the same from request to request
        let hidden_system = session.mask(system);
        let mut hidden_user = session.mask(user);
        if session.anything_to_restore() {
            hidden_user.push_str(KEEP_NAMES);
        }
        let sent = Sent {
            purpose: purpose(system),
            server: self.server.clone(),
            model: match pictures.is_empty() {
                true => self.inner.model_name(tier),
                false => self.inner.picture_model(),
            },
            characters: (hidden_system.chars().count() + hidden_user.chars().count()) as u64,
            pictures: pictures.len() as u64,
            masked: session
                .counts()
                .iter()
                .map(|(k, n)| (k.to_string(), *n))
                .collect(),
            ..Default::default()
        };
        self.log
            .note(sent, || format!("{hidden_system}\n\n───\n\n{hidden_user}"));
        let (system, user) = (hidden_system.as_str(), hidden_user.as_str());
        let r = match pictures.is_empty() {
            true => self.inner.complete_tier(tier, system, user, schema).await,
            false => {
                let ask = self
                    .inner
                    .complete_with(tier, system, user, pictures, schema);
                ask.await
            }
        };
        let (text, usage) = r?;
        Ok((session.restore(&text), usage))
    }

    fn model_name(&self, tier: Tier) -> String {
        self.inner.model_name(tier)
    }
    fn picture_model(&self) -> String {
        self.inner.picture_model()
    }
    fn meter(&self) -> Option<Arc<Meter>> {
        self.inner.meter()
    }
    fn adapted(&self, tier: Tier) -> Vec<String> {
        self.inner.adapted(tier)
    }
}

/// The same for the embedding model. Its answers are numbers: nothing to put back.
pub struct PrivateEmbedder {
    inner: Arc<dyn Embedder>,
    masks: Masks,
    server: String,
    log: Arc<SentLog>,
}

impl PrivateEmbedder {
    pub fn new(inner: Arc<dyn Embedder>, s: &Settings, log: Arc<SentLog>) -> Self {
        let url = match s.emb_base_url.is_empty() {
            true => &s.ai_base_url,
            false => &s.emb_base_url,
        };
        Self {
            inner,
            masks: Masks::of(s),
            server: match s.demo_mode {
                true => "demo".into(),
                false => host_of(url),
            },
            log,
        }
    }
}

#[async_trait]
impl Embedder for PrivateEmbedder {
    fn model(&self) -> &str {
        self.inner.model()
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let hidden: Vec<String> = texts.iter().map(|t| self.masks.plain(t)).collect();
        let changed = texts.iter().zip(&hidden).filter(|(a, b)| a != b).count();
        let sent = Sent {
            purpose: "Similarity search".into(),
            server: self.server.clone(),
            model: self.inner.model().to_string(),
            characters: hidden.iter().map(|t| t.chars().count() as u64).sum(),
            masked: (changed > 0)
                .then(|| ("texts".to_string(), changed))
                .into_iter()
                .collect(),
            ..Default::default()
        };
        self.log.note(sent, || hidden.join("\n───\n"));
        self.inner.embed(&hidden).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(words: &[(&str, &str)]) -> Masks {
        let words: Vec<MaskWord> = words
            .iter()
            .map(|(t, k)| MaskWord {
                text: t.to_string(),
                kind: k.to_string(),
            })
            .collect();
        Masks::new(&MASK_KINDS.map(String::from), &words)
    }

    #[test]
    fn numbers_of_clauses_are_no_addresses() {
        for t in [
            "5.3.1.1 Standard identity shall be shown.",
            "REQ 3.2.1.4",
            "see 2.3.1.1.7 and 4.5.6.7",
            "Section 10.1.2.3 applies",
            "10.2.3.4 Colours",
            "In version 1.2.3.4 the menu changed",
            "Table 4.300.1.2",
        ] {
            assert_eq!(redact(t), t);
        }
        for t in [
            "10.0.0.12",
            "connect to 192.168.1.5",
            "http://8.8.8.8/status",
            "the server 5.6.7.8 answers",
            "ping 1.1.1.1",
            "it listens on 10.1.2.3",
            "at 5.6.7.8:8080",
            "172.16.0.0/12",
        ] {
            assert!(redact(t).contains("[IP]"), "{t} → {}", redact(t));
        }
    }

    #[test]
    fn long_numbers() {
        for t in [
            // 20 digits: a symbol code, not a card
            "10031000001211000000",
            "1003 1000 0012 1100 0000",
            "2026-12-22 2026-12-23",
            "100 200 300 400 500 600",
            "1000 2000 3000 4000",
            "SFGPUCDS-------",
            "12345678901",
        ] {
            assert_eq!(redact(t), t);
        }
        for t in [
            "card 4111 1111 1111 1111.",
            "4111-1111-1111-1111",
            "IMEI 490154203237518",
            "GB82 WEST 1234 5698 7654 32",
            "TCKN: 10000000146",
            "+90 532 111 22 33",
        ] {
            assert!(redact(t).contains("[NUMBER]"), "{t} → {}", redact(t));
        }
    }

    #[test]
    fn secrets_and_what_only_describes_them() {
        assert_eq!(redact("password: hunter2 ok"), "password: [HIDDEN] ok");
        assert_eq!(redact("Şifre = gizli1"), "Şifre = [HIDDEN]");
        let t = "Password: at least 8 characters\nParola: en az 8 karakter";
        assert_eq!(redact(t), t);
        assert!(redact("use sk-abcdefghijklmnop1234").ends_with("[HIDDEN]"));
    }

    #[test]
    fn own_words_come_back() {
        let m = all(&[
            ("Acme", "customer"),
            ("Acme Defence", "customer"),
            ("ışık", "project"),
            ("DOC-####", "document"),
            ("AB", "system"),
        ]);
        let mut s = m.session();
        let t = "ACME DEFENCE and Acme'nin IŞIK Projesi, DOC-1234 not DOC-12345, AB and ABC, \
                 mail bob@acme.com, Acme again";
        let hidden = s.mask(t);
        for gone in ["ACME", "Acme", "IŞIK", "DOC-1234 ", "bob@"] {
            assert!(!hidden.contains(gone), "{gone}: {hidden}");
        }
        assert!(hidden.contains("DOC-12345") && hidden.contains("ABC"));
        assert!(hidden.contains("[CUSTOMER_1]'nin"), "{hidden}");
        assert_eq!(s.restore(&hidden), t);
        // models drop the brackets or change the letters
        let back = s.restore(r#"{"title": "Customer_1 and [ customer_1 ] log in"}"#);
        assert_eq!(back, r#"{"title": "Acme and Acme log in"}"#);
        assert_eq!(s.counts()["words"], 6);
    }

    #[test]
    fn answers_stay_valid_json() {
        let m = all(&[(r#"The "Big" One"#, "customer")]);
        let mut s = m.session();
        let hidden = s.mask(r#"for The "Big" One"#);
        let answer = format!(r#"{{"text": "{}"}}"#, hidden);
        let v: Value = serde_json::from_str(&s.restore(&answer)).unwrap();
        assert_eq!(v["text"], r#"for The "Big" One"#);
    }

    #[test]
    fn a_name_the_text_has_anyway_is_not_used() {
        let m = all(&[]);
        let mut s = m.session();
        let t = "EMAIL_1 is a field, write to a@b.example";
        let hidden = s.mask(t);
        assert!(hidden.contains("[EMAIL_2]"), "{hidden}");
        assert_eq!(s.restore(&hidden), t);
    }

    #[test]
    fn words_from_the_environment() {
        let w = words_of("Acme = customer; Atlas=project\nplain; x = what");
        let kinds: Vec<&str> = w.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(kinds, ["customer", "project", "other"]);
    }

    #[test]
    fn hosts_only() {
        assert_eq!(
            host_of("https://u:p@ai.example.com:8443/v1"),
            "ai.example.com:8443"
        );
        assert_eq!(host_of(""), "");
    }
}
