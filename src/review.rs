//! Field review: the AI checks stories, bugs, NCRs and tests for a wrong or missing component,
//! priority, severity or labels, and tests that look linked to the wrong story. The results are
//! suggestions the user applies to Jira, or dismisses.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use futures::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ai::{Entries, Learned, NoAnswers};
use crate::ai_work::Work;
use crate::analyzer::{language_rule, wait_cancelled, Analyzer, Cancelled};
use crate::fit;
use crate::jira::FieldChange;
use crate::models::Issue;
use crate::progress::{Stage, Tracker};
use crate::store::FieldSuggestion;

pub const REVIEW_SYSTEM: &str = "You are a meticulous Jira QA lead. You check whether issues are \
classified correctly and suggest corrections. You get the project's allowed components, priorities, \
severities and the labels in use, then a list of issues (stories, bugs, NCRs = non-conformance \
reports, and test cases) with their current values.
For each issue, suggest a correction ONLY when a value is clearly wrong, missing or inconsistent:
- component: the component(s) the issue belongs to, chosen from the allowed list only. `suggested` is \
  the full corrected list, comma-separated.
- priority: one value from the allowed list, judged by impact and urgency (e.g. data loss, security, \
  money, many users -> higher; cosmetic -> lower). Do not change a priority for small differences.
- severity: only for bugs and NCRs, and only when severities are given; one value from the list, \
  judged by the technical impact described.
- labels: the full corrected label list, comma-separated. Fix typos and inconsistent variants of \
  labels in use (e.g. 'regresion' -> 'regression'), add an obviously missing common label. Prefer \
  labels already used in the project; never invent many new ones. Labels contain no spaces.
- link: only for test cases. When the test clearly verifies a different story than the one(s) it is \
  linked to, or is linked to none although one of its candidate stories clearly matches, set \
  `suggested` to that story's key.
For every suggestion give a short `reason` (one sentence, concrete) and `confidence` 0-100 (how sure \
you are; below 50 means do not suggest it at all).
Return one entry in `issues` for every issue you were given; `suggestions` may be empty. Most issues \
are fine: suggest nothing for them.";

/// Bump when the prompt or the result format changes, so cached reviews are not re-used.
const REVIEW_VERSION: &str = "review-2";
/// Suggestions below this confidence are not shown.
const MIN_CONFIDENCE: i64 = 50;
/// Issues per AI request.
const BATCH: usize = 8;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FieldReview {
    pub issues: Vec<IssueReview>,
}

#[derive(Debug, Deserialize, JsonSchema, serde::Serialize, Clone)]
pub struct IssueReview {
    /// Jira key of the issue
    pub key: String,
    pub suggestions: Vec<FieldFix>,
}

#[derive(Debug, Deserialize, JsonSchema, serde::Serialize, Clone)]
pub struct FieldFix {
    /// component | priority | severity | labels | link
    #[schemars(extend("enum" = ["component", "priority", "severity", "labels", "link"]))]
    pub field: String,
    /// The corrected value; for component and labels the full list, comma-separated; for link a story key
    pub suggested: String,
    /// One concrete sentence: why
    pub reason: String,
    /// 0-100
    #[serde(default = "likely")]
    #[schemars(range(min = 0, max = 100))]
    pub confidence: i64,
}

/// How sure the AI is when it does not say.
fn likely() -> i64 {
    60
}

/// What the project allows, sent with every request.
struct Vocabulary {
    components: Vec<String>,
    priorities: Vec<String>,
    severities: Vec<String>,
    labels: Vec<String>,
}

fn list(v: &[String]) -> String {
    if v.is_empty() {
        "(none given)".into()
    } else {
        v.join(", ")
    }
}

