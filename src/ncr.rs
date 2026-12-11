//! Non-conformance reports (NCRs) as knowledge: what went wrong before, where, and why.
//!
//! NCRs feed the analysis in three ways: the project brief learns recurring problems from them,
//! each story is shown the NCRs related to it (so the AI suggests regression tests that would
//! catch them again), and the report gets an NCR overview per component.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::{json, Value};

use crate::analyzer::{clip, Analyzer};
use crate::models::Issue;

/// Most NCRs read per project (newest first).
pub const MAX_NCRS: usize = 1000;
/// Most NCRs given to the project brief.
const BRIEF_NCRS: usize = 150;
/// Most NCRs shown with one story.
pub const RELATED_PER_STORY: usize = 3;

/// Words too common to say two issues are about the same thing.
const STOP: &[&str] = &[
    "after", "before", "when", "with", "without", "from", "into", "that", "this", "there", "their",
    "should", "shows", "shown", "does", "have", "were", "been", "user", "users", "issue", "error",
    "wrong", "page", "screen", "only", "every", "while", "which", "will", "able", "must", "also",
];

/// The significant words of `text` (lower case, 4+ letters, no common words).
pub(crate) fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4 && !STOP.contains(w))
        // a crude stem, so "orders" matches "order" and "discounted" matches "discount"
        .map(|w| {
            let w = w.strip_suffix("ed").filter(|s| s.len() >= 4).unwrap_or(w);
            let w = w.strip_suffix('s').filter(|s| s.len() >= 4).unwrap_or(w);
            w.to_string()
        })
        .collect()
}

/// An NCR's extra details as text lines ("Root cause: …"), each clipped to `n` characters.
pub fn details_text(ncr: &Issue, n: usize) -> Vec<String> {
    ncr.details
        .iter()
        .map(|(label, v)| format!("{label}: {}", clip(v, n)))
        .collect()
}

fn state(ncr: &Issue) -> String {
    let mut s = if ncr.status.is_empty() {
        "status unknown".to_string()
    } else {
        ncr.status.clone()
    };
    if !ncr.severity.is_empty() {
        s.push_str(&format!(", {}", ncr.severity));
    }
    s
}

/// One line per NCR for the project brief.
pub fn brief_lines(ncrs: &[Issue]) -> Vec<String> {
    ncrs.iter()
        .take(BRIEF_NCRS)
        .map(|n| {
            let comps = if n.components.is_empty() {
                String::new()
            } else {
                format!(" {{{}}}", n.components.join(", "))
            };
            let detail = n
                .details
                .first()
                .map(|(l, v)| format!(" | {l}: {}", clip(v, 160)))
                .unwrap_or_default();
            format!(
                "- {} [{}] {}{comps}{detail}",
                n.key,
                state(n),
                clip(&n.summary, 160)
            )
        })
        .collect()
}

/// How related an NCR is to a story (None: not related). Linked either way scores highest;
/// otherwise shared significant words count, plus one when the component matches.
pub(crate) fn score(
    story: &Issue,
    story_words: &BTreeSet<String>,
    n: &Issue,
    n_words: &BTreeSet<String>,
) -> Option<u32> {
    if n.key == story.key {
        return None;
    }
    let linked =
        story.links.iter().any(|l| l.key == n.key) || n.links.iter().any(|l| l.key == story.key);
    if linked {
        return Some(1000);
    }
    let shared = n_words.intersection(story_words).count() as u32;
    let same_comp = n.components.iter().any(|c| story.components.contains(c));
    // two shared words are enough unless the issues are in different components
    let comp_ok = same_comp || n.components.is_empty() || story.components.is_empty();
    (shared >= 3 || (shared >= 2 && comp_ok)).then_some(shared + u32::from(same_comp))
}

