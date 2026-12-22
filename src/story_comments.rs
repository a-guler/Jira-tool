//! The comments on a story, for the analysis: decisions and corrections are often written there
//! and not in the description.
use std::collections::BTreeMap;

use serde_json::json;

use crate::analyzer::{clip, Analyzer};
use crate::models::{Issue, IssueComment};

/// Comments of one story the AI gets, and characters of one.
const NEWEST: usize = 6;
const LONGEST: usize = 700;
/// A shorter comment ("done", "+1") says nothing about the requirement.
const SHORTEST: usize = 20;

/// The app wrote this comment: its findings, answers it knows already, and open questions.
fn own(t: &str) -> bool {
    let asked =
        regex::Regex::new(r"^(Questions about \S+ before testing|Test öncesi \S+ hakkında)");
    t.contains("Jira Test Assistant") || asked.is_ok_and(|r| r.is_match(t))
}

/// The comments worth reading: the newest ones, the newest first, without names.
pub fn useful(all: &[IssueComment]) -> Vec<String> {
    let words = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut newest: Vec<&IssueComment> = all.iter().collect();
    newest.sort_by(|a, b| b.at.cmp(&a.at));
    newest
        .iter()
        .map(|c| (c, words(&c.text)))
        .filter(|(_, t)| t.chars().count() >= SHORTEST && !own(t))
        .take(NEWEST)
        .map(|(c, t)| {
            let day = c.at.get(..10).unwrap_or_default();
            format!("[{day}] {}", clip(&t, LONGEST))
        })
        .collect()
}

/// The part of a story's prompt with its comments (empty without any).
pub fn story_section(comments: &[String]) -> String {
    if comments.is_empty() {
        return String::new();
    }
    let list: Vec<String> = comments.iter().map(|c| format!("  - {c}")).collect();
    format!(
        "Comments on the requirement, newest first. Where one decides, corrects or adds to the \
         behaviour, it counts like the description, and a newer one wins over an older one. \
         Ignore questions without an answer and talk about progress:\n{}",
        list.join("\n")
    )
}

impl Analyzer {
    /// The useful comments of each story. Only stories changed since the last time are read.
    pub async fn story_comments(
        &self,
        project: &str,
        reqs: &[Issue],
    ) -> anyhow::Result<BTreeMap<String, Vec<String>>> {
        let mut out = BTreeMap::new();
        if !self.s.story_comments {
            return Ok(out);
        }
        let item = |key: &str| format!("comments:{key}");
        let mut read: Vec<&Issue> = vec![];
        for r in reqs {
            // without a date it cannot be told whether something changed
            let known = match r.updated.is_empty() {
                true => None,
                false => self
                    .store
                    .cached_result(project, &item(&r.key), &r.updated)?,
            };
            match known.and_then(|v| serde_json::from_value::<Vec<String>>(v).ok()) {
                Some(c) => {
                    out.insert(r.key.clone(), c);
                }
                None => read.push(r),
            }
        }
        if !read.is_empty() {
            let keys: Vec<String> = read.iter().map(|r| r.key.clone()).collect();
            let found = self.jira.comments(&keys).await?;
            for r in read {
                let Some(all) = found.get(&r.key) else {
                    continue;
                };
                let c = useful(all);
                self.store
                    .put_cached_result(project, &item(&r.key), &r.updated, &json!(c))?;
                out.insert(r.key.clone(), c);
            }
        }
        out.retain(|_, c| !c.is_empty());
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: &str, text: &str) -> IssueComment {
        IssueComment {
            at: format!("{day}T10:00:00.000+0300"),
            by: "Ayla".into(),
            by_id: "ayla".into(),
            text: text.into(),
        }
    }

    #[test]
    fn only_comments_that_say_something() {
        let all = [
            at(
                "2026-12-01",
                "The limit is 5 attempts,\nnot 3 as written above.",
            ),
            at("2026-12-03", "done"),
            at(
                "2026-12-04",
                "Verification check by Jira Test Assistant: Verified. All fine here.",
            ),
            at(
                "2026-12-04",
                "Questions about SHOP-1 before testing: # Which limit?",
            ),
            at("2026-12-05", "Decided today: the lock lasts 15 minutes."),
        ];
        let c = useful(&all);
        assert_eq!(
            c,
            [
                "[2026-12-05] Decided today: the lock lasts 15 minutes.",
                "[2026-12-01] The limit is 5 attempts, not 3 as written above.",
            ]
        );
        // who wrote it is not the AI's business
        assert!(!story_section(&c).contains("Ayla"));
        assert!(story_section(&[]).is_empty());
        let many: Vec<IssueComment> = (10..25)
            .map(|d| {
                at(
                    &format!("2026-12-{d}"),
                    "A long enough comment about the story",
                )
            })
            .collect();
        assert_eq!(useful(&many).len(), NEWEST);
        assert!(useful(&many)[0].starts_with("[2026-12-24]"));
    }
}
