//! Results of automated tests in a test execution: a JUnit XML file, as nearly every test runner
//! writes one, is read here and its test cases are matched to the tests of the execution. The
//! user reviews the matches; what they accept is kept like results recorded by hand
//! ([`crate::runs`]) and goes to Xray the same way, when they send it. Xray's own import is not
//! used: it creates a new test for every name it does not know.
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{bail, Result};
use futures::stream::{self, StreamExt};
use quick_xml::events::{BytesStart, Event};
use quick_xml::XmlVersion;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::{clip, Analyzer};
use crate::lead::run_kind;
use crate::runs::{steps_id, Recorded, RecordedStep};

/// The largest results file taken.
pub const MAX_FILE: usize = 30 * 1024 * 1024;
/// Test cases read from a file, and tests recorded in one request.
const MAX_CASES: usize = 20_000;
pub const MAX_RECORD: usize = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    #[default]
    Pass,
    Fail,
    Skip,
}

/// One test case of a results file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Case {
    pub name: String,
    /// The class or file it is in.
    #[serde(default)]
    pub class: String,
    pub outcome: Outcome,
    /// Why it failed.
    #[serde(default)]
    pub message: String,
    /// The values of its properties: a Jira key may be in them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<String>,
}

/// The file's text, whatever it is written in.
fn text_of(bytes: &[u8]) -> String {
    let wide = |of: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| of([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, ..] => wide(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => wide(u16::from_be_bytes),
        _ => {
            let t = String::from_utf8_lossy(bytes);
            t.trim_start_matches('\u{feff}').to_string()
        }
    }
}

/// An element's attribute; "" when it has none.
fn attr(e: &BytesStart, name: &str) -> String {
    let found = e.attributes().flatten().find(|a| {
        let key: &str = a.key.as_ref();
        key.eq_ignore_ascii_case(name)
    });
    found
        .and_then(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.trim().to_string())
        })
        .unwrap_or_default()
}

