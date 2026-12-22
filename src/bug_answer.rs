//! The AI's bug report, read whatever way the model wrote it. Models differ: some use other names
//! for the fields, write a list as one text, or put the whole report, with headings, into the
//! summary or a description. The fields are found again here; what the model left out is filled
//! in from the test ([`fill_in`]).
use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::analyzer::clip;
use crate::answer::{self, End, Read, Unread};
use crate::bugs::BugDraft;
use crate::models::TestStep;

/// [`BugDraft`] as the AI wrote it.
pub struct BugAnswer(pub BugDraft);

impl JsonSchema for BugAnswer {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        BugDraft::schema_name()
    }
    fn json_schema(g: &mut schemars::SchemaGenerator) -> schemars::Schema {
        BugDraft::json_schema(g)
    }
}

impl BugAnswer {
    /// How much of a report there is.
    fn filled(&self) -> usize {
        let d = &self.0;
        let texts = [&d.expected, &d.actual, &d.environment, &d.severity];
        texts.iter().filter(|t| !t.is_empty()).count()
            + usize::from(!d.steps.is_empty())
            + usize::from(!d.reason.is_empty())
    }

    /// The report in a model's answer. Read with this module's own names and headings, as the
    /// general reading would take steps written as objects or a text with headings apart.
    pub fn from_answer(text: &str, schema: &Value) -> Result<Read<Self>, Unread> {
        let mut keys = BTreeSet::new();
        answer::schema_keys(schema, &mut keys);
        let mut best: Option<Read<Self>> = None;
        let mut take = |value: Self, end: End| {
            if best
                .as_ref()
                .is_none_or(|b| value.filled() > b.value.filled())
            {
                best = Some(Read { value, end });
            }
        };
        for (mut v, end) in answer::candidates(text, &keys) {
            crate::ai::fix_mixed_quotes(&mut v, &keys);
            let mut open = vec![(&v, 0)];
            while let Some((v, depth)) = open.pop() {
                if let Some(d) = read(v) {
                    take(Self(d), end);
                }
                // a report inside another object or list
                if depth < 3 {
                    match v {
                        Value::Object(o) => open.extend(o.values().map(|x| (x, depth + 1))),
                        Value::Array(a) => open.extend(a.iter().map(|x| (x, depth + 1))),
                        _ => {}
                    }
                }
            }
        }
        let why = match answer::read::<Self>(text, schema) {
            Ok(r) => {
                take(r.value, r.end);
                None
            }
            Err(e) => Some(e),
        };
        // no JSON: a report with headings, but not a sentence about one
        if best.is_none() {
            let t = answer::thoughtless(text);
            let whole = serde_json::json!({ "summary": t.trim() });
            if let Some(value) = read(&whole).map(Self).filter(|d| d.filled() > 1) {
                let end = End::Complete;
                return Ok(Read { value, end });
            }
        }
        best.ok_or_else(|| {
            why.unwrap_or(Unread {
                why: "no report in the answer".into(),
                cut: false,
            })
        })
    }
}

impl<'de> Deserialize<'de> for BugAnswer {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        read(&v)
            .map(BugAnswer)
            .ok_or_else(|| serde::de::Error::custom("the report needs a summary"))
    }
}

/// The report's fields, and the names models and people give them (compared without case, spaces
/// and marks). The first name is ours.
const NAMES: [(&str, &[&str]); 9] = [
    (
        "summary",
        &[
            "summary",
            "title",
            "özet",
            "başlık",
            "bug summary",
            "bug title",
            "ncr title",
        ],
    ),
    (
        "steps",
        &[
            "steps",
            "steps to reproduce",
            "reproduction steps",
            "repro steps",
            "test steps",
            "adımlar",
            "adimlar",
            "yeniden üretme adımları",
            "tekrar üretme adımları",
            "tekrarlama adımları",
            "test adımları",
            "hata adımları",
        ],
    ),
    (
        "expected",
        &[
            "expected",
            "expected result",
            "expected results",
            "expected behavior",
            "expected behaviour",
            "beklenen",
            "beklenen sonuç",
            "beklenen davranış",
            "beklenen durum",
        ],
    ),
    (
        "actual",
        &[
            "actual",
            "actual result",
            "actual results",
            "actual behavior",
            "actual behaviour",
            "observed result",
            "observed behavior",
            "gerçekleşen",
            "gerçekleşen sonuç",
            "gerçekleşen davranış",
            "gerçekleşen durum",
            "gerçek sonuç",
            "gözlenen sonuç",
            "gözlemlenen sonuç",
            "mevcut durum",
        ],
    ),
    (
        "environment",
        &["environment", "test environment", "ortam", "test ortamı"],
    ),
    (
        "severity",
        &["severity", "önem", "önem derecesi", "şiddet", "ciddiyet"],
    ),
    ("priority", &["priority", "öncelik"]),
    (
        "components",
        &["components", "component", "bileşenler", "bileşen"],
    ),
    (
        "reason",
        &[
            "reason",
            "severity reason",
            "reason for severity",
            "gerekçe",
            "neden",
        ],
    ),
];

