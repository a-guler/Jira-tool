//! Reads a model's answer, whatever way it was written. Models differ: some think aloud before the
//! JSON, wrap it in another object, use other names for the fields, write "85%" for 85, one entry
//! where a list belongs, or stop in the middle. [`read`] finds the JSON in the text and brings it
//! into the form of the schema; what does not fit is left out, not the whole answer.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use crate::choices;
use crate::loose_json::{self, Step};

/// An answer that was read.
#[derive(Debug)]
pub struct Read<T> {
    pub value: T,
    pub end: End,
}

/// How an answer ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Complete,
    /// It ended in the middle; the entries that were complete are there.
    SomeMissing,
    /// It ended in the middle of its only entry, which is there as far as it goes.
    Partial,
}

/// Why an answer could not be used.
#[derive(Clone, Debug, PartialEq)]
pub struct Unread {
    pub why: String,
    /// It ended before anything useful
    pub cut: bool,
}

/// The property names of a JSON schema, at every depth.
pub fn schema_keys(schema: &Value, keys: &mut BTreeSet<String>) {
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

/// Read `text` as a `T`, whose JSON schema is `schema`.
pub fn read<T: DeserializeOwned>(text: &str, schema: &Value) -> Result<Read<T>, Unread> {
    let mut keys = BTreeSet::new();
    schema_keys(schema, &mut keys);
    let found = find(text, &keys);
    let mut best: Option<(Value, usize, End)> = None;
    let mut entries: Vec<Value> = vec![];
    for Found { mut v, end, inside } in found.iter().cloned() {
        let words = v.as_array().is_some_and(|a| a.iter().all(Value::is_string));
        crate::ai::fix_mixed_quotes(&mut v, &keys);
        let mut f = Fitter { schema, trying: 0 };
        let Some((v, known)) = f.fit(&v, schema, "", 0) else {
            continue;
        };
        // "[complete]" in a sentence is no entry
        if !words && !inside {
            entries.push(v.clone());
        }
        let better = |b: &(Value, usize, End)| {
            let whole = end == End::Complete && b.2 != End::Complete;
            known > b.1 || (known == b.1 && (!inside || whole))
        };
        if best.as_ref().is_none_or(better) {
            best = Some((v, known, end));
        }
    }
    // no JSON, but the fields as headings or "Name: text"
    if best.is_none() {
        let t = thoughtless(text);
        if let Some((v, known)) = labelled(&t, schema)
            .filter(|(_, n)| *n > 1)
            .and_then(|(v, _)| Fitter { schema, trying: 0 }.fit(&v, schema, "", 0))
        {
            best = Some((v, known, End::Complete));
        }
    }
    let Some((mut v, _, end)) = best else {
        let cut = found.iter().any(|f| f.end != End::Complete);
        return Err(Unread {
            why: if found.is_empty() {
                "no JSON object in the answer".into()
            } else {
                "the JSON has none of the expected fields".into()
            },
            cut,
        });
    };
    // one entry per line instead of a list of them
    if entries.len() > 1 {
        if let Some((main, _)) = main_list(schema) {
            let one = |v: &Value| v[&main].as_array().is_some_and(|a| a.len() == 1);
            if entries.iter().all(one) {
                let all: Vec<Value> = entries.iter().map(|e| e[&main][0].clone()).collect();
                v[&main] = json!(all);
            }
        }
    }
    serde_json::from_value(v)
        .map(|value| Read { value, end })
        .map_err(|e| Unread {
            why: e.to_string(),
            cut: end != End::Complete,
        })
}

/// The JSON objects and lists in a text, in their order.
pub fn candidates(text: &str, keys: &BTreeSet<String>) -> Vec<(Value, End)> {
    find(text, keys).into_iter().map(|f| (f.v, f.end)).collect()
}

/// JSON found in a text.
#[derive(Clone)]
struct Found {
    v: Value,
    end: End,
    /// Part of one that was found before and is not complete
    inside: bool,
}

fn find(text: &str, keys: &BTreeSet<String>) -> Vec<Found> {
    // as it is first: a text inside it may look like anything
    match serde_json::from_str::<Value>(text.trim()) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) => {
            let (end, inside) = (End::Complete, false);
            return vec![Found { v, end, inside }];
        }
        // the whole answer as one JSON text
        Ok(Value::String(s)) if s.contains(['{', '[']) => return find(&s, keys),
        _ => {}
    }
    let t = thoughtless(text);
    let mut out = scan(&t, keys);
    if out.is_empty() && t.len() != text.len() {
        out = scan(text, keys);
    }
    out
}

/// Readings of careless JSON that are tried at most; a text full of brackets has no more.
const TRIES: usize = 40;

fn scan(text: &str, keys: &BTreeSet<String>) -> Vec<Found> {
    let ch: Vec<char> = text.chars().collect();
    // the byte of each character, for serde
    let bytes: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    let mut out = vec![];
    let mut inside = false;
    let (mut i, mut tries) = (0, 0);
    while i < ch.len() {
        if !matches!(ch[i], '{' | '[') {
            i += 1;
            continue;
        }
        let mut strict = serde_json::Deserializer::from_str(&text[bytes[i]..]).into_iter::<Value>();
        if let Some(Ok(v)) = strict.next() {
            let to = bytes[i] + strict.byte_offset();
            if !is_empty(&v) || out.is_empty() {
                let end = End::Complete;
                out.push(Found { v, end, inside });
            }
            i = bytes.partition_point(|b| *b < to);
            continue;
        }
        tries += 1;
        if tries > TRIES {
            break;
        }
        match loose_json::parse(&ch[i..], keys) {
            Some(l) if !is_empty(&l.value) => {
                let complete = l.cut.is_none();
                let (v, end) = match l.cut {
                    None => (l.value, End::Complete),
                    Some(way) => without_partial(l.value, &way),
                };
                out.push(Found { v, end, inside });
                inside |= !complete;
                // a bracket in a sentence may have swallowed the answer: look inside it too
                i += if complete { l.end.max(1) } else { 1 };
            }
            _ => i += 1,
        }
    }
    out
}

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// Leave out the entry that was being written when the text ended, if others are there.
fn without_partial(mut v: Value, way: &[Step]) -> (Value, End) {
    let mut at = &mut v;
    for s in way {
        match s {
            Step::Key(k) => match at.get_mut(k) {
                Some(x) => at = x,
                None => return (v, End::Partial),
            },
            Step::Index(i) => {
                let Some(a) = at.as_array_mut() else {
                    return (v, End::Partial);
                };
                if a.get(*i).is_some_and(Value::is_object) && a.len() > 1 {
                    a.truncate(*i);
                    return (v, End::SomeMissing);
                }
                match a.get_mut(*i) {
                    Some(x) => at = x,
                    None => return (v, End::Partial),
                }
            }
        }
    }
    // it ended between two entries
    let between = at
        .as_array()
        .is_some_and(|a| a.last().is_some_and(Value::is_object));
    (
        v,
        if between {
            End::SomeMissing
        } else {
            End::Partial
        },
    )
}