/// The test cases of a JUnit XML file.
pub fn parse(bytes: &[u8]) -> Result<Vec<Case>> {
    let not = "this is not a JUnit results file: choose the XML file your test runner writes in the JUnit format";
    let text = text_of(bytes);
    let mut reader = quick_xml::Reader::from_str(&text);
    let mut cases: Vec<Case> = vec![];
    let mut case: Option<Case> = None;
    // reading the text of a failure
    let mut why: Option<String> = None;
    let mut root = true;
    loop {
        let event = match reader.read_event() {
            Ok(e) => e,
            // a run that was cut off: what was read before says something else than the whole
            Err(e) if !cases.is_empty() => bail!("the results file is damaged: {e}"),
            Err(_) => bail!(not),
        };
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(e) | Event::Empty(e) => {
                let name = e.local_name();
                let name: &str = name.as_ref();
                if root {
                    root = false;
                    match name {
                        "testsuites" | "testsuite" => {}
                        "test-run" | "test-results" | "TestRun" | "assemblies" => bail!(
                            "this is a results file of another format ({name}): have the test runner write JUnit XML"
                        ),
                        _ => bail!(not),
                    }
                }
                match name {
                    "testcase" => {
                        let said = |a: &str| attr(&e, a).to_lowercase();
                        let left_out = ["notrun", "disabled", "skipped", "suppressed"];
                        let skipped = left_out.contains(&said("status").as_str())
                            || left_out.contains(&said("result").as_str());
                        let class = attr(&e, "classname");
                        case = Some(Case {
                            name: attr(&e, "name"),
                            class: if class.is_empty() {
                                attr(&e, "class")
                            } else {
                                class
                            },
                            outcome: if skipped {
                                Outcome::Skip
                            } else {
                                Outcome::Pass
                            },
                            ..Default::default()
                        });
                    }
                    "failure" | "error" | "skipped" => {
                        if let Some(c) = &mut case {
                            if name != "skipped" {
                                c.outcome = Outcome::Fail;
                                let m = attr(&e, "message");
                                if c.message.is_empty() {
                                    c.message = if m.is_empty() { attr(&e, "type") } else { m };
                                }
                                why = (!empty).then(String::new);
                            } else if c.outcome == Outcome::Pass {
                                c.outcome = Outcome::Skip;
                            }
                        }
                    }
                    "property" => {
                        if let Some(c) = &mut case {
                            c.marks.push(attr(&e, "value"));
                        }
                    }
                    _ => {}
                }
                if empty && name == "testcase" {
                    cases.extend(case.take());
                }
            }
            Event::End(e) => {
                let name = e.local_name();
                match name.as_ref() {
                    "testcase" => cases.extend(case.take()),
                    "failure" | "error" => {
                        // the text holds the whole trace: its first line when nothing else says why
                        if let (Some(t), Some(c)) = (why.take(), &mut case) {
                            if c.message.is_empty() {
                                let line = t.lines().map(str::trim).find(|l| !l.is_empty());
                                c.message = line.unwrap_or_default().to_string();
                            }
                        }
                    }
                    "property" => {}
                    _ => {}
                }
            }
            Event::Text(t) => {
                if let Some(w) = &mut why {
                    w.push_str(&t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(w) = &mut why {
                    w.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let Some(w) = &mut why {
                    match r.resolve_char_ref() {
                        Ok(Some(c)) => w.push(c),
                        _ => w.push_str(match r.as_ref() {
                            "lt" => "<",
                            "gt" => ">",
                            "amp" => "&",
                            "quot" => "\"",
                            "apos" => "'",
                            _ => "",
                        }),
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        if cases.len() > MAX_CASES {
            bail!("the file has more than {MAX_CASES} test cases: split it");
        }
    }
    if root {
        bail!(not);
    }
    if case.is_some() {
        bail!("the results file is damaged: it ends in the middle of a test case");
    }
    if cases.is_empty() {
        bail!("no test cases are in this file");
    }
    for c in &mut cases {
        c.message = clip(&c.message, 600);
        c.name = clip(&c.name, 400);
        c.class = clip(&c.class, 300);
    }
    Ok(cases)
}

/// The Jira keys of these projects in a text: "SHOP-12", also as names can hold it
/// ("test_SHOP_12_login", "testSHOP-12"; not "WORKSHOP-12").
fn keys_in(text: &str, projects: &HashSet<String>) -> Vec<String> {
    let key = Regex::new(r"([A-Za-z][A-Za-z0-9]*)[-_](\d+)").unwrap();
    let mut out: Vec<String> = vec![];
    let mut at = 0;
    while let Some(m) = key.captures_at(text, at) {
        let (word, n) = (m.get(1).expect("the word"), &m[2]);
        // the next one may start inside this one's word
        at = word.end();
        let up = word.as_str().to_uppercase();
        let found = projects.iter().find(|p| {
            let Some(before) = up.strip_suffix(p.as_str()) else {
                return false;
            };
            // "testSHOP-12": the key starts where the capitals do
            let own = &word.as_str()[word.as_str().len() - p.len()..];
            before.is_empty()
                || (own == p.as_str()
                    && word.as_str()[..before.len()].ends_with(|c: char| c.is_ascii_lowercase()))
        });
        if let Some(p) = found {
            let k = format!("{p}-{}", n.trim_start_matches('0'));
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

/// A name for comparing: letters and digits only, without what a runner adds to it.
fn plain(name: &str) -> String {
    let end = Regex::new(r"(\s*(\[[^\]]*\]|\([^()]*\)))+\s*$").unwrap();
    let t = end.replace(name, "");
    let t: String = t
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    t.strip_prefix("test").unwrap_or(&t).to_string()
}

/// Which tests of the execution each case is a check of, and how that is known.
pub struct Matched {
    pub tests: Vec<String>,
    /// "key" or "name"
    pub how: &'static str,
    /// Keys in it that are not tests of the execution.
    pub others: Vec<String>,
}

/// Match cases to `tests` (key and summary): by a key in the name, class or properties, else by
/// the test's summary.
pub fn match_cases(cases: &[Case], tests: &[(String, String)]) -> Vec<Matched> {
    let known: HashSet<&str> = tests.iter().map(|(k, _)| k.as_str()).collect();
    let projects: HashSet<String> = tests
        .iter()
        .filter_map(|(k, _)| Some(k.rsplit_once('-')?.0.to_string()))
        .collect();
    // a summary two tests share says nothing
    let mut by_name: HashMap<String, Option<&str>> = HashMap::new();
    for (k, s) in tests {
        let name = plain(s);
        if !name.is_empty() {
            by_name
                .entry(name)
                .and_modify(|e| *e = None)
                .or_insert(Some(k));
        }
    }
    cases
        .iter()
        .map(|c| {
            let mut keys = keys_in(&c.marks.join(" "), &projects);
            keys.extend(keys_in(&c.name, &projects));
            keys.extend(keys_in(&c.class, &projects));
            let mut seen = HashSet::new();
            keys.retain(|k| seen.insert(k.clone()));
            let (here, others): (Vec<String>, Vec<String>) =
                keys.into_iter().partition(|k| known.contains(k.as_str()));
            if !here.is_empty() || !others.is_empty() {
                return Matched {
                    tests: here,
                    how: "key",
                    others,
                };
            }
            let name = plain(&c.name);
            let same = by_name.get(&name).copied().flatten().or_else(|| {
                // "Login › logs in with a valid password": the suites come first
                let ends = by_name
                    .iter()
                    .filter(|(s, _)| s.chars().count() >= 12 && name.ends_with(s.as_str()));
                ends.max_by_key(|(s, _)| s.len()).and_then(|(_, k)| *k)
            });
            Matched {
                tests: same.into_iter().map(String::from).collect(),
                how: "name",
                others: vec![],
            }
        })
        .collect()
}

/// The result of a test from its cases: failed when one failed; None when none ran.
pub fn result_of(cases: &[Case]) -> Option<Outcome> {
    if cases.iter().any(|c| c.outcome == Outcome::Fail) {
        Some(Outcome::Fail)
    } else if cases.iter().any(|c| c.outcome == Outcome::Pass) {
        Some(Outcome::Pass)
    } else {
        None
    }
}

const INTRO: &str = "Automated test results (";

/// The comment for a run: what was there before, and what the cases say. An earlier import's
/// part is replaced.
fn comment_of(before: &str, file: &str, cases: &[Case]) -> String {
    let count = |o: Outcome| cases.iter().filter(|c| c.outcome == o).count();
    let mut counts = vec![];
    for (o, word) in [
        (Outcome::Pass, "passed"),
        (Outcome::Fail, "failed"),
        (Outcome::Skip, "skipped"),
    ] {
        if count(o) > 0 {
            counts.push(format!("{} {word}", count(o)));
        }
    }
    let mut lines = vec![format!("{INTRO}{file}): {}.", counts.join(", "))];
    let failed: Vec<&Case> = cases
        .iter()
        .filter(|c| c.outcome == Outcome::Fail)
        .collect();
    for c in failed.iter().take(20) {
        let sep = if c.message.is_empty() { "" } else { ": " };
        let why = c.message.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(format!("- {}{sep}{why}", c.name));
    }
    if failed.len() > 20 {
        lines.push(format!("- and {} more", failed.len() - 20));
    }
    let own = before.split(INTRO).next().unwrap_or_default().trim();
    if !own.is_empty() {
        lines.insert(0, own.to_string());
    }
    lines.join("\n")
}

#[derive(Deserialize)]
pub struct AutoResult {
    pub test: String,
    pub cases: Vec<Case>,
}

impl Analyzer {
    /// What a results file says about the tests of an execution. Nothing is kept.
    pub async fn read_results(
        &self,
        project: &str,
        exec: &str,
        file: &str,
        bytes: &[u8],
    ) -> Result<Value> {
        let cases = parse(bytes)?;
        let Some(runs) = self.jira.execution_runs(exec).await? else {
            bail!("Results can only be recorded in Xray: it was not found in this Jira");
        };
        let keys: Vec<&str> = runs.iter().map(|r| r.test.as_str()).collect();
        let mut summaries: HashMap<String, String> = HashMap::new();
        for chunk in keys.chunks(100) {
            let jql = format!("key in ({})", chunk.join(", "));
            let found = self.jira.search(&jql, chunk.len()).await?;
            summaries.extend(found.into_iter().map(|i| (i.key, i.summary)));
        }
        let tests: Vec<(String, String)> = runs
            .iter()
            .map(|r| {
                let s = summaries.get(&r.test).cloned().unwrap_or_default();
                (r.test.clone(), s)
            })
            .collect();
        let mut by_test: BTreeMap<&str, (Vec<Case>, &str)> = BTreeMap::new();
        let mut rest = vec![];
        let matched = match_cases(&cases, &tests);
        for (c, m) in cases.iter().zip(&matched) {
            let mut c = c.clone();
            c.marks.clear();
            for t in &m.tests {
                let e = by_test.entry(t).or_insert_with(|| (vec![], m.how));
                e.0.push(c.clone());
                if m.how == "name" {
                    e.1 = "name";
                }
            }
            if m.tests.is_empty() {
                let mut v = json!(c);
                v["keys"] = json!(m.others);
                rest.push(v);
            }
        }
        let kept = self.store.run_results(project, exec)?;
        let rows: Vec<Value> = runs
            .iter()
            .filter_map(|r| {
                let (cases, how) = by_test.remove(r.test.as_str())?;
                let unsent = kept
                    .get(&r.test)
                    .is_some_and(|(data, _, sent)| sent.is_none() && data["status"] != "");
                Some(json!({
                    "test": r.test, "summary": summaries.get(&r.test), "how": how,
                    "result": result_of(&cases), "cases": cases,
                    "now": r.status, "now_kind": run_kind(&r.status), "unsent": unsent,
                }))
            })
            .collect();
        let count = |o: Outcome| cases.iter().filter(|c| c.outcome == o).count();
        Ok(json!({
            "file": crate::runs::file_name(file), "cases": cases.len(),
            "passed": count(Outcome::Pass), "failed": count(Outcome::Fail), "skipped": count(Outcome::Skip),
            "tests": rows, "rest": rest,
        }))
    }

    /// Keep the results of automated tests for the tests of an execution, as if the tester had
    /// recorded them: they are sent to Xray later.
    pub async fn record_results(
        &self,
        project: &str,
        exec: &str,
        file: &str,
        results: &[AutoResult],
    ) -> Result<Value> {
        let statuses = self.jira.run_statuses().await?.run;
        let named = |kind: &str| -> Result<String> {
            let found = statuses.iter().find(|s| run_kind(s) == kind);
            found
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Xray has no result that means \"{kind}\""))
        };
        let (pass, fail) = (named("pass")?, named("fail")?);
        let file = crate::runs::file_name(file);
        let kept = self.store.run_results(project, exec)?;
        let mut work = vec![];
        for AutoResult { test, cases } in results {
            let (pass, fail, file, kept) = (&pass, &fail, &file, &kept);
            let one = async move {
                let status = match result_of(cases) {
                    Some(Outcome::Fail) => fail,
                    Some(_) => pass,
                    None => bail!("none of its checks ran"),
                };
                let (run, steps) = self.run_with_steps(exec, test).await?;
                let old = kept
                    .get(test)
                    .and_then(|(data, _, _)| serde_json::from_value(data.clone()).ok());
                let old: Recorded = old.unwrap_or_default();
                let rec = Recorded {
                    status: status.clone(),
                    comment: comment_of(&run.comment, file, cases),
                    // which step failed is not in the file
                    steps: vec![RecordedStep::default(); steps.len()],
                    base: run.status,
                    steps_id: steps_id(&steps),
                    defects: old.defects,
                };
                let v = serde_json::to_value(&rec)?;
                self.store.put_run_result(project, exec, test, &v)
            };
            work.push(async move { (test, one.await) });
        }
        let done: Vec<(&String, Result<()>)> = stream::iter(work).buffered(6).collect().await;
        let recorded = done.iter().filter(|(_, r)| r.is_ok()).count();
        let errors: Vec<Value> = done
            .iter()
            .filter_map(|(t, r)| {
                let e = r.as_ref().err()?;
                Some(json!({"test": t, "error": format!("{e:#}")}))
            })
            .collect();
        Ok(json!({"recorded": recorded, "errors": errors}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites>
  <testsuite name="login" tests="6">
    <testcase name="test_SHOP_101_login" classname="tests.login" time="0.2"/>
    <testcase name="Logout clears session" classname="login.spec.ts">
      <failure message="expected &quot;200&quot;&#10;but was 500" type="AssertionError"><![CDATA[at x.ts:3]]></failure>
    </testcase>
    <testsuite name="inner">
      <testcase name="checkout[tr-TR]" classname="c"><properties><property name="test_key" value="SHOP-104"/></properties></testcase>
      <testcase name="later" classname="c"><skipped/></testcase>
      <testcase name="broken" classname="c"><error>
         Timeout &amp; more &lt;5s&gt;
         at y.ts:4</error><system-out>noise</system-out></testcase>
      <testcase name="off" status="notrun"/>
    </testsuite>
  </testsuite>
</testsuites>"#;

    #[test]
    fn a_results_file_is_read() {
        let c = parse(XML.as_bytes()).unwrap();
        let short: Vec<_> = c
            .iter()
            .map(|c| (c.name.as_str(), c.outcome, c.message.as_str()))
            .collect();
        assert_eq!(
            short,
            [
                ("test_SHOP_101_login", Outcome::Pass, ""),
                (
                    "Logout clears session",
                    Outcome::Fail,
                    "expected \"200\"\nbut was 500"
                ),
                ("checkout[tr-TR]", Outcome::Pass, ""),
                ("later", Outcome::Skip, ""),
                ("broken", Outcome::Fail, "Timeout & more <5s>"),
                ("off", Outcome::Skip, ""),
            ]
        );
        assert_eq!(c[2].marks, ["SHOP-104"]);
        // Windows tools write UTF-16
        let mut wide = vec![0xFF, 0xFE];
        wide.extend(XML.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(parse(&wide).unwrap().len(), 6);
    }

    #[test]
    fn other_files_are_refused_with_a_reason() {
        let e = |t: &str| parse(t.as_bytes()).unwrap_err().to_string();
        assert!(e("hello").contains("not a JUnit"), "{}", e("hello"));
        assert!(e("<html><body/></html>").contains("not a JUnit"));
        assert!(e("<test-run id=\"2\"/>").contains("another format (test-run)"));
        assert!(e("<testsuites/>").contains("no test cases"));
        let cut = &XML[..XML.find("<skipped").unwrap()];
        assert!(e(cut).contains("damaged"), "{}", e(cut));
    }

    #[test]
    fn cases_are_matched_by_key_then_by_name() {
        let t = |k: &str, s: &str| (k.to_string(), s.to_string());
        let tests = [
            t("SHOP-101", "User logs in"),
            t("SHOP-103", "Logout clears session"),
            t("SHOP-104", "Search returns matching products"),
            t("SHOP-105", "Same title"),
            t("SHOP-106", "Same title"),
        ];
        let case = |name: &str| Case {
            name: name.into(),
            ..Default::default()
        };
        let m = |name: &str| {
            let m = match_cases(&[case(name)], &tests).remove(0);
            (m.tests.join(","), m.how, m.others.join(","))
        };
        let key = |k: &str| (k.to_string(), "key", String::new());
        let name = |k: &str| (k.to_string(), "name", String::new());
        assert_eq!(m("test_SHOP_101_login"), key("SHOP-101"));
        assert_eq!(m("testSHOP-103"), key("SHOP-103"));
        assert_eq!(m("shop-104: search"), key("SHOP-104"));
        assert_eq!(m("[SHOP-101][SHOP-103] both"), key("SHOP-101,SHOP-103"));
        // another project's key, or a longer number
        assert_eq!(m("WORKSHOP-101").0, "");
        assert_eq!(m("SHOP-1011"), (String::new(), "key", "SHOP-1011".into()));
        assert_eq!(m("testLogoutClearsSession()"), name("SHOP-103"));
        assert_eq!(m("logout_clears_session[chrome]"), name("SHOP-103"));
        assert_eq!(
            m("Search › Search returns matching products"),
            name("SHOP-104")
        );
        assert_eq!(m("Same title"), name(""));
        assert_eq!(m("something else"), name(""));
    }

    #[test]
    fn a_comment_keeps_what_the_tester_wrote() {
        let c = parse(XML.as_bytes()).unwrap();
        let first = comment_of("on staging", "junit.xml", &c);
        assert_eq!(
            first,
            "on staging\nAutomated test results (junit.xml): 2 passed, 2 failed, 2 skipped.\n\
             - Logout clears session: expected \"200\" but was 500\n- broken: Timeout & more <5s>"
        );
        // a later file replaces the earlier one's part
        assert_eq!(
            comment_of(&first, "b.xml", &c[..1]),
            "on staging\nAutomated test results (b.xml): 1 passed."
        );
        assert_eq!(result_of(&c[3..4]), None);
        assert_eq!(result_of(&c), Some(Outcome::Fail));
    }
}