fn split(v: &str) -> Vec<String> {
    v.split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

/// Map `v` to the spelling in `allowed` (case-insensitive). With an empty list anything goes.
fn canonical(v: &str, allowed: &[String]) -> Option<String> {
    if allowed.is_empty() {
        return Some(v.trim().to_string()).filter(|x| !x.is_empty());
    }
    allowed
        .iter()
        .find(|a| a.eq_ignore_ascii_case(v.trim()))
        .cloned()
}

fn same_set(a: &[String], b: &[String]) -> bool {
    let n = |v: &[String]| v.iter().map(|x| x.to_lowercase()).collect::<BTreeSet<_>>();
    n(a) == n(b)
}

/// Words of a text for a rough "is this test about that story" match.
fn words(t: &str) -> BTreeSet<String> {
    t.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
        .map(String::from)
        .collect()
}

/// Turn the AI's suggestion into a checked one; None when it is invalid or changes nothing.
fn check(
    fix: &FieldFix,
    issue: &Issue,
    voc: &Vocabulary,
    severity_on: bool,
    story_keys: &BTreeSet<String>,
    linked: &[String],
    test_type: &str,
) -> Option<FieldSuggestion> {
    let field = match fix.field.trim().to_lowercase().as_str() {
        "component" | "components" => "component",
        "priority" => "priority",
        "severity" => "severity",
        "label" | "labels" => "labels",
        "link" | "links" | "story" => "link",
        _ => return None,
    };
    if fix.confidence < MIN_CONFIDENCE {
        return None;
    }
    let is_test = issue.issue_type.eq_ignore_ascii_case(test_type);
    let (current, suggested) = match field {
        "component" => {
            let new: Vec<String> = split(&fix.suggested)
                .iter()
                .filter_map(|c| canonical(c, &voc.components))
                .collect();
            if new.is_empty() || same_set(&new, &issue.components) {
                return None;
            }
            (issue.components.join(", "), new.join(", "))
        }
        "priority" => {
            let new = canonical(&fix.suggested, &voc.priorities)?;
            if new.eq_ignore_ascii_case(&issue.priority) {
                return None;
            }
            (issue.priority.clone(), new)
        }
        "severity" => {
            if !severity_on || is_test {
                return None;
            }
            let new = canonical(&fix.suggested, &voc.severities)?;
            if new.eq_ignore_ascii_case(&issue.severity) {
                return None;
            }
            (issue.severity.clone(), new)
        }
        "labels" => {
            let new: Vec<String> = split(&fix.suggested)
                .into_iter()
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join("-"))
                .collect();
            if new.is_empty() || same_set(&new, &issue.labels) {
                return None;
            }
            (issue.labels.join(", "), new.join(", "))
        }
        _ => {
            // link: a test should cover another story
            let key = fix.suggested.trim().to_uppercase();
            if !is_test || !story_keys.contains(&key) || linked.contains(&key) {
                return None;
            }
            (linked.join(", "), key)
        }
    };
    Some(FieldSuggestion {
        issue_key: issue.key.clone(),
        issue_type: issue.issue_type.clone(),
        summary: issue.summary.clone(),
        field: field.into(),
        current,
        suggested,
        reason: fix.reason.trim().to_string(),
        confidence: fix.confidence.clamp(0, 100),
        ..Default::default()
    })
}

/// What accepting a suggestion does to the issue as it is in Jira now.
#[derive(Debug)]
pub enum Accept {
    /// Change the field; the note says what else was kept.
    Set(FieldChange, Option<String>),
    /// Jira has the suggested value already.
    Already,
    /// Somebody changed the field since the check: its value now. Ask again.
    Changed(String),
}

/// A labels or components change made from the lists at the time of the check, applied to the
/// list as it is now: only what the suggestion adds and takes out changes. Returns the new list
/// and what was added in Jira since the check (which stays).
fn merge_list(
    checked: &[String],
    suggested: &[String],
    now: &[String],
) -> (Vec<String>, Vec<String>) {
    let has = |v: &[String], x: &str| v.iter().any(|y| y.eq_ignore_ascii_case(x));
    let mut out: Vec<String> = now
        .iter()
        .filter(|x| !has(checked, x) || has(suggested, x))
        .cloned()
        .collect();
    for x in suggested {
        if !has(checked, x) && !has(&out, x) {
            out.push(x.clone());
        }
    }
    let since = now
        .iter()
        .filter(|x| !has(checked, x) && !has(suggested, x))
        .cloned()
        .collect();
    (out, since)
}

