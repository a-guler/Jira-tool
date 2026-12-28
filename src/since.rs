//! What changed in Jira through this app since the last analysis: a test that was created for a
//! story or linked to it counts in the report at once, without asking the AI again. The next
//! analysis reads the tests themselves and judges what they cover.

use std::collections::BTreeSet;

use anyhow::Result;
use serde_json::{json, Value};

use crate::config::Settings;
use crate::models::{Category, CriterionCheck, SuggestedTest};
use crate::store::Store;

/// A test that is linked to a story now.
pub struct Linked<'a> {
    pub key: &'a str,
    pub summary: &'a str,
    /// The draft it was created from: what it was written to check.
    pub draft: Option<&'a SuggestedTest>,
}

/// The tests are linked to these stories now (story, test).
pub fn linked(store: &Store, s: &Settings, project: &str, links: &[(&str, Linked<'_>)]) {
    change(store, s, project, |rows| {
        let mut any = false;
        for (story, t) in links {
            if let Some(row) = rows.iter_mut().find(|r| r["key"] == *story) {
                any |= add(row, t);
            }
        }
        any
    });
}

/// The link between these two issues was removed again.
pub fn unlinked(store: &Store, s: &Settings, project: &str, a: &str, b: &str) {
    change(store, s, project, |rows| {
        let mut any = false;
        for row in rows {
            let test = match row["key"].as_str() {
                Some(k) if k == a => b,
                Some(k) if k == b => a,
                _ => continue,
            };
            any |= remove(row, test);
        }
        any
    });
}

/// The change in Jira is made: a report that cannot be brought up to date does not undo it.
fn change(store: &Store, s: &Settings, project: &str, f: impl FnOnce(&mut Vec<Value>) -> bool) {
    if let Err(e) = try_change(store, s, project, f) {
        tracing::warn!("{project}: the change is not in the report yet: {e:#}");
    }
}

fn try_change(
    store: &Store,
    s: &Settings,
    project: &str,
    f: impl FnOnce(&mut Vec<Value>) -> bool,
) -> Result<()> {
    let Some(mut rep) = store.latest_report(project)? else {
        return Ok(());
    };
    let Some(rows) = rep["requirements"].as_array_mut() else {
        return Ok(());
    };
    if !f(rows) {
        return Ok(());
    }
    count(&mut rep, s);
    store.replace_latest_report(project, &rep)
}

fn list(v: &mut Value) -> &mut Vec<Value> {
    if !v.is_array() {
        *v = json!([]);
    }
    v.as_array_mut().expect("a list")
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn add(row: &mut Value, t: &Linked) -> bool {
    let tests = list(&mut row["linked_tests"]);
    if tests.iter().any(|x| x == t.key) {
        return false;
    }
    tests.push(json!(t.key));
    list(&mut row["linked_test_info"])
        .push(json!({"key": t.key, "summary": t.summary, "status": "", "description": ""}));
    list(&mut row["since"]).push(json!(t.key));
    list(&mut row["possible_tests"]).retain(|x| x["key"] != t.key);
    let Some(d) = t.draft else { return true };
    let checks = |text: &str| d.criteria.iter().any(|c| same(c, text));
    for c in list(&mut row["criteria"]) {
        if checks(c["text"].as_str().unwrap_or_default()) {
            c["verdict"] = json!("covered");
            list(&mut c["tests"]).push(json!(t.key));
        }
    }
    list(&mut row["missing_scenarios"]).retain(|m| {
        let m = m.as_str().unwrap_or_default();
        let bare = m.strip_prefix("Not tested:").unwrap_or(m);
        !same(m, &d.scenario) && !same(bare, &d.scenario) && !checks(bare)
    });
    true
}

fn remove(row: &mut Value, test: &str) -> bool {
    let tests = list(&mut row["linked_tests"]);
    let before = tests.len();
    tests.retain(|x| x != test);
    if tests.len() == before {
        return false;
    }
    list(&mut row["linked_test_info"]).retain(|x| x["key"] != test);
    list(&mut row["since"]).retain(|x| x != test);
    let mut open = vec![];
    for c in list(&mut row["criteria"]) {
        let of = list(&mut c["tests"]);
        let had = of.len();
        of.retain(|x| x != test);
        if of.is_empty() && had > 0 {
            c["verdict"] = json!("missing");
            open.push(c["text"].clone());
        }
    }
    let missing = list(&mut row["missing_scenarios"]);
    for text in open {
        if !missing.contains(&text) {
            missing.push(text);
        }
    }
    true
}

/// The stories of a report without its bugs and NCRs, which can be analysed like stories: how many,
/// and how many of them have a test. The Portfolio counts the same.
pub fn stories(rows: &[Value], ncrs: &[String]) -> (usize, usize) {
    let trouble = |t: &str| {
        let ncr = ncrs
            .iter()
            .any(|n| crate::lead::norm(n) == crate::lead::norm(t));
        ncr || crate::bugs::is_bug_name(t)
    };
    let mut of = (0, 0);
    for r in rows {
        if !trouble(r["type"].as_str().unwrap_or_default()) {
            of.0 += 1;
            of.1 += usize::from(r["linked_tests"].as_array().is_some_and(|l| !l.is_empty()));
        }
    }
    of
}

/// The figures of the report from its rows.
fn count(rep: &mut Value, s: &Settings) {
    let rows = list(&mut rep["requirements"]);
    let (mut covered, mut maybe, mut scores) = (0usize, 0usize, vec![]);
    let len = |v: &Value| v.as_array().map_or(0, Vec::len);
    for r in rows.iter_mut() {
        let (tests, possible) = (len(&r["linked_tests"]), len(&r["possible_tests"]));
        let failed = r["category"] == Category::NotAnalysed.as_str();
        let checks: Vec<CriterionCheck> =
            serde_json::from_value(r["criteria"].clone()).unwrap_or_default();
        if len(&r["since"]) > 0 || tests == 0 {
            if let Some(score) = crate::criteria::score(&checks) {
                r["coverage_score"] = json!(if tests == 0 { 0 } else { score });
            }
        }
        let score = r["coverage_score"].as_u64().unwrap_or(0).min(100) as u8;
        let (weak, good) = (s.coverage_weak_below, s.coverage_good_from);
        let cat = Category::classify(tests, possible, score, failed, weak, good);
        r["category"] = json!(cat.as_str());
        covered += usize::from(tests > 0);
        maybe += usize::from(tests == 0 && possible > 0);
        if !failed {
            scores.push(f64::from(score));
        }
    }
    let one = |x: f64| (10.0 * x).round() / 10.0;
    let n = rows.len();
    let (all, tested) = stories(rows, &s.ncr_types);
    let per: Vec<String> = rows
        .iter()
        .filter_map(|r| r["category"].as_str().map(String::from))
        .collect();
    let t = &mut rep["totals"];
    t["covered"] = json!(covered);
    t["stories"] = json!(all);
    t["stories_covered"] = json!(tested);
    t["uncovered"] = json!(n - covered);
    t["possibly_covered"] = json!(maybe);
    if n > 0 {
        t["coverage_pct"] = json!(one(100.0 * covered as f64 / n as f64));
    }
    if !scores.is_empty() {
        t["avg_coverage_score"] = json!(one(scores.iter().sum::<f64>() / scores.len() as f64));
    }
    for c in Category::ALL {
        let n = per.iter().filter(|x| *x == c.as_str()).count();
        rep["categories"][c.as_str()] = json!({"label": c.label(), "count": n});
    }
}

/// The drafts that still wait for each story (a report keeps those of its analysis).
pub fn add_waiting(store: &Store, project: &str, rep: &mut Value) -> Result<()> {
    let drafts = store.list_drafts(project, None)?;
    let open: BTreeSet<&str> = ["draft", "approved", "failed"].into();
    for r in list(&mut rep["requirements"]) {
        let of = |d: &&crate::store::Draft| r["key"] == d.covers && open.contains(&*d.status);
        let titles: Vec<&str> = drafts
            .iter()
            .filter(of)
            .map(|d| d.test.title.as_str())
            .collect();
        r["waiting"] = json!(titles);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Value {
        json!({
            "totals": {"requirements": 2, "covered": 1, "uncovered": 1, "coverage_pct": 50.0, "avg_coverage_score": 50.0},
            "categories": {},
            "requirements": [
                {"key": "A-1", "type": "Story", "category": "no_tests", "coverage_score": 0, "linked_tests": [], "linked_test_info": [],
                 "possible_tests": [], "missing_scenarios": ["Not tested: Quantity 1-99", "Badge updates"],
                 "criteria": [{"id": "C1", "text": "Quantity 1-99", "verdict": "missing", "tests": []},
                              {"id": "C2", "text": "Badge updates", "verdict": "missing", "tests": []}]},
                {"key": "A-2", "type": "Bug", "category": "good", "coverage_score": 100, "linked_tests": ["A-9"], "criteria": []},
            ],
        })
    }

    fn draft(criterion: &str) -> SuggestedTest {
        serde_json::from_value(json!({
            "title": "t", "covers": "A-1", "scenario": criterion, "criteria": [criterion], "steps": [],
        }))
        .unwrap()
    }

    #[test]
    fn a_new_test_counts_at_once_and_its_undo_too() {
        let store = Store::open(":memory:").unwrap();
        let s = Settings::demo();
        store.save_report("A", &report()).unwrap();
        let (one, two) = (draft("Quantity 1-99"), draft("Badge updates"));
        let new = |key, d| Linked {
            key,
            summary: "t",
            draft: Some(d),
        };
        linked(&store, &s, "A", &[("A-1", new("A-20", &one))]);
        let r = store.latest_report("A").unwrap().unwrap();
        assert_eq!(r["totals"]["covered"], 2);
        assert_eq!(r["totals"]["coverage_pct"], 100.0);
        // the bug is no story
        assert_eq!(r["totals"]["stories"], 1);
        assert_eq!(r["totals"]["stories_covered"], 1);
        assert_eq!(r["requirements"][0]["coverage_score"], 50);
        assert_eq!(
            r["requirements"][0]["missing_scenarios"],
            json!(["Badge updates"])
        );
        assert_eq!(r["categories"]["no_tests"]["count"], 0);
        // the overview and the Portfolio read the summary
        let h = store.history("A", 1).unwrap();
        assert_eq!(h[0]["totals"]["covered"], 2);

        linked(&store, &s, "A", &[("A-1", new("A-21", &two))]);
        let r = store.latest_report("A").unwrap().unwrap();
        assert_eq!(r["requirements"][0]["category"], "good");
        assert_eq!(r["requirements"][1]["category"], "good");

        unlinked(&store, &s, "A", "A-20", "A-1");
        unlinked(&store, &s, "A", "A-1", "A-21");
        let r = store.latest_report("A").unwrap().unwrap();
        assert_eq!(r["requirements"][0]["category"], "no_tests");
        assert_eq!(r["requirements"][0]["coverage_score"], 0);
        assert_eq!(r["totals"]["covered"], 1);
    }

    #[test]
    fn a_test_that_existed_is_linked_without_a_verdict() {
        let store = Store::open(":memory:").unwrap();
        let s = Settings::demo();
        let mut rep = report();
        rep["requirements"][0]["possible_tests"] = json!([{"key": "A-9", "summary": "x"}]);
        store.save_report("A", &rep).unwrap();
        let old = Linked {
            key: "A-9",
            summary: "x",
            draft: None,
        };
        linked(&store, &s, "A", &[("A-1", old)]);
        let r = store.latest_report("A").unwrap().unwrap();
        assert_eq!(r["requirements"][0]["category"], "weak");
        assert_eq!(r["requirements"][0]["possible_tests"], json!([]));
        assert_eq!(r["requirements"][0]["since"], json!(["A-9"]));
        assert_eq!(r["totals"]["possibly_covered"], 0);
    }
}