/// The answer without the thoughts before it: `<think>…</think>` and its relatives (also when only
/// the closing tag is there) and the channels of open-weight models.
pub fn thoughtless(text: &str) -> String {
    static R: OnceLock<(Regex, Regex, Regex, Regex)> = OnceLock::new();
    const TAGS: &str = "think|thinking|thought|thoughts|reasoning|reflection|analysis|scratchpad";
    let (last, close, open, tokens) = R.get_or_init(|| {
        let r = |s: String| Regex::new(&s).unwrap();
        (
            r(r"(?s)^.*<\|channel\|>\s*(?:final|response)\b[^<]*<\|message\|>".into()),
            r(format!(r"(?is)^.*(?:</(?:{TAGS})>|\[/think\]|◁/think▷)")),
            r(format!(r"(?is)(?:<(?:{TAGS})>|\[think\]|◁think▷).*$")),
            r(r"<\|[a-z_]+\|>|</?s>|<end_of_turn>".into()),
        )
    });
    let mut t = Cow::Borrowed(text);
    for r in [last, close] {
        // only what follows it, if there is something
        if let Some(m) = r.find(&t) {
            let rest = t[m.end()..].to_string();
            if !tokens.replace_all(&rest, "").trim().is_empty() {
                t = Cow::Owned(rest);
            }
        }
    }
    let t = open.replace(&t, "").into_owned();
    let t = if t.trim().is_empty() {
        text.to_string()
    } else {
        t
    };
    tokens.replace_all(&t, "").trim().to_string()
}

// ------------------------------------------------------------------ into the form of the schema

/// Other names models use for our fields, best first; compared without case, spaces and marks.
/// Used only for a field that is missing, and for names that are no field themselves.
const OTHER_NAMES: &[(&str, &[&str])] = &[
    (
        "key",
        &[
            "issue key",
            "jira key",
            "story key",
            "test key",
            "ncr key",
            "requirement key",
            "ticket",
            "id",
            "issue",
            "story",
            "ncr",
            "requirement",
            "anahtar",
            "kayıt",
        ],
    ),
    (
        "title",
        &[
            "name",
            "test title",
            "test name",
            "story title",
            "headline",
            "summary",
            "test case",
            "başlık",
            "ad",
            "isim",
        ],
    ),
    (
        "summary",
        &[
            "title",
            "headline",
            "short summary",
            "overview",
            "project summary",
            "description",
            "name",
            "özet",
            "başlık",
        ],
    ),
    (
        "name",
        &[
            "title",
            "group name",
            "set name",
            "epic name",
            "group",
            "label",
            "ad",
            "isim",
            "başlık",
        ],
    ),
    (
        "text",
        &[
            "criterion",
            "acceptance criterion",
            "problem",
            "issue",
            "description",
            "statement",
            "content",
            "value",
            "title",
            "message",
            "metin",
            "kriter",
            "açıklama",
            "sorun",
        ],
    ),
    (
        "action",
        &[
            "step",
            "step action",
            "description",
            "instruction",
            "do",
            "text",
            "eylem",
            "adım",
            "işlem",
        ],
    ),
    (
        "expected",
        &[
            "expected result",
            "expected outcome",
            "expected behaviour",
            "expected behavior",
            "result",
            "outcome",
            "verification",
            "beklenen",
            "beklenen sonuç",
            "sonuç",
        ],
    ),
    (
        "steps",
        &[
            "test steps",
            "procedure",
            "actions",
            "adımlar",
            "test adımları",
        ],
    ),
    (
        "preconditions",
        &[
            "precondition",
            "pre conditions",
            "prerequisites",
            "setup",
            "given",
            "ön koşullar",
            "ön koşul",
        ],
    ),
    (
        "covers",
        &[
            "requirement",
            "requirement key",
            "story",
            "story key",
            "covered requirement",
            "key",
            "kapsar",
        ],
    ),
    (
        "scenario",
        &["missing scenario", "scenario description", "senaryo"],
    ),
    (
        "type",
        &["test type", "category", "kind", "tür", "test türü", "tip"],
    ),
    (
        "coverage_score",
        &[
            "score",
            "coverage",
            "coverage percent",
            "coverage percentage",
            "kapsam",
            "kapsam puanı",
            "puan",
        ],
    ),
    (
        "missing_scenarios",
        &[
            "gaps",
            "missing",
            "missing tests",
            "uncovered scenarios",
            "missing cases",
            "scenarios",
            "eksik senaryolar",
        ],
    ),
    (
        "criteria",
        &[
            "acceptance criteria",
            "criteria coverage",
            "criterion coverage",
            "coverage by criterion",
            "criteria checks",
            "kriterler",
            "kabul kriterleri",
        ],
    ),
    (
        "suggested_tests",
        &[
            "test cases",
            "tests",
            "new tests",
            "suggested test cases",
            "suggestions",
            "proposed tests",
            "önerilen testler",
        ],
    ),
    (
        "suggestions",
        &[
            "fixes",
            "field fixes",
            "changes",
            "corrections",
            "fields",
            "öneriler",
        ],
    ),
    (
        "suggested",
        &[
            "new value",
            "suggested value",
            "proposed value",
            "proposed",
            "correct value",
            "corrected value",
            "recommendation",
            "suggestion",
            "value",
            "to",
            "önerilen",
            "yeni değer",
        ],
    ),
    (
        "field",
        &["field name", "attribute", "property", "name", "alan"],
    ),
    (
        "reason",
        &[
            "explanation",
            "rationale",
            "justification",
            "why",
            "comment",
            "because",
            "note",
            "gerekçe",
            "neden",
            "açıklama",
        ],
    ),
    (
        "why",
        &[
            "reason",
            "rationale",
            "explanation",
            "justification",
            "neden",
            "gerekçe",
        ],
    ),
    (
        "confidence",
        &[
            "certainty",
            "confidence score",
            "confidence level",
            "score",
            "probability",
            "güven",
            "eminlik",
        ],
    ),
    (
        "behaviour",
        &[
            "behavior",
            "description",
            "expected behaviour",
            "what",
            "details",
            "davranış",
            "açıklama",
        ],
    ),
    (
        "description",
        &[
            "details",
            "background",
            "context",
            "purpose",
            "body",
            "açıklama",
            "tanım",
        ],
    ),
    (
        "purpose",
        &["description", "goal", "reason", "why", "amaç", "açıklama"],
    ),
    (
        "user_story",
        &[
            "story",
            "as a",
            "user story text",
            "kullanıcı hikayesi",
            "kullanıcı hikâyesi",
        ],
    ),
    (
        "acceptance_criteria",
        &[
            "criteria",
            "acceptance",
            "ac",
            "acceptance tests",
            "kabul kriterleri",
            "kabul ölçütleri",
            "kriterler",
        ],
    ),
    (
        "open_questions",
        &[
            "questions",
            "open points",
            "clarifications",
            "açık sorular",
            "sorular",
        ],
    ),
    (
        "split",
        &["split into", "parts", "smaller stories", "bölme"],
    ),
    ("parts", &["split", "sub stories", "features", "parçalar"]),
    (
        "evidence",
        &[
            "items",
            "keys",
            "sources",
            "references",
            "issues",
            "kanıt",
            "kanıtlar",
        ],
    ),
    (
        "stories",
        &[
            "related stories",
            "story keys",
            "matching stories",
            "covered by",
            "matched stories",
            "requirements",
            "items",
            "hikayeler",
            "hikâyeler",
        ],
    ),
    (
        "missing",
        &[
            "what is missing",
            "gap",
            "missing part",
            "missing details",
            "reason",
            "eksik",
        ],
    ),
    (
        "verdict",
        &[
            "status",
            "result",
            "coverage",
            "assessment",
            "decision",
            "readiness",
            "durum",
            "karar",
            "sonuç",
        ],
    ),
    (
        "n",
        &[
            "number",
            "no",
            "requirement",
            "requirement number",
            "index",
            "id",
            "nr",
            "numara",
        ],
    ),
    (
        "group",
        &[
            "group number",
            "group id",
            "number",
            "no",
            "n",
            "id",
            "index",
            "grup",
        ],
    ),
    (
        "item",
        &[
            "key",
            "id",
            "ref",
            "reference",
            "story",
            "issue",
            "item id",
            "kayıt",
        ],
    ),
    ("epic", &["epic key", "existing epic", "parent", "epik"]),
    ("new_epic", &["new epic name", "proposed epic", "yeni epik"]),
    ("new_epics", &["proposed epics", "epics", "yeni epikler"]),
    (
        "placements",
        &[
            "assignments",
            "items",
            "mapping",
            "mappings",
            "groups",
            "yerleşimler",
        ],
    ),
    (
        "covered_by",
        &[
            "existing story",
            "covered by story",
            "duplicate of",
            "covering story",
            "karşılayan",
        ],
    ),
    (
        "quote",
        &["evidence", "epic quote", "source", "excerpt", "alıntı"],
    ),
    ("component", &["area", "module", "bileşen"]),
    ("category", &["type", "kind", "kategori"]),
    ("kind", &["type", "category", "problem type", "tür"]),
    (
        "problems",
        &["issues", "findings", "gaps", "concerns", "sorunlar"],
    ),
    (
        "question",
        &["question text", "text", "ask", "open question", "soru"],
    ),
    ("questions", &["open questions", "items", "sorular"]),
    (
        "options",
        &["answers", "possible answers", "choices", "seçenekler"],
    ),
    ("importance", &["priority", "severity", "önem"]),
    ("priority", &["importance", "öncelik"]),
    ("severity", &["önem", "önem derecesi"]),
    (
        "rule",
        &["lesson", "guideline", "text", "title", "kural", "ders"],
    ),
    ("lessons", &["rules", "guidelines", "dersler", "kurallar"]),
    ("examples", &["example", "evidence", "örnekler"]),
    (
        "tests",
        &[
            "test keys",
            "test cases",
            "members",
            "items",
            "keys",
            "testler",
        ],
    ),
    ("test", &["test key", "key", "id"]),
    ("set", &["test set", "set key", "current set", "from"]),
    (
        "existing_set",
        &["set", "set key", "existing test set", "test set"],
    ),
    (
        "groups",
        &["test sets", "sets", "suggested sets", "new sets", "gruplar"],
    ),
    ("misplaced", &["misplaced tests", "wrong set", "to move"]),
    (
        "root_cause",
        &[
            "root cause quality",
            "root cause assessment",
            "root cause verdict",
            "cause",
            "kök neden",
        ],
    ),
    (
        "corrective_action",
        &[
            "corrective action quality",
            "action",
            "corrective action assessment",
            "düzeltici faaliyet",
        ],
    ),
    (
        "addresses_root_cause",
        &[
            "addresses cause",
            "action addresses root cause",
            "effective",
            "fixes root cause",
            "kök nedeni giderir",
        ],
    ),
    (
        "verification_test",
        &["test", "suggested test", "new test", "doğrulama testi"],
    ),
    (
        "code",
        &[
            "script",
            "source",
            "source code",
            "content",
            "test code",
            "kod",
        ],
    ),
    (
        "file_name",
        &["filename", "file", "path", "name", "dosya adı"],
    ),
    ("notes", &["comments", "remarks", "hints", "todo", "notlar"]),
    ("modules", &["areas", "components", "features", "modüller"]),
    (
        "user_roles",
        &["roles", "users", "actors", "roller", "kullanıcı rolleri"],
    ),
    (
        "key_risks",
        &["risks", "main risks", "riskler", "temel riskler"],
    ),
    (
        "known_problems",
        &[
            "problems",
            "recurring problems",
            "known issues",
            "bilinen sorunlar",
        ],
    ),
    ("reply", &["answer", "response", "message", "text"]),
];

