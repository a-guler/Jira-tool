//! The likely answers to a question, for the user to select from, whatever way a model writes
//! them: a list, objects, by letter, or all in one text ("a) Yes b) No", "Yes | No").
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::answer::plain;

/// Parts of a field name that stand for likely answers: "suggested_answers", "olası cevaplar".
const NAMES: &[&str] = &[
    "option",
    "answer",
    "choice",
    "alternative",
    "suggest",
    "seçenek",
    "cevap",
    "yanıt",
    "öneri",
    "alternatif",
];

/// Whether a field with this name holds likely answers.
pub fn is_name(name: &str) -> bool {
    let n = plain(name);
    NAMES.iter().any(|w| n.contains(w))
}

/// "option_1", "Answer B": the name of one of several likely answers.
fn is_numbered(name: &str) -> bool {
    static N: OnceLock<Regex> = OnceLock::new();
    let n = N.get_or_init(|| Regex::new(r"^(.*?)[\s_-]*(?:\d{1,2}|[A-Ha-h])$").unwrap());
    n.captures(name)
        .is_some_and(|c| is_name(&c[1]) || c[1].is_empty())
}

/// The likely answers in an entry that has no field `options`.
pub fn find(o: &Map<String, Value>, used: &dyn Fn(&str) -> bool) -> Vec<String> {
    let free = || o.iter().filter(|(k, _)| !used(k));
    let single: Vec<&Value> = free()
        .filter(|(k, v)| is_name(k) && is_numbered(k) && !v.is_array() && !v.is_object())
        .map(|(_, v)| v)
        .collect();
    if single.len() > 1 {
        return read(&Value::Array(single.into_iter().cloned().collect()));
    }
    free()
        .filter(|(k, v)| is_name(k) && (v.is_array() || v.is_object() || v.is_string()))
        .map(|(_, v)| read(v))
        .max_by_key(Vec::len)
        .unwrap_or_default()
}

/// The likely answers in a value.
pub fn read(v: &Value) -> Vec<String> {
    let mut all = match v {
        Value::Array(a) => {
            let flat = a.iter().flat_map(|x| match x {
                Value::Array(_) => read(x),
                x => one(x).into_iter().collect(),
            });
            let mut l: Vec<String> = flat.collect();
            // all of them in one text
            if let [t] = l.as_slice() {
                l = split(t, false);
            }
            l
        }
        Value::Object(o) => keyed(o),
        Value::String(t) if is_nothing(t) => vec![],
        Value::String(t) => split(t, true),
        Value::Null | Value::Bool(_) => vec![],
        v => one(v).into_iter().collect(),
    };
    // only when each has one: "10. floor" alone is an answer
    if all.len() > 1 && all.iter().all(|t| marker().is_match(t)) {
        all.iter_mut()
            .for_each(|t| *t = marker().replace(t, "").into_owned());
    }
    let mut out: Vec<String> = vec![];
    for t in all {
        let t = t
            .trim()
            .trim_matches(['"', '*', '`', '“', '”'])
            .trim()
            .to_string();
        if plain(&t).is_empty() || out.iter().any(|x| plain(x) == plain(&t)) {
            continue;
        }
        out.push(t);
    }
    if let [t] = out.as_slice() {
        if is_nothing(t) {
            return vec![];
        }
    }
    out
}

/// Words for "no answers" when nothing else is there.
fn is_nothing(t: &str) -> bool {
    ["", "none", "null", "na", "nil", "yok"].contains(&plain(t).as_str())
}

/// "A) ", "(b) ", "1. ", "- ", "Option 2: " before an answer.
fn marker() -> &'static Regex {
    static M: OnceLock<Regex> = OnceLock::new();
    M.get_or_init(|| {
        Regex::new(
            r"(?x)^\s*(?:
              (?i:option|answer|choice|seçenek|cevap|yanıt)\s*(?:[A-Ha-h]|\d{1,2})\s*[:.)–-]\s*
              | \(?(?:[A-Ha-h]|\d{1,2})\)\s*
              | (?:[A-Ha-h]|\d{1,2})[.:]\s+
              | [-*•–]\s+
            )",
        )
        .unwrap()
    })
}