/// Accept suggestion `s` on `issue`, read from Jira just now (None for a link, which is a new
/// issue link).
pub fn accept(s: &FieldSuggestion, issue: &Issue) -> Option<Accept> {
    let lists = |now: &[String], change: fn(Vec<String>) -> FieldChange| {
        // the suggestion keeps lists as text; a name with a comma in it is compared as text too
        let as_text = |v: &[String]| split(&v.join(", "));
        let (checked, suggested) = (split(&s.current), split(&s.suggested));
        let (new, since) = if as_text(now) == now {
            merge_list(&checked, &suggested, now)
        } else {
            // a name with a comma cannot be told apart in the text: only add what is missing
            let has = |x: &String| as_text(now).iter().any(|y| y.eq_ignore_ascii_case(x));
            let mut out = now.to_vec();
            out.extend(suggested.iter().filter(|x| !has(x)).cloned());
            (out, vec![])
        };
        if same_set(&new, now) {
            return Accept::Already;
        }
        let note = (!since.is_empty()).then(|| {
            format!(
                "kept what was added in Jira since the check: {}",
                since.join(", ")
            )
        });
        Accept::Set(change(new), note)
    };
    let one = |now: &str, change: fn(String) -> FieldChange| {
        if now.eq_ignore_ascii_case(&s.suggested) {
            Accept::Already
        } else if !now.eq_ignore_ascii_case(if s.current == "-" { "" } else { &s.current }) {
            Accept::Changed(now.to_string())
        } else {
            Accept::Set(change(s.suggested.clone()), None)
        }
    };
    Some(match s.field.as_str() {
        "component" => lists(&issue.components, FieldChange::Components),
        "labels" => lists(&issue.labels, FieldChange::Labels),
        "priority" => one(&issue.priority, FieldChange::Priority),
        "severity" => one(&issue.severity, FieldChange::Severity),
        _ => return None,
    })
}