/// The fields that name an entry, for lists written as an object: `{"SHOP-1": {…}}`.
const IDENTITY: &[&str] = &[
    "key",
    "item",
    "n",
    "group",
    "field",
    "test",
    "epic",
    "component",
    "question",
    "title",
    "name",
    "action",
    "text",
];
/// Where a text belongs that stands for a whole entry.
const MAIN_TEXT: &[&str] = &[
    "text", "action", "question", "rule", "title", "name", "summary", "reply",
];
/// Lists of names or keys: "Cart, Checkout" are two of them.
const NAME_LISTS: &[&str] = &[
    "modules",
    "user_roles",
    "components",
    "labels",
    "stories",
    "tests",
    "evidence",
];

/// A name without case, spaces and marks.
pub fn plain(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    let (a, b) = (plain(a), plain(b));
    a == b || a.strip_suffix('s') == Some(&b) || b.strip_suffix('s') == Some(&a)
}

fn other_names(prop: &str) -> &'static [&'static str] {
    OTHER_NAMES
        .iter()
        .find(|(p, _)| *p == prop)
        .map_or(&[], |(_, n)| n)
}

/// A schema's list whose entries are objects, when that list is all the answer has to have.
fn main_list(schema: &Value) -> Option<(String, &Value)> {
    let required = schema["required"].as_array()?;
    let [one] = required.as_slice() else {
        return None;
    };
    let name = one.as_str()?;
    let list = &schema["properties"][name];
    (list["type"] == "array" && list["items"]["properties"].is_object())
        .then(|| (name.to_string(), list))
}

/// The schema a value has when it is not null.
fn not_null(s: &Value) -> (&Value, bool) {
    for k in ["anyOf", "oneOf"] {
        if let Some(a) = s[k].as_array() {
            let null = |x: &Value| x["type"] == "null";
            if let Some(x) = a.iter().find(|x| !null(x)) {
                return (x, a.iter().any(null));
            }
        }
    }
    (
        s,
        s["type"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x == "null")),
    )
}

fn type_of(s: &Value) -> &str {
    match &s["type"] {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .unwrap_or_default(),
        t => t.as_str().unwrap_or_default(),
    }
}

/// "none", "N/A", "-": words for nothing.
pub fn is_nothing(s: &str) -> bool {
    let p = plain(s);
    p.is_empty()
        || ["none", "null", "na", "nil", "undefined", "yok", "nothing"].contains(&p.as_str())
}

/// Brings values into the form of a schema. Every step says how many known fields it found, so
/// the reading that explains most of the answer wins.
struct Fitter<'a> {
    schema: &'a Value,
    /// Within a part of an answer that is only tried as the whole answer
    trying: usize,
}

type Fitted = Option<(Value, usize)>;
const DEEPEST: usize = 12;

fn better(best: &mut Fitted, x: Fitted) {
    if let Some(x) = x {
        if best.as_ref().is_none_or(|b| x.1 > b.1) {
            *best = Some(x);
        }
    }
}