/// A name without case, spaces and marks: "Steps to Reproduce", "steps_to_reproduce" and
/// "stepsToReproduce" are the same.
fn plain(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn field_of(name: &str) -> Option<&'static str> {
    let n = plain(name);
    NAMES
        .iter()
        .find(|(_, all)| all.iter().any(|a| plain(a) == n))
        .map(|(f, _)| *f)
}

/// A value as text.
fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Array(a) => {
            let parts: Vec<String> = a.iter().map(text).filter(|s| !s.is_empty()).collect();
            parts.join("\n")
        }
        Value::Object(o) => ["name", "value", "text", "description"]
            .iter()
            .find_map(|k| o.get(*k).map(text).filter(|s| !s.is_empty()))
            .unwrap_or_default(),
        v => v.to_string(),
    }
}

/// A value as steps, one action each.
fn steps(v: &Value) -> Vec<String> {
    let one = |v: &Value| match v {
        Value::Object(o) => {
            let get = |names: &[&str]| {
                names
                    .iter()
                    .find_map(|k| o.get(*k).map(text).filter(|s| !s.is_empty()))
                    .unwrap_or_default()
            };
            let mut action = get(&["action", "step", "description", "text", "name"]);
            // {"step": 1, "description": …}: the number is not the action
            if action.parse::<f64>().is_ok() {
                action = get(&["description", "text", "name"]);
            }
            match get(&["data", "test_data", "testData"]) {
                d if d.is_empty() || action.is_empty() => action,
                d => format!("{action} ({d})"),
            }
        }
        v => without_marker(&text(v)).to_string(),
    };
    match v {
        Value::Array(a) => a.iter().map(one).filter(|s| !s.is_empty()).collect(),
        Value::Object(_) => vec![one(v)].into_iter().filter(|s| !s.is_empty()).collect(),
        v => step_lines(&text(v)),
    }
}

/// "1. Open", "- Open" and "# Open" without the number or bullet.
fn without_marker(s: &str) -> &str {
    static M: OnceLock<Regex> = OnceLock::new();
    let m = M.get_or_init(|| {
        Regex::new(r"^\s*(?:(?i:step|adım)\s*\d+\s*[:.)-]|\d{1,2}\s*[.)]|[-*#•]+)\s+").unwrap()
    });
    let s = s.trim();
    m.find(s).map_or(s, |x| s[x.end()..].trim())
}