impl Analyzer {
    /// Review the fields of the project's stories, bugs, NCRs and tests. Saves the suggestions and
    /// returns a summary.
    pub async fn review_fields(&self, project: &str, tracker: &Tracker) -> Result<Value> {
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::Fetch);
        let fetched = self.fetch_all(project).await?;
        // the fields of the stories to work on are checked; a test may belong to a finished one
        let mut issues: Vec<Issue> = fetched.reqs.clone();
        let (reqs, mut tests) = (fetched.all(), fetched.tests);
        // those of another project have its components and labels
        tests.retain(|t| crate::portfolio::read::project_of(&t.key) == project);
        let (ncr_types, _) = self.ncr_types_for(project).await;
        let ncr_types: Vec<String> = ncr_types
            .into_iter()
            .filter(|t| {
                !self
                    .s
                    .requirement_types
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case(t))
            })
            .collect();
        if !ncr_types.is_empty() {
            let types = crate::types::jql_list(&ncr_types);
            let ncrs = self
                .jira
                .search(
                    &format!("project = \"{project}\" AND issuetype in ({types}) ORDER BY key"),
                    2000,
                )
                .await?;
            let have: BTreeSet<String> = issues.iter().map(|i| i.key.clone()).collect();
            issues.extend(ncrs.into_iter().filter(|i| !have.contains(&i.key)));
        }
        let story_keys: BTreeSet<String> = reqs.iter().map(|i| i.key.clone()).collect();
        // test -> stories it is linked to (links are listed on either side)
        let mut linked: HashMap<String, Vec<String>> = HashMap::new();
        for t in &tests {
            for l in &t.links {
                if story_keys.contains(&l.key) {
                    linked.entry(t.key.clone()).or_default().push(l.key.clone());
                }
            }
        }
        for r in &reqs {
            for l in &r.links {
                let e = linked.entry(l.key.clone()).or_default();
                if !e.contains(&r.key) {
                    e.push(r.key.clone());
                }
            }
        }
        // the steps say what a test is about, where its description does not
        let with_story = linked.keys().cloned().collect();
        let _ = self.read_steps(&mut tests, &with_story).await;
        issues.extend(tests.iter().cloned());

        // What the project allows
        let seen = |f: &dyn Fn(&Issue) -> Vec<String>| -> Vec<String> {
            let mut count: BTreeMap<String, usize> = BTreeMap::new();
            for i in &issues {
                for v in f(i) {
                    if !v.is_empty() {
                        *count.entry(v).or_default() += 1;
                    }
                }
            }
            let mut v: Vec<(String, usize)> = count.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            v.into_iter().map(|x| x.0).collect()
        };
        let mut components = self.jira.components(project).await.unwrap_or_default();
        if components.is_empty() {
            components = seen(&|i| i.components.clone());
        }
        let mut priorities = self.jira.priorities().await.unwrap_or_default();
        if priorities.is_empty() {
            priorities = seen(&|i| vec![i.priority.clone()]);
        }
        let mut severities = self.s.severity_values.clone();
        if severities.is_empty() {
            severities = self.jira.severities().await.unwrap_or_default();
        }
        if severities.is_empty() {
            severities = seen(&|i| vec![i.severity.clone()]);
        }
        // numbers without a setting: 1 is the most severe
        if self.s.severity_values.is_empty()
            && !severities.is_empty()
            && severities.iter().all(|v| v.trim().parse::<f64>().is_ok())
        {
            severities.sort_by(|a, b| {
                let n = |x: &String| x.trim().parse::<f64>().unwrap_or(0.0);
                n(a).total_cmp(&n(b))
            });
        }
        let severity_on = !self.s.severity_field.is_empty()
            || !self.jira.severities().await.unwrap_or_default().is_empty();
        let mut labels = seen(&|i| i.labels.clone());
        labels.truncate(150);
        let voc = Vocabulary {
            components,
            priorities,
            severities: if severity_on { severities } else { vec![] },
            labels,
        };
        let context = format!(
            "Project {project}.\nAllowed components: {}\nPriorities (highest first): {}\nSeverities (most severe first): {}\nLabels in use (most used first): {}\nNCR issue types: {}\nTest case issue type: {}",
            list(&voc.components),
            list(&voc.priorities),
            if severity_on { list(&voc.severities) } else { "(not used: never suggest severity)".into() },
            list(&voc.labels),
            list(&ncr_types),
            self.s.test_issue_type,
        );
        let system = format!("{REVIEW_SYSTEM}{}", language_rule(&self.s.output_language));

        // One block per issue
        let story_words: Vec<(String, String, BTreeSet<String>)> = reqs
            .iter()
            .map(|r| {
                (
                    r.key.clone(),
                    r.summary.clone(),
                    words(&format!("{} {}", r.summary, r.description)),
                )
            })
            .collect();
        let summary_of: HashMap<&str, &Issue> = reqs.iter().map(|r| (r.key.as_str(), r)).collect();
        let block = |i: &Issue| -> String {
            let mut b = format!(
                "\n=== {} [{}] {}\nStatus: {} | Priority: {} | Severity: {} | Components: {} | Labels: {}\nDescription: {}",
                i.key,
                i.issue_type,
                i.summary,
                i.status,
                if i.priority.is_empty() { "(none)" } else { &i.priority },
                if !severity_on { "(not used)" } else if i.severity.is_empty() { "(none)" } else { &i.severity },
                if i.components.is_empty() { "(none)".into() } else { i.components.join(", ") },
                if i.labels.is_empty() { "(none)".into() } else { i.labels.join(", ") },
                fit::text(&i.key, &i.test_text(), fit::ISSUE),
            );
            if i.issue_type.eq_ignore_ascii_case(&self.s.test_issue_type) {
                let links = linked.get(&i.key).cloned().unwrap_or_default();
                b.push_str("\nLinked stories: ");
                if links.is_empty() {
                    b.push_str("(none)");
                }
                for k in &links {
                    if let Some(s) = summary_of.get(k.as_str()) {
                        b.push_str(&format!(
                            "{k} \"{}\" {{{}}}; ",
                            s.summary,
                            s.components.join(", ")
                        ));
                    }
                }
                // a few stories that look related, for link suggestions
                let mine = words(&format!("{} {}", i.summary, i.test_text()));
                let mut cand: Vec<(usize, &String, &String)> = story_words
                    .iter()
                    .map(|(k, s, w)| (w.intersection(&mine).count(), k, s))
                    .filter(|(n, k, _)| *n >= 2 && !links.contains(k))
                    .collect();
                cand.sort_by_key(|c| std::cmp::Reverse(c.0));
                if !cand.is_empty() {
                    b.push_str("\nCandidate stories: ");
                    for (_, k, s) in cand.iter().take(3) {
                        b.push_str(&format!("{k} \"{s}\"; "));
                    }
                }
            }
            b
        };

        // Re-use earlier reviews of unchanged issues
        let mut results: Vec<IssueReview> = Vec::new();
        let mut todo: Vec<(String, String, String)> = Vec::new(); // key, block, fingerprint
        for i in &issues {
            let b = block(i);
            let fp = self.fingerprint(
                Work::Checks,
                &format!("{REVIEW_VERSION}{system}"),
                &format!("{context}\n{b}"),
            );
            let item = format!("review:{}", i.key);
            match self
                .store
                .cached_result(project, &item, &fp)?
                .and_then(|v| serde_json::from_value::<IssueReview>(v).ok())
            {
                Some(r) => results.push(r),
                None => todo.push((i.key.clone(), b, fp)),
            }
        }
        tracker.set_total(issues.len());
        tracker.reused(results.len());
        tracker.stage(Stage::Review);

        let batches: Vec<Vec<(String, String, String)>> =
            fit::batches(todo.clone(), BATCH, |b| &b.1);
        let head = format!("{context}\n\nISSUES TO CHECK");
        let (head, system, learned) = (head.as_str(), system.as_str(), &Learned::default());
        // the reviews of a batch, the issues without one, and why
        type Batch = (Vec<IssueReview>, Vec<String>, Option<anyhow::Error>);
        let fresh: Vec<Batch> = stream::iter(batches)
            .map(|batch| async move {
                let stop = || tracker.cancelled() || tracker.over_budget();
                let keys = || batch.iter().map(|b| b.0.clone()).collect::<Vec<_>>();
                if stop() {
                    return (vec![], keys(), None);
                }
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head,
                    entries: batch.iter().map(|b| (b.0.clone(), b.1.clone())).collect(),
                    learned,
                    stop: &stop,
                };
                let call = question.each(true, |r: FieldReview| {
                    let named = |x: IssueReview| (x.key.clone(), x);
                    r.issues.into_iter().map(named).collect()
                });
                let mut answers = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return (vec![], keys(), None),
                };
                let (mut got, mut failed) = (vec![], vec![]);
                for (i, (key, _, fp)) in batch.iter().enumerate() {
                    let suggestions = match answers.found.remove(&i) {
                        Some(r) => r.suggestions,
                        // an issue the AI has nothing to say about is fine
                        None if answers.silent.contains(&i) => vec![],
                        None => {
                            failed.push(key.clone());
                            continue;
                        }
                    };
                    let key = key.clone();
                    let rev = IssueReview { key, suggestions };
                    if let Ok(v) = serde_json::to_value(&rev) {
                        let item = format!("review:{}", rev.key);
                        let _ = self.store.put_cached_result(project, &item, fp, &v);
                    }
                    got.push(rev);
                }
                tracker.batch_done(got.len(), failed.len());
                (got, failed, answers.error)
            })
            .buffer_unordered(self.s.ai_concurrency.max(1))
            .collect()
            .await;
        if tracker.cancelled() {
            return Err(Cancelled.into());
        }
        let (mut unchecked, mut why) = (vec![], None);
        for (got, failed, e) in fresh {
            results.extend(got);
            unchecked.extend(failed);
            why = why.or(e);
        }
        if results.is_empty() && !unchecked.is_empty() && !tracker.over_budget() {
            return Err(NoAnswers {
                what: "issues",
                of: unchecked.len(),
                why: why.map_or_else(String::new, |e| format!("{e:#}")),
            }
            .into());
        }

        // Check every suggestion against the issue and what the project allows
        let by_key: HashMap<&str, &Issue> = issues.iter().map(|i| (i.key.as_str(), i)).collect();
        let mut out: Vec<FieldSuggestion> = Vec::new();
        for r in &results {
            let Some(issue) = by_key.get(r.key.as_str()) else {
                continue;
            };
            let links = linked.get(&r.key).cloned().unwrap_or_default();
            let mut fields_done = BTreeSet::new();
            for f in &r.suggestions {
                if let Some(s) = check(
                    f,
                    issue,
                    &voc,
                    severity_on,
                    &story_keys,
                    &links,
                    &self.s.test_issue_type,
                ) {
                    if fields_done.insert(s.field.clone()) {
                        out.push(s);
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.confidence
                .cmp(&a.confidence)
                .then(a.issue_key.cmp(&b.issue_key))
        });
        let saved = self.store.replace_suggestions(project, &out, &unchecked)?;
        let mut by_field: BTreeMap<&str, usize> = BTreeMap::new();
        for s in &out {
            *by_field.entry(s.field.as_str()).or_default() += 1;
        }
        tracker.stage(Stage::Finished);
        Ok(json!({
            "project": project,
            "issues_checked": issues.len(),
            "reused": issues.len() - todo.len(),
            "suggestions": saved,
            "failed": unchecked.len(),
            "why": why.map(|e| format!("{e:#}")),
            "by_field": by_field,
            "severity_used": severity_on,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voc() -> Vocabulary {
        Vocabulary {
            components: vec!["Cart".into(), "Checkout".into()],
            priorities: vec![
                "Highest".into(),
                "High".into(),
                "Medium".into(),
                "Low".into(),
            ],
            severities: vec!["Critical".into(), "Major".into(), "Minor".into()],
            labels: vec![],
        }
    }

    fn fix(field: &str, v: &str, c: i64) -> FieldFix {
        FieldFix {
            field: field.into(),
            suggested: v.into(),
            reason: "r".into(),
            confidence: c,
        }
    }

    #[test]
    fn accepting_keeps_what_changed_in_jira_since() {
        let s = |field: &str, current: &str, suggested: &str| FieldSuggestion {
            field: field.into(),
            current: current.into(),
            suggested: suggested.into(),
            ..Default::default()
        };
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let issue = Issue {
            labels: v(&["web", "release-blocker"]),
            components: v(&["Cart, checkout", "Search"]),
            priority: "Low".into(),
            ..Default::default()
        };
        // the label added since the check stays; what the suggestion takes out goes
        match accept(&s("labels", "web", "web, login"), &issue) {
            Some(Accept::Set(FieldChange::Labels(l), Some(note))) => {
                assert_eq!(l, v(&["web", "release-blocker", "login"]));
                assert!(note.contains("release-blocker"));
            }
            x => panic!("{x:?}"),
        }
        match accept(&s("labels", "web", "login"), &issue) {
            Some(Accept::Set(FieldChange::Labels(l), _)) => {
                assert_eq!(l, v(&["release-blocker", "login"]))
            }
            x => panic!("{x:?}"),
        }
        assert!(matches!(
            accept(&s("labels", "web", "Web, release-blocker"), &issue),
            Some(Accept::Already)
        ));
        // a component name with a comma is not taken apart
        match accept(
            &s(
                "component",
                "Cart, checkout, Search",
                "Cart, checkout, Search, Payment",
            ),
            &issue,
        ) {
            Some(Accept::Set(FieldChange::Components(c), _)) => {
                assert_eq!(c, v(&["Cart, checkout", "Search", "Payment"]))
            }
            x => panic!("{x:?}"),
        }
        // a single value changed since the check: ask again
        assert!(matches!(
            accept(&s("priority", "High", "Highest"), &issue),
            Some(Accept::Changed(now)) if now == "Low"
        ));
        assert!(matches!(
            accept(&s("priority", "Low", "Highest"), &issue),
            Some(Accept::Set(FieldChange::Priority(_), None))
        ));
        assert!(accept(&s("link", "", "P-1"), &issue).is_none());
    }

    #[test]
    fn suggestions_are_checked() {
        let issue = Issue {
            key: "P-1".into(),
            issue_type: "Bug".into(),
            priority: "Low".into(),
            components: vec!["Cart".into()],
            labels: vec!["regresion".into()],
            ..Default::default()
        };
        let keys: BTreeSet<String> = ["P-2".to_string()].into();
        let c = |f: FieldFix| check(&f, &issue, &voc(), true, &keys, &[], "Test");
        // spelled as Jira has it; only allowed values
        assert_eq!(
            c(fix("Components", "checkout", 80)).unwrap().suggested,
            "Checkout"
        );
        assert!(c(fix("component", "Payments", 80)).is_none());
        assert!(c(fix("component", "cart", 80)).is_none()); // no change
        assert_eq!(c(fix("priority", "high", 70)).unwrap().current, "Low");
        assert!(c(fix("priority", "High", 30)).is_none()); // not sure enough
        assert_eq!(c(fix("severity", "major", 90)).unwrap().suggested, "Major");
        assert_eq!(
            c(fix("labels", "regression, ui fix", 90))
                .unwrap()
                .suggested,
            "regression, ui-fix"
        );
        assert!(c(fix("link", "P-2", 90)).is_none()); // not a test
        assert!(c(fix("colour", "red", 90)).is_none());
        // severity off: never
        assert!(check(
            &fix("severity", "Major", 90),
            &issue,
            &voc(),
            false,
            &keys,
            &[],
            "Test"
        )
        .is_none());
        let test = Issue {
            key: "P-9".into(),
            issue_type: "Test".into(),
            ..Default::default()
        };
        assert_eq!(
            check(
                &fix("link", "p-2", 90),
                &test,
                &voc(),
                true,
                &keys,
                &[],
                "Test"
            )
            .unwrap()
            .suggested,
            "P-2"
        );
        assert!(check(
            &fix("link", "P-3", 90),
            &test,
            &voc(),
            true,
            &keys,
            &[],
            "Test"
        )
        .is_none());
        assert!(check(
            &fix("link", "P-2", 90),
            &test,
            &voc(),
            true,
            &keys,
            &["P-2".into()],
            "Test"
        )
        .is_none());
    }
}