impl Fitter<'_> {
    fn fit(&mut self, v: &Value, schema: &Value, name: &str, depth: usize) -> Fitted {
        if depth > DEEPEST {
            return None;
        }
        let (s, null) = not_null(schema);
        if null
            && (v.is_null()
                || is_empty(v)
                || v == &json!(false)
                || v.as_str().is_some_and(is_nothing))
        {
            return Some((Value::Null, 1));
        }
        match type_of(s) {
            "object" if s["properties"].is_object() => self.object(v, s, depth),
            "array" => self.list(v, s, name, depth),
            "string" => string(v, s),
            "integer" => integer(v, s).map(|n| (n, 1)),
            "number" => v
                .as_f64()
                .or_else(|| first_number(v.as_str()?))
                .map(|n| (json!(n), 1)),
            "boolean" => boolean(v).map(|b| (json!(b), 1)),
            _ => Some((v.clone(), 1)),
        }
    }

    fn object(&mut self, v: &Value, s: &Value, depth: usize) -> Fitted {
        if depth > DEEPEST {
            return None;
        }
        match v {
            Value::Object(o) => {
                // the schema itself came back
                if matches!(
                    o.get("type").and_then(Value::as_str),
                    Some("object" | "array")
                ) && (o.contains_key("items") || o.contains_key("required"))
                    && !o.contains_key("properties")
                {
                    return None;
                }
                let mut best = self.fields(o, s, depth);
                let direct = best.is_some();
                let top = std::ptr::eq(s, self.schema);
                if top || best.is_none() {
                    // inside another object: {"result": {…}}, {"response": "{…}"}
                    self.trying += usize::from(direct);
                    for x in o.values() {
                        let holds = match x {
                            Value::Object(_) | Value::Array(_) => true,
                            Value::String(t) => t.trim_start().starts_with(['{', '[', '`']),
                            _ => false,
                        };
                        if holds {
                            better(&mut best, self.object(x, s, depth + 1));
                        }
                    }
                    self.trying -= usize::from(direct);
                }
                // an entry where the list of them belongs, or the entries by their key
                let named = |m: &str| o.keys().any(|k| plain(k) == plain(m));
                if let Some((main, list)) = main_list(s).filter(|(m, _)| !direct || !named(m)) {
                    better(
                        &mut best,
                        self.list(v, list, &main, depth + 1)
                            .filter(|(l, _)| !is_empty(l))
                            .map(|(l, n)| (json!({ main: l }), n)),
                    );
                }
                best
            }
            Value::Array(a) => {
                let mut best = None;
                if let Some((main, list)) = main_list(s) {
                    if let Some((l, n)) = self.list(v, list, &main, depth + 1) {
                        best = Some((json!({ main: l }), n));
                    }
                }
                for x in a.iter().filter(|x| x.is_object()) {
                    better(&mut best, self.object(x, s, depth + 1));
                }
                best
            }
            Value::String(t) => {
                if let Some(x) = json_in(t) {
                    if let Some(f) = self.object(&x, s, depth + 1) {
                        return Some(f);
                    }
                }
                if let Some((x, _)) = labelled(t, s).filter(|(_, n)| *n > 1) {
                    return self.fields(x.as_object()?, s, depth);
                }
                // a text for the whole entry
                if t.trim().is_empty() || std::ptr::eq(s, self.schema) {
                    return None;
                }
                let props = s["properties"].as_object()?;
                let p = MAIN_TEXT.iter().find(|p| props.contains_key(**p))?;
                let mut o = Map::new();
                o.insert(p.to_string(), json!(without_marker(t)));
                self.fields(&o, s, depth)
            }
            _ => None,
        }
    }

    /// The fields of `o`, under our names.
    fn fields(&mut self, o: &Map<String, Value>, s: &Value, depth: usize) -> Fitted {
        let props = s["properties"].as_object()?;
        let required = |p: &str| {
            s["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|x| x == p))
        };
        let names = names(o, props, &required);
        // likely answers have many names and forms, and a question is of little use without them
        let likely = props
            .contains_key("options")
            .then(|| likely_answers(o, props, &names));
        let mut out = Map::new();
        let mut known = 0;
        for (p, ps) in props {
            if let ("options", Some(l)) = (p.as_str(), &likely) {
                known += usize::from(!l.is_empty());
                out.insert(p.clone(), json!(l));
                continue;
            }
            let found = names
                .get(p.as_str())
                .filter(|v| !v.is_null() || type_of(ps) == "array" || not_null(ps).1)
                .and_then(|v| self.fit(v, ps, p, depth + 1));
            match found {
                Some((v, n)) => {
                    known += n;
                    out.insert(p.clone(), v);
                }
                None if required(p) => {
                    out.insert(
                        p.clone(),
                        match type_of(not_null(ps).0) {
                            "string" => json!(""),
                            "array" => json!([]),
                            "boolean" => json!(false),
                            // a missing number cannot be made up
                            _ => return None,
                        },
                    );
                }
                None => {}
            }
        }
        (known > 0).then_some((Value::Object(out), known))
    }

    fn list(&mut self, v: &Value, s: &Value, name: &str, depth: usize) -> Fitted {
        if depth > DEEPEST {
            return None;
        }
        let item = not_null(&s["items"]).0;
        let objects = item["properties"].is_object();
        match v {
            Value::Null => Some((json!([]), 0)),
            Value::Array(a) => {
                let mut out = vec![];
                let mut known = 1;
                // a text among entries is a remark: "That is all."
                let whole = a.iter().filter(|x| x.is_object()).count();
                let remarks = objects && whole > a.iter().filter(|x| x.is_string()).count();
                let apart = a.iter().flat_map(|x| one_each(x, item));
                for x in &apart.collect::<Vec<Value>>() {
                    if remarks && x.is_string() {
                        continue;
                    }
                    // a list in a list
                    if let (Value::Array(_), true) = (x, objects) {
                        if let Some((Value::Array(l), n)) = self.list(x, s, name, depth + 1) {
                            known += n;
                            out.extend(l);
                        }
                        continue;
                    }
                    let fitted = self.fit(x, item, name, depth + 1);
                    match fitted.or_else(|| by_key_alone(x, item)) {
                        Some((Value::String(t), _)) if t.is_empty() => {}
                        Some((x, n)) => {
                            known += n;
                            out.push(x);
                        }
                        None if self.trying > 0 => {}
                        None => tracing::debug!("an entry of {name} was left out: {x}"),
                    }
                }
                // nothing of it was an entry: this is another list
                (a.is_empty() || !out.is_empty()).then_some((Value::Array(out), known))
            }
            Value::String(t) => {
                if is_nothing(t) {
                    return Some((json!([]), 1));
                }
                if let Some(x) = json_in(t) {
                    if let Some(l) = self.list(&x, s, name, depth + 1) {
                        return Some(l);
                    }
                }
                let parts: Vec<Value> = pieces(t, NAME_LISTS.contains(&name))
                    .into_iter()
                    .map(Value::String)
                    .collect();
                self.list(&Value::Array(parts), s, name, depth + 1)
            }
            Value::Object(o) => {
                if o.is_empty() {
                    return Some((json!([]), 1));
                }
                let mut best = None;
                if objects {
                    if let Some((x, n)) = self.object(v, item, depth + 1) {
                        best = Some((json!([x]), n));
                    }
                }
                // {"items": […]}
                if o.len() == 1 {
                    if let Some(x @ Value::Array(_)) = o.values().next() {
                        better(&mut best, self.list(x, s, name, depth + 1));
                    }
                }
                better(&mut best, self.by_key(o, item, depth));
                best
            }
            v => {
                let (x, n) = self.fit(v, item, name, depth + 1)?;
                Some((json!([x]), n))
            }
        }
    }

    /// Entries written as an object by their key: `{"SHOP-1": {…}, "SHOP-2": {…}}`.
    fn by_key(&mut self, o: &Map<String, Value>, item: &Value, depth: usize) -> Fitted {
        let Some(props) = item["properties"].as_object() else {
            // {"1": "Open the page", "2": "Save"}, {"Cart": "changes the total"}
            let texts: Vec<Value> = o
                .iter()
                .filter_map(|(k, v)| {
                    let (t, _) = string(v, item)?;
                    let t = t.as_str()?;
                    let numbered = k.chars().any(|c| c.is_ascii_digit());
                    Some(json!(match (t.is_empty(), numbered) {
                        (true, _) => k.clone(),
                        (_, true) => t.to_string(),
                        _ => format!("{k}: {t}"),
                    }))
                })
                .collect();
            return Some((json!(texts), 1));
        };
        let id = IDENTITY.iter().find(|p| props.contains_key(**p))?;
        // the other way round, the entries by what is said of them: {"Search": [1, 4], "Cart": [2]}
        if let Some(l) = by_value(o, props, id) {
            let known = 2 * l.len();
            return Some((json!(l), known));
        }
        // the fields of one entry are no keys
        if o.keys().any(|k| props.keys().any(|p| same(k, p))) {
            return None;
        }
        let needed = item["required"].as_array();
        // what a value stands for that is no object: {"SHOP-1": [fixes]}, {"1": "covered"}
        let holds = |v: &Value| -> Option<&String> {
            let list = v.is_array();
            let fits = |p: &&String| {
                p.as_str() != *id && (type_of(not_null(&props[p.as_str()]).0) == "array") == list
            };
            let in_need = |p: &&String| needed.is_some_and(|n| n.iter().any(|x| x == p.as_str()));
            props
                .keys()
                .find(|p| fits(p) && in_need(p))
                .or_else(|| props.keys().find(fits))
        };
        // {"answer": 42} is no entry named "answer"
        let named = ["key", "item", "n", "group"].contains(id);
        let is_key = |k: &str| !named || k.chars().any(|c| c.is_ascii_digit());
        let mut out = vec![];
        let mut known = 0;
        for (k, v) in o.iter().filter(|(k, v)| v.is_object() || is_key(k)) {
            let mut x = match v {
                Value::Object(x) => x.clone(),
                Value::Null => continue,
                v => match holds(v) {
                    Some(p) => Map::from_iter([(p.clone(), v.clone())]),
                    None => continue,
                },
            };
            if !x.keys().any(|n| same(n, id)) {
                x.insert(id.to_string(), json!(k));
            }
            // more than its key has to be known
            if let Some((x, n)) = self.fields(&x, item, depth + 1).filter(|(_, n)| *n > 1) {
                known += n;
                out.push(x);
            }
        }
        (!out.is_empty()).then_some((json!(out), known))
    }
}