/// The steps in a text: one a line, or numbered on the same line.
fn step_lines(t: &str) -> Vec<String> {
    static N: OnceLock<Regex> = OnceLock::new();
    let numbered = N.get_or_init(|| Regex::new(r"(?:^|\s)(\d{1,2})[.)]\s+").unwrap());
    let lines: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
    if let [line] = lines[..] {
        // 1. … 2. … 3. …, counted from 1: "version 2. of" is not a step
        let at: Vec<(usize, usize)> = numbered
            .captures_iter(line)
            .filter_map(|c| {
                let m = c.get(0)?;
                Some((m.start(), m.end(), c[1].parse::<usize>().ok()?))
            })
            .scan(1, |next, (a, b, n)| {
                let is = n == *next;
                *next += is as usize;
                Some(is.then_some((a, b)))
            })
            .flatten()
            .collect();
        if at.len() > 1 {
            return at
                .iter()
                .enumerate()
                .map(|(i, (_, b))| {
                    let end = at.get(i + 1).map_or(line.len(), |x| x.0);
                    line[*b..end].trim().to_string()
                })
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    lines
        .iter()
        .map(|l| without_marker(l).to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// A report written as one text with headings ("Steps: … Expected result: …"), cut into its
/// fields. What stands before the first heading is the summary. None: no such headings.
fn sections(t: &str) -> Option<BugDraft> {
    static H: OnceLock<Regex> = OnceLock::new();
    let heads = H.get_or_init(|| {
        let mut names: Vec<String> = NAMES
            .iter()
            .flat_map(|(_, all)| all.iter())
            .map(|n| regex::escape(n).replace(' ', r"[\s_]+"))
            .collect();
        // the longest first: "expected result" before "expected"
        names.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
        let alt = names.join("|");
        // with a colon anywhere, or alone on a line that is marked as a heading
        Regex::new(&format!(
            r#"(?im)(?:^|[\s,;|"'*_])(?:h\d\.\s*)?[#*_"']*[ \t]*({alt})[ \t]*[*_"']*[ \t]*[:：][*_]*|^[ \t]*(?:h\d\.|\#+|\*+|_+)[ \t]*({alt})[ \t]*[*_]*[ \t]*$"#
        ))
        .unwrap()
    });
    // some models write the new lines of a text as \n
    let t = if t.contains('\n') {
        t.to_string()
    } else {
        t.replace("\\n", "\n")
    };
    let mut parts: Vec<(&'static str, String)> = vec![];
    let (mut name, mut from) = ("summary", 0);
    for c in heads.captures_iter(&t) {
        let m = c.get(0)?;
        let found = c.get(1).or_else(|| c.get(2))?;
        parts.push((name, t[from..m.start()].to_string()));
        name = field_of(found.as_str())?;
        from = m.end();
    }
    parts.push((name, t[from..].to_string()));
    let trim = |s: &str| {
        s.trim()
            .trim_matches(['*', '_', '"', '\'', ',', '{', '}'])
            .trim()
            .to_string()
    };
    let of = |f: &str| -> String {
        parts
            .iter()
            .filter(|(n, _)| *n == f)
            .map(|(_, s)| trim(s))
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    let d = BugDraft {
        summary: of("summary").trim_start_matches(['#', ' ']).to_string(),
        steps: step_lines(&of("steps")),
        expected: of("expected"),
        actual: of("actual"),
        environment: of("environment"),
        severity: of("severity"),
        priority: of("priority"),
        components: names_in(&of("components")),
        reason: of("reason"),
    };
    let main = [
        !d.steps.is_empty(),
        !d.expected.is_empty(),
        !d.actual.is_empty(),
    ];
    (main.iter().filter(|x| **x).count() >= 2).then_some(d)
}

fn names_in(t: &str) -> Vec<String> {
    t.split([',', ';', '\n'])
        .map(|c| without_marker(c).to_string())
        .filter(|c| !c.is_empty())
        .collect()
}

/// The report in an answer. None: nothing that could be its summary.
fn read(v: &Value) -> Option<BugDraft> {
    let o = v.as_object()?;
    let mut d = BugDraft::default();
    for (k, x) in o {
        let Some(f) = field_of(k) else { continue };
        let set = |to: &mut String| {
            if to.is_empty() {
                *to = text(x);
            }
        };
        match f {
            "summary" => set(&mut d.summary),
            "steps" if d.steps.is_empty() => d.steps = steps(x),
            "expected" => set(&mut d.expected),
            "actual" => set(&mut d.actual),
            "environment" => set(&mut d.environment),
            "severity" => set(&mut d.severity),
            "priority" => set(&mut d.priority),
            "components" if d.components.is_empty() => {
                d.components = match x {
                    Value::Array(a) => a.iter().map(text).filter(|s| !s.is_empty()).collect(),
                    x => names_in(&text(x)),
                }
            }
            "reason" => set(&mut d.reason),
            _ => {}
        }
    }
    // the report as one text: in the summary, or in a description next to it
    if d.steps.is_empty() && d.expected.is_empty() && d.actual.is_empty() {
        let inside = sections(&d.summary).map(|s| (true, s)).or_else(|| {
            let t = text(o.get("description").or_else(|| o.get("body"))?);
            sections(&t).map(|s| (false, s))
        });
        if let Some((in_summary, s)) = inside {
            if (in_summary && !s.summary.is_empty()) || d.summary.is_empty() {
                d.summary = s.summary;
            }
            (d.steps, d.expected, d.actual) = (s.steps, s.expected, s.actual);
            let set = |to: &mut String, from: String| {
                if to.is_empty() {
                    *to = from;
                }
            };
            set(&mut d.environment, s.environment);
            set(&mut d.severity, s.severity);
            set(&mut d.priority, s.priority);
            set(&mut d.reason, s.reason);
            if d.components.is_empty() {
                d.components = s.components;
            }
        }
    }
    d.summary = one_line(&d.summary);
    (!d.summary.is_empty()).then_some(d)
}

fn one_line(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The value Jira knows that the AI means: the same without case, or the only one named in what
/// it wrote ("2 - Major" for "2"). Empty: none.
pub fn known_value(v: &str, known: &[String]) -> String {
    let v = v.trim();
    if known.is_empty() {
        return v.to_string();
    }
    let low = v.to_lowercase();
    if let Some(k) = known.iter().find(|k| k.trim().to_lowercase() == low) {
        return k.clone();
    }
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).collect();
    let mut named = known.iter().filter(|k| {
        let k = k.trim().to_lowercase();
        words.contains(&k.as_str())
    });
    match (named.next(), named.next()) {
        (Some(k), None) => k.clone(),
        _ => String::new(),
    }
}

/// A title is at most this long; a longer one is the model's whole report.
const TITLE: usize = 120;

/// Fill in what the AI left out from the test and the tester's words. `failed`: the step that
/// failed, from 1 (0: not said). Returns the fields filled in, for the tester to check.
pub fn fill_in(
    d: &mut BugDraft,
    test_steps: &[TestStep],
    failed: usize,
    happened: &str,
    environment: &str,
) -> Vec<&'static str> {
    let mut filled = vec![];
    let upto = match failed {
        0 => test_steps.len(),
        n => n.min(test_steps.len()),
    };
    let done = &test_steps[..upto];
    if d.steps.is_empty() {
        d.steps = done
            .iter()
            .filter(|s| !s.action.trim().is_empty())
            .map(|s| match s.data.trim() {
                "" => one_line(&s.action),
                data => one_line(&format!("{} ({data})", s.action)),
            })
            .collect();
        if !d.steps.is_empty() {
            filled.push("steps");
        }
    }
    if d.expected.is_empty() {
        // of the failed step, else the last one that says what to expect
        let of = |s: &&TestStep| !s.expected.trim().is_empty();
        let from = match failed {
            0 => done.iter().rev().find(of),
            _ => done.last().filter(|s| of(s)),
        };
        if let Some(s) = from {
            d.expected = s.expected.trim().to_string();
            filled.push("expected");
        }
    }
    if d.actual.is_empty() {
        d.actual = happened.trim().to_string();
        filled.push("actual");
    }
    if d.environment.is_empty() {
        d.environment = environment.trim().to_string();
    }
    if !filled.is_empty() && d.summary.chars().count() > TITLE {
        d.summary = title_of(&d.summary);
        filled.push("summary");
    }
    filled
}

/// The first sentence of a text, as a title.
pub(crate) fn title_of(t: &str) -> String {
    let first = t.split_inclusive(['.', '!', '?', ';']).next().unwrap_or(t);
    let n = first.chars().count();
    if (15..=TITLE).contains(&n) {
        return first.trim_end_matches(['.', ';', ' ']).to_string();
    }
    let mut out = String::new();
    for w in t.split_whitespace() {
        if out.chars().count() + w.chars().count() >= TITLE {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    if out.is_empty() {
        clip(t, TITLE)
    } else {
        format!("{out}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_matched_to_jiras_own() {
        let v = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let sev = v(&["1", "2", "3"]);
        for (said, is) in [
            ("2", "2"),
            ("2 - Major", "2"),
            ("Severity 2", "2"),
            ("12", ""),
            ("1 or 2", ""),
            ("", ""),
        ] {
            assert_eq!(known_value(said, &sev), is, "{said}");
        }
        let prio = v(&["Highest", "High", "Low"]);
        assert_eq!(known_value("high", &prio), "High");
        assert_eq!(known_value("High (blocks the release)", &prio), "High");
        assert_eq!(known_value("Urgent", &prio), "");
        assert_eq!(known_value("Urgent", &[]), "Urgent");
    }

    #[test]
    fn steps_are_cut_and_unnumbered() {
        assert_eq!(
            step_lines("1. Open 2. Click 3. Wait"),
            ["Open", "Click", "Wait"]
        );
        assert_eq!(
            step_lines("Open version 2. of the page"),
            ["Open version 2. of the page"]
        );
        assert_eq!(
            step_lines("Step 1: Open\n\n- Click\n# Wait"),
            ["Open", "Click", "Wait"]
        );
        assert_eq!(step_lines("Open the cart"), ["Open the cart"]);
        assert!(step_lines(" \n").is_empty());
    }

    #[test]
    fn prose_is_not_a_report() {
        assert!(sections("The counter is wrong: 5 instead of 6").is_none());
        assert!(sections("Expected: the login page").is_none());
    }

    #[test]
    fn the_expected_result_is_the_failed_steps() {
        let step = |a: &str, e: &str| TestStep {
            action: a.into(),
            data: String::new(),
            expected: e.into(),
        };
        let t = [
            step("Open", "Shown"),
            step("Save", ""),
            step("Close", "Closed"),
        ];
        let fill = |failed| {
            let mut d = BugDraft {
                summary: "x".into(),
                ..Default::default()
            };
            let f = fill_in(&mut d, &t, failed, "It hangs", "");
            (d.steps.len(), d.expected, f)
        };
        assert_eq!(
            fill(1),
            (1, "Shown".into(), vec!["steps", "expected", "actual"])
        );
        // the failed step does not say what to expect: left to the tester
        assert_eq!(fill(2), (2, String::new(), vec!["steps", "actual"]));
        assert_eq!(fill(0).1, "Closed");
        assert_eq!(fill(9).0, 3);
    }
}