/// The related NCRs of each story (story key -> NCRs, most related first, at most
/// [`RELATED_PER_STORY`]). An NCR goes to the stories it is linked to, or else to the stories it
/// matches best, so its regression test is asked for once rather than for every similar story.
pub fn relate<'a>(stories: &[Issue], ncrs: &'a [Issue]) -> BTreeMap<String, Vec<&'a Issue>> {
    let text = |i: &Issue| {
        words(&format!(
            "{} {} {}",
            i.summary, i.description, i.acceptance_criteria
        ))
    };
    let story_words: Vec<BTreeSet<String>> = stories.iter().map(text).collect();
    let mut out: BTreeMap<String, Vec<(u32, &Issue)>> = BTreeMap::new();
    for n in ncrs {
        let n_words = text(n);
        let scores: Vec<(usize, u32)> = stories
            .iter()
            .zip(&story_words)
            .enumerate()
            .filter_map(|(i, (s, w))| Some((i, score(s, w, n, &n_words)?)))
            .collect();
        let best = scores.iter().map(|(_, s)| *s).max().unwrap_or(0);
        for (i, s) in scores.into_iter().filter(|(_, s)| *s == best) {
            out.entry(stories[i].key.clone()).or_default().push((s, n));
        }
    }
    out.into_iter()
        .map(|(k, mut v)| {
            // most related first; open NCRs before closed ones on a tie
            v.sort_by_key(|(s, n)| (std::cmp::Reverse(*s), n.done));
            (
                k,
                v.into_iter()
                    .take(RELATED_PER_STORY)
                    .map(|(_, n)| n)
                    .collect(),
            )
        })
        .collect()
}

/// The part of a story's prompt that lists its related NCRs (empty when there are none).
pub fn story_section(related: &[&Issue]) -> String {
    if related.is_empty() {
        return String::new();
    }
    let mut p = vec![format!(
        "Related non-conformance reports ({}): problems found before in this area. Make sure a \
         regression test would catch each of them again; if none exists, suggest one with type \
         regression and the NCR key in `scenario`. Do not repeat a test that already exists:",
        related.len()
    )];
    for n in related {
        p.push(format!("  - {} [{}] {}", n.key, state(n), n.summary));
        if !n.description.trim().is_empty() {
            p.push(format!("    {}", clip(&n.description, 400)));
        }
        for d in details_text(n, 300) {
            p.push(format!("    {d}"));
        }
    }
    p.join("\n")
}