/// An entry about several at once is one for each of them: `{"n": [1, 4], "group": "Search"}`.
fn one_each(x: &Value, item: &Value) -> Vec<Value> {
    let several = || {
        let (o, props) = (x.as_object()?, item["properties"].as_object()?);
        let id = IDENTITY.iter().find(|p| props.contains_key(**p))?;
        let single = ["integer", "string"].contains(&type_of(not_null(&props[*id]).0));
        let (k, v) = o.iter().find(|(k, _)| same(k, id))?;
        let of = v.as_array().filter(|a| single && !a.is_empty())?;
        let plain = |v: &Value| v.is_number() || v.is_string();
        of.iter().all(plain).then(|| {
            let one = |v: &Value| {
                let mut o = o.clone();
                o.insert(k.clone(), v.clone());
                Value::Object(o)
            };
            of.iter().map(one).collect::<Vec<_>>()
        })
    };
    several().unwrap_or_else(|| vec![x.clone()])
}

/// An entry of which only the key is required, written as just that: `"by": ["SHOP-1"]`.
fn by_key_alone(x: &Value, item: &Value) -> Fitted {
    let text = x.as_str().filter(|t| !is_nothing(t))?;
    (item["required"] == json!(["key"])).then(|| (json!({"key": text}), 1))
}

/// Entries that are a number and one text, written as the lists of numbers by their text.
fn by_value(
    o: &Map<String, Value>,
    props: &Map<String, Value>,
    id: &str,
) -> Option<Vec<Map<String, Value>>> {
    let (text, _) = props.iter().find(|(p, _)| *p != id)?;
    let kind = |p: &str| type_of(not_null(&props[p]).0);
    if props.len() != 2 || kind(id) != "integer" || kind(text) != "string" {
        return None;
    }
    let numbers = |v: &Value| v.as_array().is_some_and(|a| a.iter().all(Value::is_number));
    let any = o
        .values()
        .any(|v| v.as_array().is_some_and(|a| !a.is_empty()));
    (any && o.values().all(numbers)).then(|| {
        let of = |(k, v): (&String, &Value)| {
            let one =
                |n: &Value| Map::from_iter([(id.to_string(), n.clone()), (text.clone(), json!(k))]);
            v.as_array().map(|a| a.iter().map(one).collect::<Vec<_>>())
        };
        o.iter().filter_map(of).flatten().collect()
    })
}

/// The answers to select from in an entry with a question.
fn likely_answers(
    o: &Map<String, Value>,
    props: &Map<String, Value>,
    names: &BTreeMap<String, &Value>,
) -> Vec<String> {
    let own = names.get("options").map(|v| choices::read(v));
    let taken = |k: &str| {
        let ours = |(p, v): (&String, &&Value)| {
            p != "options" && o.get(k).is_some_and(|x| std::ptr::eq(x, *v))
        };
        names.iter().any(ours) || props.contains_key(k)
    };
    own.filter(|l| !l.is_empty())
        .unwrap_or_else(|| choices::find(o, &taken))
}

/// Which field of `o` belongs to which of ours.
fn names<'a>(
    o: &'a Map<String, Value>,
    props: &Map<String, Value>,
    required: &dyn Fn(&str) -> bool,
) -> BTreeMap<String, &'a Value> {
    let mut out: BTreeMap<String, &Value> = BTreeMap::new();
    let mut used: BTreeSet<&str> = BTreeSet::new();
    for p in props.keys() {
        if let Some((k, v)) = o.get_key_value(p) {
            out.insert(p.clone(), v);
            used.insert(k);
        }
    }
    for p in props.keys() {
        if out.contains_key(p) {
            continue;
        }
        if let Some((k, v)) = o
            .iter()
            .find(|(k, _)| !used.contains(k.as_str()) && same(k, p))
        {
            out.insert(p.clone(), v);
            used.insert(k);
        }
    }
    // required fields choose first
    let mut missing: Vec<&String> = props.keys().filter(|p| !out.contains_key(*p)).collect();
    missing.sort_by_key(|p| !required(p));
    // the best name first, over all fields: "summary" is rather our title than our reason
    let most = missing
        .iter()
        .map(|p| other_names(p).len())
        .max()
        .unwrap_or(0);
    for rank in 0..most {
        for p in &missing {
            if out.contains_key(*p) {
                continue;
            }
            let Some(other) = other_names(p).get(rank) else {
                continue;
            };
            if let Some((k, v)) = o
                .iter()
                .find(|(k, _)| !used.contains(k.as_str()) && plain(k) == plain(other))
            {
                out.insert(p.to_string(), v);
                used.insert(k);
            }
        }
    }
    // one needed field is missing and one is left over: it is that one under a name of its own
    let left: Vec<(&String, &Value)> = o
        .iter()
        .filter(|(k, _)| !used.contains(k.as_str()))
        .collect();
    let open: Vec<&String> = props
        .keys()
        .filter(|p| required(p) && !out.contains_key(*p))
        .collect();
    if let [p] = open.as_slice() {
        let s = not_null(&props[p.as_str()]).0;
        let fits = |v: &Value| match type_of(s) {
            "array" if s["items"]["properties"].is_object() => {
                v.as_array().is_some_and(|a| a.iter().any(Value::is_object))
            }
            "string" => !out.is_empty() && v.is_string(),
            _ => false,
        };
        let mut l = left.into_iter().filter(|(_, v)| fits(v));
        if let (Some((_, v)), None) = (l.next(), l.next()) {
            out.insert(p.to_string(), v);
        }
    }
    out
}