/// One answer.
fn one(v: &Value) -> Option<String> {
    let o = match v {
        Value::String(t) => return Some(t.clone()),
        Value::Number(n) => return Some(n.to_string()),
        Value::Bool(b) => return Some(if *b { "Yes" } else { "No" }.into()),
        Value::Object(o) => o,
        _ => return None,
    };
    let text = |v: &Value| v.as_str().map(str::trim).map(String::from);
    // {"label": "A", "text": "Yes"}: a letter or a number is no answer
    let says = |t: &String| t.chars().count() > 1 && !t.chars().all(|c| c.is_ascii_digit());
    let named = |names: &[&str]| {
        names.iter().find_map(|n| {
            let (_, v) = o.iter().find(|(k, _)| plain(k) == *n)?;
            text(v).filter(says)
        })
    };
    let short = named(&[
        "text", "option", "answer", "choice", "value", "label", "name", "title", "content",
        "seçenek", "cevap", "yanıt", "metin",
    ])
    .or_else(|| {
        o.iter()
            .filter(|(k, _)| is_name(k))
            .find_map(|(_, v)| text(v).filter(says))
    });
    let more = named(&["description", "detail", "açıklama"]);
    match (short, more) {
        (Some(s), Some(m)) if s != m && s.chars().count() + m.chars().count() <= 120 => {
            Some(format!("{s}: {m}"))
        }
        (Some(s), _) | (None, Some(s)) => Some(s),
        (None, None) => o.values().find_map(|v| text(v).filter(says)),
    }
}

/// Answers written as an object: {"A": "Yes", "B": "No"}, {"items": […]}, {"Yes": "at any time"}.
fn keyed(o: &Map<String, Value>) -> Vec<String> {
    if let (1, Some(v @ Value::Array(_))) = (o.len(), o.values().next()) {
        return read(v);
    }
    let numbered = o.keys().all(|k| is_numbered(k));
    let entry = |(k, v): (&String, &Value)| match v {
        v if numbered => one(v),
        Value::String(t) if !t.trim().is_empty() => Some(format!("{k}: {}", t.trim())),
        _ => Some(k.clone()),
    };
    // one answer as an object
    if !numbered
        && o.keys()
            .any(|k| ["text", "label", "value"].contains(&plain(k).as_str()))
    {
        return one(&Value::Object(o.clone())).into_iter().collect();
    }
    o.iter().filter_map(entry).collect()
}

/// Several answers in one text. `whole`: the text is all there is, so commas separate them too.
fn split(t: &str, whole: bool) -> Vec<String> {
    let several = |l: Vec<&str>| {
        let l: Vec<String> = l
            .into_iter()
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
        (l.len() > 1).then_some(l)
    };
    if t.trim_start().starts_with(['[', '{']) {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            return read(&v);
        }
    }
    if let Some(l) = several(t.lines().collect()) {
        return l;
    }
    static I: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (inline, or) = I.get_or_init(|| {
        (
            Regex::new(r"(?:^|\s)(?:\(?(?:[A-Ha-h]|\d)\)|(?:[A-Ha-h]|\d)\.)\s+").unwrap(),
            Regex::new(r"(?i),?\s+(?:or|veya|ya da)\s+").unwrap(),
        )
    });
    let at: Vec<_> = inline.find_iter(t.trim()).collect();
    if at.len() > 1 && at[0].start() == 0 {
        return inline
            .split(t.trim())
            .map(|x| x.trim().trim_end_matches([',', ';']).to_string())
            .filter(|x| !x.is_empty())
            .collect();
    }
    for by in ["|", ";", " / "] {
        if let Some(l) = several(t.split(by).collect()) {
            return l;
        }
    }
    if whole {
        if !t.trim().contains(' ') {
            if let Some(l) = several(t.split('/').collect()) {
                return l;
            }
        }
        let commas = or.replace_all(t, ", ");
        let short = |l: &Vec<String>| l.iter().all(|x| x.split_whitespace().count() <= 3);
        if let Some(l) = several(commas.split(',').collect()).filter(short) {
            return l;
        }
    }
    vec![t.trim().to_string()]
}

#[cfg(test)]
mod tests {
    use crate::ai::json_schema_for;
    use crate::knowledge::Questions;