/// The NCR part of the report: counts per component, NCRs no test is linked to, and the problems
/// the project brief learnt.
pub fn insights(
    ncrs: &[Issue],
    tests: &[Issue],
    related_by_story: &BTreeMap<String, Vec<String>>,
    known_problems: &[String],
) -> Value {
    let mut comps: BTreeMap<String, (usize, usize, BTreeMap<String, usize>)> = BTreeMap::new();
    for n in ncrs {
        let names = if n.components.is_empty() {
            vec!["(no component)".to_string()]
        } else {
            n.components.clone()
        };
        for c in names {
            let e = comps.entry(c).or_default();
            e.0 += 1;
            if !n.done {
                e.1 += 1;
            }
            let sev = if n.severity.is_empty() {
                "unset"
            } else {
                &n.severity
            };
            *e.2.entry(sev.to_string()).or_default() += 1;
        }
    }
    let mut by_component: Vec<Value> = comps
        .into_iter()
        .map(|(c, (total, open, sev))| {
            json!({"component": c, "total": total, "open": open, "severity": sev})
        })
        .collect();
    by_component.sort_by_key(|v| std::cmp::Reverse(v["total"].as_u64().unwrap_or(0)));

    let test_keys: BTreeSet<&str> = tests.iter().map(|t| t.key.as_str()).collect();
    let tested = |n: &Issue| {
        n.links.iter().any(|l| test_keys.contains(l.key.as_str()))
            || tests.iter().any(|t| t.links.iter().any(|l| l.key == n.key))
    };
    // stories each NCR was matched to
    let mut stories_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (story, keys) in related_by_story {
        for k in keys {
            stories_of
                .entry(k.as_str())
                .or_default()
                .push(story.as_str());
        }
    }
    let mut untested: Vec<&Issue> = ncrs.iter().filter(|n| !tested(n)).collect();
    untested.sort_by_key(|n| n.done);
    let without_test: Vec<Value> = untested
        .iter()
        .take(50)
        .map(|n| {
            json!({
                "key": n.key, "summary": n.summary, "status": n.status, "open": !n.done,
                "severity": n.severity, "components": n.components,
                "stories": stories_of.get(n.key.as_str()).cloned().unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "total": ncrs.len(),
        "open": ncrs.iter().filter(|n| !n.done).count(),
        "without_test_count": untested.len(),
        "matched_to_stories": stories_of.len(),
        "by_component": by_component,
        "without_test": without_test,
        "known_problems": known_problems,
    })
}

impl Analyzer {
    /// The project's NCRs of every status, newest first. Empty when NCRs are not used, or when the
    /// NCR types are already analysed as requirements.
    pub async fn fetch_ncrs(&self, project: &str) -> Result<Vec<Issue>> {
        Ok(self.fetch_ncrs_with_note(project).await?.0)
    }

    /// The NCRs the analysis uses (none when turned off), with a note about the NCR type setting.
    pub async fn fetch_ncrs_with_note(
        &self,
        project: &str,
    ) -> Result<(Vec<Issue>, Option<String>)> {
        if !self.s.use_ncrs {
            return Ok((vec![], None));
        }
        self.fetch_ncrs_noted(project).await
    }

    /// The project's NCRs of every status, newest first, whether or not the analysis uses them.
    pub async fn fetch_ncrs_all(&self, project: &str) -> Result<Vec<Issue>> {
        Ok(self.fetch_ncrs_noted(project).await?.0)
    }

    /// Like [`Self::fetch_ncrs_all`], with a note when the NCR issue type setting does not
    /// match the project (see [`Self::ncr_types_for`]).
    pub async fn fetch_ncrs_noted(&self, project: &str) -> Result<(Vec<Issue>, Option<String>)> {
        let (types, note) = self.ncr_types_for(project).await;
        if types.is_empty() {
            return Ok((vec![], note));
        }
        let ncrs = self
            .jira
            .search(
                &format!(
                    "project = \"{project}\" AND issuetype in ({}) ORDER BY created DESC",
                    crate::types::jql_list(&types)
                ),
                MAX_NCRS,
            )
            .await?;
        tracing::info!("{project}: {} non-conformance reports", ncrs.len());
        Ok((ncrs, note))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Link;

    fn issue(key: &str, summary: &str, comps: &[&str]) -> Issue {
        Issue {
            key: key.into(),
            summary: summary.into(),
            components: comps.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn related_ncrs_by_link_and_words() {
        let story = issue("S-1", "Apply discount code at checkout", &["Checkout"]);
        let vat = issue(
            "N-1",
            "Invoice shows wrong VAT for discounted orders at checkout",
            &[],
        );
        let linked = Issue {
            links: vec![Link {
                link_type: "Relates".into(),
                direction: "outward".into(),
                key: "S-1".into(),
                issue_type: "Story".into(),
            }],
            ..issue("N-2", "Something unrelated", &[])
        };
        let other = issue("N-3", "Login page slow on mobile", &["Checkout"]);
        let ncrs = vec![other, vat, linked];
        // a second story about discounts: the VAT NCR matches the first one better
        let stories = [story, issue("S-2", "Show discount banner", &[])];
        let rel = relate(&stories, &ncrs);
        let keys: Vec<&str> = rel["S-1"].iter().map(|n| n.key.as_str()).collect();
        assert_eq!(keys, ["N-2", "N-1"]);
        assert!(!rel.contains_key("S-2"), "{:?}", rel.keys());
        assert_eq!(story_section(&[]), "");
        assert!(story_section(&rel["S-1"]).contains("N-1 [status unknown]"));
    }

    #[test]
    fn insights_count_per_component() {
        let mut a = issue("N-1", "a", &["Cart"]);
        a.severity = "Major".into();
        let mut b = issue("N-2", "b", &["Cart"]);
        b.done = true;
        let c = issue("N-3", "c", &[]);
        let test = Issue {
            links: vec![Link {
                link_type: "Tests".into(),
                direction: "outward".into(),
                key: "N-2".into(),
                issue_type: "NCR".into(),
            }],
            ..issue("T-1", "t", &[])
        };
        let v = insights(&[a, b, c], &[test], &BTreeMap::new(), &[]);
        assert_eq!(v["total"], 3);
        assert_eq!(v["open"], 2);
        assert_eq!(v["by_component"][0]["component"], "Cart");
        assert_eq!(v["by_component"][0]["open"], 1);
        assert_eq!(v["by_component"][0]["severity"]["Major"], 1);
        assert_eq!(v["without_test_count"], 2);
    }
}