/// JSON written as a text.
fn json_in(t: &str) -> Option<Value> {
    if !t.trim_start().starts_with(['{', '[', '`']) {
        return None;
    }
    candidates(t, &BTreeSet::new())
        .into_iter()
        .next()
        .map(|c| c.0)
}

/// "1. Open", "- Open", "Step 1: Open" without the number or bullet.
pub fn without_marker(s: &str) -> &str {
    static M: OnceLock<Regex> = OnceLock::new();
    let m = M.get_or_init(|| {
        Regex::new(r"^\s*(?:(?i:step|adım)\s*\d+\s*[:.)-]|\d{1,2}\s*[.)]|[-*#•–]+)\s+").unwrap()
    });
    let s = s.trim();
    m.find(s).map_or(s, |x| s[x.end()..].trim())
}

/// The entries of a list written as one text: lines, or names between commas.
fn pieces(t: &str, names: bool) -> Vec<String> {
    let clean = |s: &str| without_marker(s).trim_matches('"').trim().to_string();
    let lines: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
    let parts: Vec<String> = if lines.len() > 1 {
        lines.into_iter().map(clean).collect()
    } else if names || t.split([',', ';']).all(|p| looks_like_key(p.trim())) {
        t.split([',', ';']).map(clean).collect()
    } else {
        vec![clean(t)]
    };
    parts.into_iter().filter(|p| !p.is_empty()).collect()
}

fn looks_like_key(s: &str) -> bool {
    s.rsplit_once('-').is_some_and(|(p, n)| {
        !p.is_empty()
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
            && p.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    })
}

/// A value as text.
fn string(v: &Value, s: &Value) -> Fitted {
    let t = match v {
        Value::Null => String::new(),
        Value::String(t) if ["null", "None", "undefined"].contains(&t.trim()) => String::new(),
        Value::String(t) => t.clone(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        Value::Bool(b) => b.to_string(),
        Value::Array(a) => {
            let parts: Vec<String> = a
                .iter()
                .filter_map(|x| string(x, &Value::Null))
                .filter_map(|(x, _)| x.as_str().map(String::from))
                .filter(|x| !x.is_empty())
                .collect();
            let short = parts
                .iter()
                .all(|p| p.chars().count() <= 40 && !p.ends_with('.'));
            parts.join(if short { ", " } else { "\n" })
        }
        Value::Object(o) => {
            let text = |k: &str| o.get(k).and_then(|x| string(x, &Value::Null)).map(|x| x.0);
            let one = ["name", "value", "text", "key", "title"]
                .iter()
                .find_map(|k| text(k).filter(|t| t != ""));
            match one {
                Some(Value::String(t)) => t,
                _ => o
                    .iter()
                    .filter_map(|(k, x)| Some((k, string(x, &Value::Null)?.0)))
                    .filter_map(|(k, x)| {
                        Some(format!("{k}: {}", x.as_str().filter(|x| !x.is_empty())?))
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            }
        }
    };
    let t = match s["enum"].as_array() {
        Some(a) => {
            let allowed: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            closest(&allowed, &t).map_or_else(|| t.trim().to_lowercase(), String::from)
        }
        None => t,
    };
    Some((json!(t), usize::from(!v.is_null())))
}

/// What models write for our fixed words, in English and Turkish.
const SAME_WORDS: &[(&str, &[&str])] = &[
    (
        "covered",
        &[
            "fully covered",
            "complete",
            "full",
            "karşılanıyor",
            "karşılanmış",
            "kapsanıyor",
            "kapsanmış",
            "tam",
        ],
    ),
    (
        "partial",
        &["partially", "partly", "incomplete", "kısmen", "kısmi"],
    ),
    (
        "missing",
        &[
            "not covered",
            "uncovered",
            "absent",
            "not found",
            "not recorded",
            "not specified",
            "not given",
            "not provided",
            "not described",
            "belirtilmemiş",
            "none",
            "empty",
            "eksik",
            "yok",
            "karşılanmıyor",
            "kapsanmıyor",
        ],
    ),
    (
        "not_requirement",
        &["not a requirement", "no requirement", "gereksinim değil"],
    ),
    ("clear", &["specific", "açık", "net", "belirgin"]),
    (
        "vague",
        &[
            "unclear",
            "ambiguous",
            "generic",
            "unspecific",
            "belirsiz",
            "muğlak",
            "genel",
        ],
    ),
    ("concrete", &["specific", "clear", "somut", "net"]),
    ("ready", &["hazır"]),
    (
        "needs_work",
        &[
            "needs improvement",
            "needs clarification",
            "needs refinement",
            "partially ready",
            "almost ready",
            "geliştirilmeli",
            "iyileştirilmeli",
            "çalışma gerekli",
            "çalışma gerekiyor",
        ],
    ),
    ("not_ready", &["unready", "blocked", "hazır değil"]),
    ("high", &["critical", "yüksek"]),
    ("medium", &["moderate", "normal", "orta"]),
    ("low", &["minor", "düşük"]),
    (
        "functional",
        &[
            "positive",
            "happy path",
            "fonksiyonel",
            "işlevsel",
            "pozitif",
        ],
    ),
    (
        "negative",
        &["error handling", "invalid input", "negatif", "olumsuz"],
    ),
    ("edge", &["boundary", "corner case", "sınır", "uç durum"]),
    ("security", &["authorization", "güvenlik"]),
    ("performance", &["load", "performans"]),
    ("regression", &["regresyon"]),
    ("component", &["bileşen"]),
    ("priority", &["öncelik"]),
    ("severity", &["önem", "şiddet"]),
    ("labels", &["tags", "etiket"]),
    (
        "link",
        &["linked story", "story link", "missing link", "bağlantı"],
    ),
    ("conflict", &["contradiction", "inconsistency", "çelişki"]),
    ("limit", &["boundary", "threshold", "sınır"]),
    ("term", &["definition", "terminology", "terim"]),
    ("role", &["permission", "authorization", "rol", "yetki"]),
    ("rule", &["business rule", "kural"]),
];

/// The Jira key in what a model wrote for one: "SHOP-1", "shop-1: Register", "[SHOP-1]".
pub fn jira_key(text: &str) -> String {
    static K: OnceLock<Regex> = OnceLock::new();
    let k = K.get_or_init(|| Regex::new(r"\b[A-Z][A-Z0-9_]*-\d+\b").unwrap());
    let t = text.trim().to_uppercase();
    k.find(&t).map(|m| m.as_str().to_string()).unwrap_or(t)
}

/// Which of the allowed words a text means: "Needs Work", "partially covered - no limit", "eksik".
pub fn closest<'a>(allowed: &[&'a str], text: &str) -> Option<&'a str> {
    let t = plain(text);
    if t.is_empty() {
        return None;
    }
    if let Some(a) = allowed.iter().find(|a| same(a, &t)) {
        return Some(a);
    }
    let mut words: Vec<(String, &str)> = vec![];
    for a in allowed {
        words.push((plain(a), a));
        if let Some((_, more)) = SAME_WORDS.iter().find(|(w, _)| w == a) {
            words.extend(more.iter().map(|m| (plain(m), *a)));
        }
    }
    if let Some((_, a)) = words.iter().find(|(w, _)| *w == t) {
        return Some(a);
    }
    // inside a longer text: the longest wins ("not covered" over "covered"); a "not" before a
    // word that has none of its own means something else
    let no = |s: &str| {
        s.starts_with("not") || s.starts_with("no ") || s.contains(" not ") || s.contains("değil")
    };
    let negated = no(&text.trim().to_lowercase());
    words.sort_by_key(|(w, _)| std::cmp::Reverse(w.chars().count()));
    words
        .iter()
        .filter(|(w, _)| w.chars().count() >= 4 && t.contains(w.as_str()))
        .find(|(w, _)| !negated || w.starts_with("no") || w.contains("değil"))
        .map(|(_, a)| *a)
}