    fn options(fields: &str) -> Vec<String> {
        let t = format!(
            r#"{{"questions": [{{"question": "Can a code be used twice?", "why": "w",
            "stories": ["SHOP-4"], {fields}, "kind": "rule", "importance": "high"}}]}}"#
        );
        let r = crate::answer::read::<Questions>(&t, &json_schema_for::<Questions>());
        let mut q = r.unwrap().value.questions;
        assert_eq!(q.len(), 1, "{fields}");
        let q = q.remove(0);
        assert_eq!(
            (q.question.as_str(), q.why.as_str(), q.kind.as_str()),
            ("Can a code be used twice?", "w", "rule"),
            "{fields}"
        );
        assert_eq!(q.stories, ["SHOP-4"], "{fields}");
        q.options
    }

    #[test]
    fn likely_answers_in_every_form() {
        for f in [
            r#""options": ["Yes", "No"]"#,
            r#""possible_answers": ["Yes", "No"]"#,
            r#""suggested_answers": ["Yes", "No"]"#,
            r#""likelyAnswers": ["Yes", "No"]"#,
            r#""answer_options": ["Yes", "No"]"#,
            r#""suggestions": ["Yes", "No"]"#,
            r#""alternatives": ["Yes", "No"]"#,
            r#""answer": ["Yes", "No"]"#,
            r#""olası_cevaplar": ["Yes", "No"]"#,
            r#""olası yanıtlar": ["Yes", "No"]"#,
            r#""Önerilen Cevaplar": ["Yes", "No"]"#,
            r#""options": [], "suggested_answers": ["Yes", "No"]"#,
            r#""options": [{"label": "A", "text": "Yes"}, {"label": "B", "text": "No"}]"#,
            r#""options": [{"option": "Yes"}, {"option": "No"}]"#,
            r#""options": [{"id": 1, "answer": "Yes"}, {"id": 2, "answer": "No"}]"#,
            r#""options": {"A": "Yes", "B": "No"}"#,
            r#""options": {"option_1": "Yes", "option_2": "No"}"#,
            r#""options": {"items": ["Yes", "No"]}"#,
            r#""options": ["A) Yes", "B) No"]"#,
            r#""options": ["1. Yes", "2. No"]"#,
            r#""options": ["Option A: Yes", "Option B: No"]"#,
            r#""options": ["**Yes**", "**No**"]"#,
            r#""options": [true, false]"#,
            r#""options": [["Yes"], ["No"]]"#,
            r#""options": "Yes, No""#,
            r#""options": "Yes or No""#,
            r#""options": "Yes/No""#,
            r#""options": "Yes / No""#,
            r#""options": "Yes | No""#,
            r#""options": "(a) Yes (b) No""#,
            r#""options": "- Yes\n- No""#,
            r#""options": "[\"Yes\", \"No\"]""#,
            r#""options": ["Yes; No"]"#,
            r#""option_1": "Yes", "option_2": "No""#,
            r#""option_a": "Yes", "option_b": "No""#,
            r#""answerA": "Yes", "answerB": "No""#,
        ] {
            assert_eq!(options(f), ["Yes", "No"], "{f}");
        }
    }

    #[test]
    fn answers_stay_whole() {
        let l = options(r#""options": ["Yes, on every channel", "5 km/h", "10. floor", "None"]"#);
        assert_eq!(l, ["Yes, on every channel", "5 km/h", "10. floor", "None"]);
        let l = options(
            r#""options": [{"label": "Yes", "description": "at any time"}, {"label": "No", "description": "once"}]"#,
        );
        assert_eq!(l, ["Yes: at any time", "No: once"]);
        let l = options(r#""options": {"Yes": "at any time", "No": "once"}"#);
        assert_eq!(l, ["No: once", "Yes: at any time"]);
        let l = options(r#""options": "Only once per order, also with sale prices""#);
        assert_eq!(l, ["Only once per order, also with sale prices"]);
    }

    #[test]
    fn nothing_is_nothing() {
        for f in [
            r#""options": []"#,
            r#""options": null"#,
            r#""options": "N/A""#,
            r#""options": ["-"]"#,
            r#""answered": false"#,
            r#""note": "x""#,
        ] {
            assert!(options(f).is_empty(), "{f}");
        }
    }
}
