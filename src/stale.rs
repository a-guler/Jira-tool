//! Tests that may need updating: their story's text changed after the test was last edited.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::{json, Value};

use crate::models::Issue;
use crate::store::StoryChange;

/// Most changed lines shown per side.
const MAX_LINES: usize = 12;

/// The story text that matters for its tests.
pub fn story_body(r: &Issue) -> String {
    format!(
        "{}\n{}\n{}",
        r.summary.trim(),
        r.description.trim(),
        r.acceptance_criteria.trim()
    )
}

use crate::dates::time as parse_time;

/// Lines added and removed between two texts (order kept, blank lines ignored).
pub fn line_diff(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let lines = |t: &str| -> Vec<String> {
        t.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    };
    let (b, a) = (lines(before), lines(after));
    let bs: HashSet<&String> = b.iter().collect();
    let as_: HashSet<&String> = a.iter().collect();
    let added = a
        .iter()
        .filter(|l| !bs.contains(l))
        .take(MAX_LINES)
        .cloned()
        .collect();
    let removed = b
        .iter()
        .filter(|l| !as_.contains(l))
        .take(MAX_LINES)
        .cloned()
        .collect();
    (added, removed)
}

/// The part of a story's prompt that tells the AI the story changed (empty when it did not).
pub fn story_section(change: Option<&StoryChange>) -> String {
    let Some(c) = change else {
        return String::new();
    };
    let (added, removed) = line_diff(&c.before, &c.after);
    if added.is_empty() && removed.is_empty() {
        return String::new();
    }
    let mut p = vec![
        "The requirement CHANGED after its tests were written. Existing tests may no longer match: \
         name in missing_scenarios any existing test that must be updated, and why."
            .to_string(),
    ];
    if !removed.is_empty() {
        p.push(format!("  Removed: {}", removed.join(" | ")));
    }
    if !added.is_empty() {
        p.push(format!("  Added: {}", added.join(" | ")));
    }
    p.join("\n")
}

/// Linked tests last edited before their story changed, minus those already reviewed.
pub fn stale_tests(
    reqs: &[Issue],
    changes: &BTreeMap<String, StoryChange>,
    cov: &BTreeMap<String, Vec<Issue>>,
    reviewed: &HashSet<(String, String, String)>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for r in reqs {
        let Some(c) = changes.get(&r.key) else {
            continue;
        };
        let changed = parse_time(&c.changed_at);
        let (added, removed) = line_diff(&c.before, &c.after);
        for t in cov.get(&r.key).into_iter().flatten() {
            // a test edited after the change was probably updated for it
            let newer = matches!((parse_time(&t.updated), changed), (Some(u), Some(ch)) if u > ch);
            if newer || reviewed.contains(&(t.key.clone(), r.key.clone(), c.hash.clone())) {
                continue;
            }
            out.push(json!({
                "test": t.key, "test_summary": t.summary, "test_updated": t.updated,
                "story": r.key, "story_summary": r.summary, "changed_at": c.changed_at,
                "hash": c.hash, "added": added, "removed": removed,
            }));
        }
    }
    out
}

/// Put the tests to check of these `stories` into a report, as they are now. False: nothing is new.
pub fn renew(report: &mut Value, stories: &BTreeSet<String>, rows: Vec<Value>) -> bool {
    let of = |s: &Value| s["story"].as_str().is_some_and(|k| stories.contains(k));
    let id = |s: &Value| {
        (
            s["story"].to_string(),
            s["test"].to_string(),
            s["hash"].to_string(),
        )
    };
    let all = report["stale_tests"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let (old, mut keep): (Vec<Value>, Vec<Value>) = all.into_iter().partition(of);
    let ids = |l: &[Value]| l.iter().map(id).collect::<BTreeSet<_>>();
    if ids(&old) == ids(&rows) {
        return false;
    }
    keep.extend(rows);
    report["totals"]["tests_to_review"] = json!(keep.len());
    for r in report["requirements"].as_array_mut().into_iter().flatten() {
        if r["key"].as_str().is_some_and(|k| stories.contains(k)) {
            let mine = keep.iter().filter(|s| s["story"] == r["key"]);
            r["tests_to_review"] = mine.map(|s| s["test"].clone()).collect();
        }
    }
    report["stale_tests"] = json!(keep);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_and_times() {
        let (a, r) = line_diff(
            "Title\n- min 8 chars\n- one digit",
            "Title\n- min 12 chars\n- one digit\n",
        );
        assert_eq!(a, ["- min 12 chars"]);
        assert_eq!(r, ["- min 8 chars"]);
        let j = parse_time("2026-12-10T14:00:17.000+0300").unwrap();
        let z = parse_time("2026-12-10T11:00:17Z").unwrap();
        assert_eq!(j, z);
        assert!(parse_time("").is_none());
    }
}