fn first_number(s: &str) -> Option<f64> {
    static N: OnceLock<Regex> = OnceLock::new();
    let n = N.get_or_init(|| Regex::new(r"-?\d+(?:[.,]\d+)?").unwrap());
    // the minus of "SHOP-3" or "Group-3" is a dash
    let m = n.find(s)?;
    let t = m.as_str().replace(',', ".");
    let dash = s[..m.start()]
        .chars()
        .last()
        .is_some_and(char::is_alphanumeric);
    t.trim_start_matches(if dash { "-" } else { "" })
        .parse()
        .ok()
}

/// A whole number: 85, "85", "85%", "85/100", "Group 3", 0.85 or "high" for one out of 100.
fn integer(v: &Value, s: &Value) -> Option<Value> {
    let of_100 = s["maximum"].as_f64() == Some(100.0);
    let share = |f: f64| {
        if of_100 && f > 0.0 && f < 1.0 {
            f * 100.0
        } else {
            f
        }
    };
    let n = match v {
        Value::Number(n) => {
            let f = n.as_f64()?;
            // 1.0 where 0.85 is usual is all of it
            if of_100 && n.is_f64() && f == 1.0 {
                100.0
            } else {
                share(f)
            }
        }
        Value::String(t) => match first_number(t) {
            Some(f) => share(f),
            None if of_100 => match closest(
                &["high", "medium", "low", "missing", "covered", "partial"],
                t,
            )? {
                "high" => 85.0,
                "medium" | "partial" => 60.0,
                "low" => 30.0,
                "covered" => 100.0,
                _ => 0.0,
            },
            None => return None,
        },
        Value::Bool(_) | Value::Null | Value::Array(_) => return None,
        Value::Object(o) => return o.values().find_map(|x| integer(x, s)),
    };
    let min = s["minimum"].as_f64().unwrap_or(f64::MIN);
    let max = s["maximum"].as_f64().unwrap_or(f64::MAX);
    Some(json!(n.round().clamp(min, max) as i64))
}

fn boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => Some(n.as_f64()? != 0.0),
        Value::String(t) => {
            let t = t.trim().to_lowercase();
            if t.is_empty() {
                return None;
            }
            Some(
                ["true", "yes", "evet", "y", "1", "doğru", "fully", "tam"]
                    .iter()
                    .any(|w| {
                        t.strip_prefix(w)
                            .is_some_and(|r| !r.starts_with(char::is_alphanumeric))
                    }),
            )
        }
        _ => None,
    }
}

/// A text with our fields as headings or "Name: text" lines, and how many were found.
fn labelled(t: &str, s: &Value) -> Option<(Value, usize)> {
    static H: OnceLock<Regex> = OnceLock::new();
    let head = H.get_or_init(|| {
        Regex::new(r"^\s*(?:#{1,6}\s*|[-*•]\s+)?(?:\d{1,2}[.)]\s*)?[*_]{0,2}([\p{L}][\p{L} _/-]{0,40}?)[*_]{0,2}\s*(:|$)[*_]{0,2}\s*(.*)$").unwrap()
    });
    let props = s["properties"].as_object()?;
    let field = |n: &str| {
        props.keys().find(|p| same(p, n)).or_else(|| {
            props
                .keys()
                .find(|p| other_names(p).iter().any(|x| plain(x) == plain(n)))
        })
    };
    let mut out: Vec<(String, String)> = vec![];
    for l in t.lines() {
        let named = head.captures(l).and_then(|c| {
            // without a colon only a line that is marked as a heading
            let marked = l.trim_start().starts_with(['#', '*', '_']);
            let ok = &c[2] == ":" || marked;
            let p = field(&c[1]).filter(|p| ok && !out.iter().any(|(x, _)| x == *p))?;
            Some((p.clone(), c[3].to_string()))
        });
        match (named, out.last_mut()) {
            (Some(n), _) => out.push(n),
            (None, Some((_, text))) => {
                text.push('\n');
                text.push_str(l);
            }
            (None, None) => {}
        }
    }
    let n = out.len();
    let o: Map<String, Value> = out.into_iter().map(|(k, v)| (k, json!(v.trim()))).collect();
    (n > 0).then_some((Value::Object(o), n))
}

/// An example of the form of an answer, for a model that got it wrong.
pub fn outline(schema: &Value) -> Value {
    let (s, _) = not_null(schema);
    if let Some(a) = s["enum"].as_array() {
        let words: Vec<&str> = a
            .iter()
            .filter_map(Value::as_str)
            .filter(|w| !w.is_empty())
            .collect();
        return json!(words.join(" | "));
    }
    match type_of(s) {
        "object" => s["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), outline(v)))
            .collect::<Map<_, _>>()
            .into(),
        "array" => json!([outline(&s["items"])]),
        "integer" | "number" => json!(0),
        "boolean" => json!(true),
        _ => json!("…"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::json_schema_for;
    use crate::models::{GapAnalysis, ProjectBrief};
    use crate::review::FieldReview;
    use crate::verify::Verdicts;

    fn got<T: DeserializeOwned + schemars::JsonSchema>(text: &str) -> Read<T> {
        read(text, &json_schema_for::<T>()).unwrap_or_else(|e| panic!("{e:?}: {text}"))
    }

    #[test]
    fn thoughts_before_the_answer_are_no_answer() {
        for t in [
            "<think>{\"summary\": \"wrong\"}</think>{\"summary\": \"right\"}",
            "{\"summary\": \"wrong\"} hmm</think>\n{\"summary\": \"right\"}",
            "[THINK]{\"summary\": \"wrong\"}[/THINK]```json\n{\"summary\": \"right\"}\n```",
            "First idea: {\"summary\": \"wrong\"}. Better: {\"summary\": \"right\"}",
        ] {
            assert_eq!(got::<ProjectBrief>(t).value.summary, "right", "{t}");
        }
    }

    #[test]
    fn a_text_that_talks_about_json_is_not_changed() {
        let t =
            json!({"summary": "Sends {\"id\": 1} and <think>tags</think>", "modules": ["a, b"]});
        let b = got::<ProjectBrief>(&t.to_string()).value;
        assert_eq!(b.summary, "Sends {\"id\": 1} and <think>tags</think>");
        assert_eq!(b.modules, ["a, b"]);
    }

    #[test]
    fn one_story_in_any_form() {
        let test =
            r#"{"title": "T", "covers": "S-1", "steps": [{"action": "a", "expected": "b"}]}"#;
        for t in [
            // as asked for
            format!(
                r#"{{"stories": [{{"key": "S-1", "coverage_score": 85, "missing_scenarios": ["m"], "suggested_tests": [{test}]}}]}}"#
            ),
            // the entry alone, or in a list
            format!(
                r#"{{"key": "S-1", "coverage_score": 85, "missing_scenarios": ["m"], "suggested_tests": [{test}]}}"#
            ),
            format!(
                r#"[{{"key": "S-1", "coverage_score": 0.85, "missing_scenarios": "m", "suggested_tests": {test}}}]"#
            ),
            // by its key, with other names and values
            format!(
                r#"{{"S-1": {{"coverageScore": "85%", "gaps": ["m"], "test_cases": [{test}]}}}}"#
            ),
            format!(
                r#"{{"result": {{"stories": {{"S-1": {{"Coverage Score": "85/100", "missing_scenarios": "- m", "suggested_tests": [{test}]}}}}}}}}"#
            ),
        ] {
            let r = got::<GapAnalysis>(&t);
            let [s] = r.value.stories.as_slice() else {
                panic!("{t}")
            };
            assert_eq!((s.key.as_str(), s.coverage_score), ("S-1", 85), "{t}");
            assert_eq!(s.missing_scenarios, ["m"], "{t}");
            assert_eq!(s.suggested_tests[0].steps[0].expected, "b", "{t}");
            assert_eq!(r.end, End::Complete);
        }
    }

    #[test]
    fn an_answer_that_ends_in_the_middle_keeps_its_whole_entries() {
        let t = r#"{"stories": [{"key": "S-1", "coverage_score": 40}, {"key": "S-2", "coverage_score": 5"#;
        let r = got::<GapAnalysis>(t);
        assert_eq!(r.end, End::SomeMissing);
        assert_eq!(r.value.stories.len(), 1);
        // the only entry is kept as far as it goes, and marked as such
        let t =
            r#"{"stories": [{"key": "S-1", "coverage_score": 40, "missing_scenarios": ["one", "tw"#;
        let r = got::<GapAnalysis>(t);
        assert_eq!(r.end, End::Partial);
        assert_eq!(r.value.stories[0].missing_scenarios[0], "one");
    }

    #[test]
    fn what_cannot_be_read_says_why() {
        let schema = json_schema_for::<GapAnalysis>();
        let e = read::<GapAnalysis>("Everything looks good.", &schema).unwrap_err();
        assert!(e.why.contains("no JSON") && !e.cut);
        let e = read::<GapAnalysis>(r#"{"answer": 42}"#, &schema).unwrap_err();
        assert!(e.why.contains("none of the expected fields"), "{}", e.why);
        // the schema sent back is no answer
        assert!(read::<GapAnalysis>(&schema.to_string(), &schema).is_err());
        assert!(read::<GapAnalysis>("", &schema).is_err());
    }

    #[test]
    fn fixed_words_in_other_words() {
        let t = r#"{"ncrs": [{"key": "N-1", "root_cause": "Clear", "corrective_action": "Vague - only a reminder",
            "addresses_root_cause": "No", "reason": "r"},
            {"key": "N-2", "root_cause": "eksik", "corrective_action": "not specified", "addresses_root_cause": "yes", "reason": "r"}]}"#;
        let v = got::<Verdicts>(t).value.ncrs;
        assert_eq!(
            (v[0].root_cause.as_str(), v[0].corrective_action.as_str()),
            ("clear", "vague")
        );
        assert!(!v[0].addresses_root_cause && v[1].addresses_root_cause);
        assert_eq!(
            (v[1].root_cause.as_str(), v[1].corrective_action.as_str()),
            ("missing", "missing")
        );
    }

    #[test]
    fn a_suggestion_without_a_confidence_is_still_one() {
        let t = r#"{"issues": [{"key": "A-1", "suggestions": [{"field": "Labels", "suggested": ["a", "b"], "reason": "r"}]}]}"#;
        let r = got::<FieldReview>(t).value;
        let f = &r.issues[0].suggestions[0];
        assert_eq!((f.field.as_str(), f.suggested.as_str()), ("labels", "a, b"));
        assert!(f.confidence >= 50);
    }

    #[test]
    fn entries_written_by_what_is_said_of_them() {
        use crate::portfolio::groups::Places;
        let of = |t: &str| -> Vec<(u32, String)> {
            let l = got::<Places>(t).value.items.into_iter();
            l.map(|p| (p.n, p.group)).collect()
        };
        let want = [(1, "G1".to_string()), (4, "G1".into()), (2, "G2".into())];
        for t in [
            r#"{"items": [{"n": 1, "group": "G1"}, {"n": 4, "group": "G1"}, {"n": 2, "group": "G2"}]}"#,
            r#"{"items": [{"group": "G1", "n": [1, 4]}, {"group": "G2", "n": 2}]}"#,
            r#"{"items": [{"group": "G1", "n": [1, 4]}, {"group": "G2", "n": [2]}]}"#,
            r#"{"G1": [1, 4], "G2": [2]}"#,
            r#"{"items": {"G1": [1, 4], "G2": [2]}}"#,
        ] {
            assert_eq!(of(t), want, "{t}");
        }
        // by its number
        assert_eq!(
            of(r#"{"1": "G1", "2": "G2"}"#),
            [(1, "G1".into()), (2, "G2".into())]
        );
    }

    #[test]
    fn keys_and_numbers_in_a_text() {
        assert_eq!(jira_key("shop-12: Register"), "SHOP-12");
        assert_eq!(jira_key("[SHOP-12]"), "SHOP-12");
        assert_eq!(jira_key(" none "), "NONE");
        assert_eq!(first_number("Group-3"), Some(3.0));
        assert_eq!(
            closest(&["covered", "partial", "missing"], "Not covered"),
            Some("missing")
        );
    }

    #[test]
    fn long_nonsense_is_read_quickly() {
        let t0 = std::time::Instant::now();
        let schema = json_schema_for::<GapAnalysis>();
        for t in [
            "{".repeat(20_000),
            "[{\"a\":".repeat(5_000),
            "\"{'".repeat(20_000),
            format!("{{\"stories\": \"{}", "word { [ ".repeat(20_000)),
        ] {
            let _ = read::<GapAnalysis>(&t, &schema);
        }
        assert!(t0.elapsed().as_secs() < 20, "{:?}", t0.elapsed());
    }
}
