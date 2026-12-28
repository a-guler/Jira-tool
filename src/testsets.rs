//! Test sets: the project's sets with their tests, and suggestions for grouping tests into sets.
//!
//! Members are read through Xray's REST API on Server / Data Center, or else from the set's issue
//! links. Suggestions: new sets (AI, by feature or flow within each component), tests to add to an
//! existing set that fits, tests that don't belong in their set, plus a smoke set and an NCR
//! regression set built without AI. Nothing changes in Jira until the user applies a suggestion.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use futures::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{Entries, Learned, NoAnswers};
use crate::ai_work::Work;
use crate::analyzer::{clip, coverage_map, language_rule, wait_cancelled, Analyzer, Cancelled};
use crate::answer::jira_key;
use crate::models::{Issue, Link};
use crate::progress::{Stage, Tracker};
use crate::types::{jql_list, match_types};

pub const GROUP_SYSTEM: &str = "You are a test manager organising a project's test cases into test \
sets: groups of tests a tester runs together. You get the project's existing test sets and a list \
of test cases from one component, each with the stories it tests and the sets it is already in.
- groups: group the tests by feature or user flow (e.g. \"Checkout – discount codes\"), 2-25 tests \
  per group, each test in at most one group. Name each group shortly and say its purpose in one \
  sentence. When an existing set clearly covers the group's topic, set existing_set to that set's key \
  (the tests not yet in it will be suggested for it); otherwise leave existing_set empty. Leave out \
  tests that fit no group.
- misplaced: tests that are in an existing set whose topic they do not match, with a one-sentence reason.
Use only the test keys you were given.";

/// Bump when the prompt or the result format changes, so cached groupings are not re-used.
const GROUP_VERSION: &str = "group-1";
/// Most tests per AI request.
const CHUNK: usize = 80;
/// A suggested new set is left out when an existing set already holds this share of its tests.
const COVERED_SHARE: f64 = 0.8;

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Grouping {
    pub groups: Vec<Group>,
    #[serde(default)]
    pub misplaced: Vec<Misplaced>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct Group {
    pub name: String,
    /// One sentence
    pub purpose: String,
    /// Test keys
    pub tests: Vec<String>,
    /// Key of an existing set that covers this topic, or empty
    #[serde(default)]
    pub existing_set: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct Misplaced {
    pub test: String,
    /// Key of the set it is in
    pub set: String,
    pub reason: String,
}

/// Everything the test set views need, read from Jira.
pub struct SetData {
    pub set_type: Option<String>,
    pub note: Option<String>,
    pub xray: bool,
    pub sets: Vec<Issue>,
    /// set key -> test keys
    pub members: BTreeMap<String, Vec<String>>,
    pub tests: Vec<Issue>,
    pub reqs: Vec<Issue>,
    pub ncrs: Vec<Issue>,
}

impl SetData {
    /// The components a test belongs to: those of the stories it tests, else its own.
    pub fn components(&self, cov: &BTreeMap<String, Vec<Issue>>, t: &Issue) -> Vec<String> {
        let mut c: BTreeSet<String> = BTreeSet::new();
        for r in &self.reqs {
            if cov
                .get(&r.key)
                .is_some_and(|v| v.iter().any(|x| x.key == t.key))
            {
                c.extend(r.components.iter().cloned());
            }
        }
        if c.is_empty() {
            c.extend(t.components.iter().cloned());
        }
        c.into_iter().collect()
    }

    fn sets_of(&self, test: &str) -> Vec<String> {
        self.members
            .iter()
            .filter(|(_, m)| m.iter().any(|k| k == test))
            .map(|(s, _)| s.clone())
            .collect()
    }

    fn set_name(&self, key: &str) -> String {
        self.sets
            .iter()
            .find(|s| s.key == key)
            .map(|s| s.summary.clone())
            .unwrap_or_default()
    }

    /// The set that already holds most of `tests`, if it holds at least [`COVERED_SHARE`].
    fn covered_by(&self, tests: &[String]) -> Option<String> {
        if tests.is_empty() {
            return None;
        }
        self.members
            .iter()
            .map(|(s, m)| (s, tests.iter().filter(|t| m.contains(t)).count()))
            .filter(|(_, n)| *n as f64 >= COVERED_SHARE * tests.len() as f64)
            .max_by_key(|(_, n)| *n)
            .map(|(s, _)| s.clone())
    }
}

/// Sort "SHOP-9" before "SHOP-10".
pub fn key_order(k: &str) -> (String, u64) {
    let (p, n) = k.rsplit_once('-').unwrap_or((k, ""));
    (p.to_string(), n.parse().unwrap_or(0))
}

/// Test sets are named like "Test Set" (English and Turkish).
fn detect_set_types(known: &[String]) -> Vec<String> {
    known
        .iter()
        .filter(|k| {
            let n: String = k
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect();
            n == "testset"
                || n.contains("testset")
                || n.contains("testkümesi")
                || n.contains("testseti")
        })
        .cloned()
        .collect()
}

impl Analyzer {
    /// The test set issue type of the project (None: the project has none), with a note when it
    /// differs from the setting.
    pub async fn test_set_type_for(&self, project: &str) -> (Option<String>, Option<String>) {
        let want = self.s.test_set_type.trim().to_string();
        let known = self.issue_type_names(project).await;
        if known.is_empty() {
            return ((!want.is_empty()).then_some(want), None);
        }
        if let Some(t) = match_types(std::slice::from_ref(&want), &known)
            .into_iter()
            .next()
        {
            return (Some(t), None);
        }
        match detect_set_types(&known).into_iter().next() {
            Some(t) => {
                let note = format!(
                    "Test set issue type \"{want}\" does not exist in {project}; using \"{t}\". Put it in Settings → Tests and executions → Test set issue type."
                );
                (Some(t), Some(note))
            }
            None => (
                None,
                Some(format!(
                    "{project} has no test set issue type (\"{want}\" not found; it has: {}). Suggested sets can still be exported, but not created in Jira.",
                    known.join(", ")
                )),
            ),
        }
    }

    /// Read the sets, their members, the tests, stories (every status) and NCRs.
    pub async fn load_test_sets(&self, project: &str) -> Result<SetData> {
        self.load_sets(project, true).await
    }

    /// [`Self::load_test_sets`]; `with_ncrs` false: without reading the NCRs.
    pub async fn load_sets(&self, project: &str, with_ncrs: bool) -> Result<SetData> {
        let (set_type, note) = self.test_set_type_for(project).await;
        let types = jql_list(&self.requirement_types_for(project).await);
        let q_reqs = format!("project = \"{project}\" AND issuetype in ({types}) ORDER BY key");
        let q_tests = format!(
            "project = \"{project}\" AND issuetype = \"{}\" ORDER BY key",
            self.s.test_issue_type
        );
        let (reqs, tests, ncrs) = tokio::try_join!(
            self.jira.search(&q_reqs, 5000),
            self.jira.search(&q_tests, 5000),
            async {
                if with_ncrs {
                    self.fetch_ncrs_all(project).await
                } else {
                    Ok(vec![])
                }
            },
        )?;
        let mut tests = tests;
        tests.sort_by_key(|a| key_order(&a.key));
        let sets = match &set_type {
            Some(t) => {
                self.jira
                    .search(
                        &format!(
                            "project = \"{project}\" AND issuetype in ({}) ORDER BY key",
                            jql_list(std::slice::from_ref(t))
                        ),
                        1000,
                    )
                    .await?
            }
            None => vec![],
        };
        let test_keys: BTreeSet<&str> = tests.iter().map(|t| t.key.as_str()).collect();
        let set_keys: Vec<String> = sets.iter().map(|s| s.key.clone()).collect();
        let jira = &self.jira;
        let lists: Vec<(String, Result<Option<Vec<String>>>)> = stream::iter(set_keys)
            .map(|k| async move {
                let r = jira.test_set_tests(&k).await;
                (k, r)
            })
            .buffer_unordered(4)
            .collect()
            .await;
        let mut members = BTreeMap::new();
        let mut xray = false;
        for s in &sets {
            let from_api = lists
                .iter()
                .find(|(k, _)| k == &s.key)
                .and_then(|(_, r)| r.as_ref().ok().cloned().flatten());
            xray |= from_api.is_some();
            let keys = from_api.unwrap_or_else(|| {
                let tests = s
                    .links
                    .iter()
                    .filter(|l| test_keys.contains(l.key.as_str()));
                // the links a test joins a set with; others when the set has none of them
                let own = |l: &&Link| l.link_type.eq_ignore_ascii_case(&self.s.test_link_type);
                let any = tests.clone().any(|l| own(&l));
                tests
                    .filter(|l| !any || own(l))
                    .map(|l| l.key.clone())
                    .collect()
            });
            members.insert(s.key.clone(), keys);
        }
        Ok(SetData {
            set_type,
            note,
            xray,
            sets,
            members,
            tests,
            reqs,
            ncrs,
        })
    }

    /// The project's test sets with their tests, and every test with its sets.
    pub async fn test_sets_view(&self, project: &str) -> Result<Value> {
        let d = self.load_test_sets(project).await?;
        let cov = coverage_map(&d.reqs, &d.tests);
        let summary: HashMap<&str, &str> = d
            .tests
            .iter()
            .map(|t| (t.key.as_str(), t.summary.as_str()))
            .collect();
        // newest created first
        let mut newest: Vec<&Issue> = d.sets.iter().collect();
        newest.sort_by(|a, b| {
            b.created
                .cmp(&a.created)
                .then_with(|| key_order(&b.key).cmp(&key_order(&a.key)))
        });
        let sets: Vec<Value> = newest
            .into_iter()
            .map(|s| {
                let m = d.members.get(&s.key).cloned().unwrap_or_default();
                json!({
                    "key": s.key, "name": s.summary, "status": s.status, "created": s.created,
                    "tests": m.iter().map(|k| json!({"key": k, "summary": summary.get(k.as_str()).copied().unwrap_or("")})).collect::<Vec<_>>(),
                })
            })
            .collect();
        let tests: Vec<Value> = d
            .tests
            .iter()
            .map(|t| {
                json!({"key": t.key, "summary": t.summary, "components": d.components(&cov, t), "sets": d.sets_of(&t.key)})
            })
            .collect();
        let in_none = tests
            .iter()
            .filter(|t| t["sets"].as_array().is_none_or(Vec::is_empty))
            .count();
        Ok(json!({
            "project": project, "set_type": d.set_type, "note": d.note,
            "mode": if d.xray { "xray" } else { "links" },
            "sets": sets, "tests": tests, "tests_in_no_set": in_none,
        }))
    }

    /// Suggest how to group the project's tests into sets; saves and returns the suggestions.
    pub async fn suggest_test_sets(&self, project: &str, tracker: &Tracker) -> Result<Value> {
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::Fetch);
        let mut d = self.load_test_sets(project).await?;
        d.tests.retain(|t| !crate::repository::obsolete(&t.labels));
        let cov = coverage_map(&d.reqs, &d.tests);
        let test_keys: BTreeSet<String> = d.tests.iter().map(|t| t.key.clone()).collect();
        let mut out: Vec<Value> = Vec::new();

        // Without AI: a smoke set and an NCR regression set
        let prio = |p: &str| {
            matches!(
                p.to_lowercase().as_str(),
                "highest" | "high" | "blocker" | "critical"
            )
        };
        let smoke: Vec<String> = d
            .reqs
            .iter()
            .filter(|r| prio(&r.priority))
            .filter_map(|r| {
                cov.get(&r.key)
                    .and_then(|v| v.first())
                    .map(|t| t.key.clone())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if smoke.len() >= 3 && d.covered_by(&smoke).is_none() {
            out.push(json!({"kind": "new_set", "name": "Smoke tests",
                "purpose": "One test for each highest or high priority story: a quick check that the main functions work.",
                "tests": smoke, "source": "rule"}));
        }
        let mut ncr_tests: BTreeSet<String> = BTreeSet::new();
        for n in &d.ncrs {
            ncr_tests.extend(
                n.links
                    .iter()
                    .filter(|l| test_keys.contains(&l.key))
                    .map(|l| l.key.clone()),
            );
            for t in &d.tests {
                if t.links.iter().any(|l| l.key == n.key) {
                    ncr_tests.insert(t.key.clone());
                }
            }
        }
        let ncr_tests: Vec<String> = ncr_tests.into_iter().collect();
        if ncr_tests.len() >= 2 && d.covered_by(&ncr_tests).is_none() {
            out.push(json!({"kind": "new_set", "name": "NCR regression tests",
                "purpose": "Tests written for non-conformance reports: problems that must not come back.",
                "tests": ncr_tests, "source": "rule"}));
        }

        // With AI: groups per component
        let sets_text = if d.sets.is_empty() {
            "(none)".to_string()
        } else {
            d.sets
                .iter()
                .map(|s| {
                    let m = d.members.get(&s.key).cloned().unwrap_or_default();
                    format!(
                        "- {} \"{}\" ({} tests): {}{}",
                        s.key,
                        s.summary,
                        m.len(),
                        m.iter().take(30).cloned().collect::<Vec<_>>().join(", "),
                        if m.len() > 30 { ", …" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let story_of: HashMap<&str, Vec<&Issue>> = {
            let mut m: HashMap<&str, Vec<&Issue>> = HashMap::new();
            for r in &d.reqs {
                for t in cov.get(&r.key).into_iter().flatten() {
                    m.entry(t.key.as_str()).or_default().push(r);
                }
            }
            m
        };
        let mut buckets: BTreeMap<String, Vec<&Issue>> = BTreeMap::new();
        for t in &d.tests {
            let c = d
                .components(&cov, t)
                .into_iter()
                .next()
                .unwrap_or_else(|| "(no component)".into());
            buckets.entry(c).or_default().push(t);
        }
        let system = format!("{GROUP_SYSTEM}{}", language_rule(&self.s.output_language));
        // text before the tests, tests, fingerprint
        type Chunk = (String, Vec<(String, String)>, String);
        let mut chunks: Vec<Chunk> = Vec::new();
        let mut cached: Vec<Grouping> = Vec::new();
        for (comp, tests) in &buckets {
            for (i, chunk) in tests.chunks(CHUNK).enumerate() {
                let lines: Vec<String> = chunk
                    .iter()
                    .map(|t| {
                        let stories = story_of
                            .get(t.key.as_str())
                            .map(|v| {
                                v.iter()
                                    .take(3)
                                    .map(|r| format!("{} {}", r.key, clip(&r.summary, 80)))
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            })
                            .unwrap_or_else(|| "(none)".into());
                        let sets = d.sets_of(&t.key);
                        format!(
                            "- {} | {} | stories: {} | sets: {}",
                            t.key,
                            clip(&t.summary, 140),
                            stories,
                            if sets.is_empty() {
                                "(none)".into()
                            } else {
                                sets.join(", ")
                            }
                        )
                    })
                    .collect();
                let head = format!(
                    "Project {project}.\nEXISTING TEST SETS\n{sets_text}\n\nTESTS (component: {comp}{})",
                    if tests.len() > CHUNK { format!(", part {}", i + 1) } else { String::new() },
                );
                let user = format!("{head}\n{}", lines.join("\n"));
                let fp = self.fingerprint(Work::Checks, &format!("{GROUP_VERSION}{system}"), &user);
                let item = format!("group:{}", &fp[..16]);
                match self
                    .store
                    .cached_result(project, &item, &fp)?
                    .and_then(|v| serde_json::from_value::<Grouping>(v).ok())
                {
                    Some(g) => cached.push(g),
                    None => {
                        let keys = chunk.iter().map(|t| t.key.clone());
                        chunks.push((head, keys.zip(lines).collect(), fp));
                    }
                }
            }
        }
        tracker.set_total(chunks.len() + cached.len());
        tracker.reused(cached.len());
        tracker.stage(Stage::Group);
        let (system, learned) = (system.as_str(), &Learned::default());
        // the groupings of a part, whether tests are missing in it, and why
        type Answered = (Vec<Grouping>, bool, Option<anyhow::Error>);
        let fresh: Vec<Answered> = stream::iter(chunks)
            .map(|(head, entries, fp)| async move {
                let stop = || tracker.cancelled() || tracker.over_budget();
                if stop() {
                    return (vec![], true, None);
                }
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head: &head,
                    entries,
                    learned,
                    stop: &stop,
                };
                let r = tokio::select! {
                    r = question.together::<Grouping>() => r,
                    _ = wait_cancelled(tracker) => return (vec![], true, None),
                };
                if r.failed == 0 {
                    let (mut groups, mut misplaced) = (vec![], vec![]);
                    for g in &r.answers {
                        groups.extend(g.groups.iter().cloned());
                        misplaced.extend(g.misplaced.iter().cloned());
                    }
                    if let Ok(v) = serde_json::to_value(Grouping { groups, misplaced }) {
                        let item = format!("group:{}", &fp[..16]);
                        let _ = self.store.put_cached_result(project, &item, &fp, &v);
                    }
                }
                let none = usize::from(r.answers.is_empty());
                tracker.batch_done(1 - none, none);
                (r.answers, r.failed > 0, r.error)
            })
            .buffer_unordered(self.s.ai_concurrency.max(1))
            .collect()
            .await;
        if tracker.cancelled() {
            return Err(Cancelled.into());
        }
        let failed = fresh.iter().filter(|r| r.1).count();
        let mut groupings = cached;
        let mut why = None;
        for (g, _, e) in fresh {
            groupings.extend(g);
            why = why.or(e);
        }
        let why = why.map(|e| format!("{e:#}"));
        if groupings.is_empty() && failed > 0 && !tracker.over_budget() {
            return Err(NoAnswers {
                what: "tests",
                of: d.tests.len(),
                why: why.unwrap_or_default(),
            }
            .into());
        }

        // Turn the AI's groups into checked suggestions
        let set_keys: BTreeSet<&str> = d.sets.iter().map(|s| s.key.as_str()).collect();
        let mut add: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new(); // set -> tests, reasons
        let mut remove: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for g in &groupings {
            for grp in &g.groups {
                let tests: Vec<String> = grp
                    .tests
                    .iter()
                    .map(|k| jira_key(k))
                    .filter(|k| test_keys.contains(k))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let existing = jira_key(&grp.existing_set);
                if set_keys.contains(existing.as_str()) {
                    let m = d.members.get(&existing).cloned().unwrap_or_default();
                    let missing: Vec<String> =
                        tests.into_iter().filter(|t| !m.contains(t)).collect();
                    if !missing.is_empty() {
                        let e = add.entry(existing).or_default();
                        e.0.extend(missing);
                        if !e.1.contains(&grp.purpose) {
                            e.1.push(grp.purpose.clone());
                        }
                    }
                } else if tests.len() >= 2 && d.covered_by(&tests).is_none() {
                    out.push(json!({"kind": "new_set", "name": grp.name.trim(), "purpose": grp.purpose.trim(), "tests": tests, "source": "ai"}));
                }
            }
            for m in &g.misplaced {
                let (t, s) = (jira_key(&m.test), jira_key(&m.set));
                if d.members.get(&s).is_some_and(|v| v.contains(&t)) {
                    let e = remove.entry(s).or_default();
                    if !e.iter().any(|(x, _)| x == &t) {
                        e.push((t, m.reason.trim().to_string()));
                    }
                }
            }
        }
        for (set, (tests, reasons)) in add {
            let tests: Vec<String> = tests
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            out.push(json!({"kind": "add", "set": set, "name": d.set_name(&set), "purpose": reasons.join(" "), "tests": tests, "source": "ai"}));
        }
        for (set, tests) in remove {
            out.push(json!({"kind": "remove", "set": set, "name": d.set_name(&set),
                "tests": tests.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>(),
                "reasons": tests.iter().map(|(t, r)| json!({"test": t, "reason": r})).collect::<Vec<_>>(),
                "source": "ai"}));
        }
        // Keep what the user did with earlier suggestions of the same kind, set and name
        let earlier = self.store.get_setting(&format!("testsets:{project}"))?;
        let done_before = |s: &Value| -> Option<String> {
            earlier.as_ref()?["suggestions"]
                .as_array()?
                .iter()
                .find_map(|e| {
                    (e["kind"] == s["kind"]
                        && e["set"] == s["set"]
                        && e["name"] == s["name"]
                        && e["tests"] == s["tests"]
                        && e["status"] != "open")
                        .then(|| e["status"].as_str().unwrap_or("open").to_string())
                })
        };
        for (i, s) in out.iter_mut().enumerate() {
            s["id"] = json!(format!("s{}", i + 1));
            s["status"] = json!(done_before(s).unwrap_or_else(|| "open".into()));
        }
        let summary: HashMap<&str, &str> = d
            .tests
            .iter()
            .map(|t| (t.key.as_str(), t.summary.as_str()))
            .collect();
        let result = json!({
            "project": project,
            "checked_at": crate::dates::stamp(),
            "set_type": d.set_type, "note": d.note,
            "tests": d.tests.len(), "sets": d.sets.len(), "failed_parts": failed, "why": why,
            "summaries": summary,
            "suggestions": out,
        });
        self.store
            .put_setting(&format!("testsets:{project}"), &result)?;
        tracker.stage(Stage::Finished);
        Ok(result)
    }

    /// The last saved suggestions (None: never made).
    pub fn test_set_suggestions(&self, project: &str) -> Result<Option<Value>> {
        self.store.get_setting(&format!("testsets:{project}"))
    }

    /// Set the status of a saved suggestion: open | applied | dismissed.
    pub fn set_test_set_suggestion(&self, project: &str, id: &str, status: &str) -> Result<bool> {
        let key = format!("testsets:{project}");
        let Some(mut v) = self.store.get_setting(&key)? else {
            return Ok(false);
        };
        let mut found = false;
        for s in v["suggestions"].as_array_mut().into_iter().flatten() {
            if s["id"] == id {
                s["status"] = json!(status);
                found = true;
            }
        }
        if found {
            self.store.put_setting(&key, &v)?;
        }
        Ok(found)
    }

    /// Create a test set in Jira with `tests`. Returns the new set's key.
    pub async fn create_test_set(
        &self,
        project: &str,
        name: &str,
        description: &str,
        tests: &[String],
    ) -> Result<String> {
        let (set_type, _) = self.test_set_type_for(project).await;
        let Some(set_type) = set_type else {
            anyhow::bail!("this project has no test set issue type; set it in Settings → Tests and executions → Test set issue type");
        };
        let what = format!("{project} {set_type} {name} {tests:?}");
        self.store.not_just_made(&what)?;
        let key = self
            .jira
            .create_issue(
                project,
                &set_type,
                name,
                description,
                &self.s.test_labels,
                None,
            )
            .await?;
        self.store.just_made(&what, &key);
        if !tests.is_empty() {
            self.jira.change_test_set(&key, tests, &[]).await?;
        }
        Ok(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_types_by_name() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            detect_set_types(&v(&["Story", "Test Set", "Test"])),
            ["Test Set"]
        );
        assert_eq!(detect_set_types(&v(&["Test Kümesi"])), ["Test Kümesi"]);
        assert!(detect_set_types(&v(&["Test", "Test Plan"])).is_empty());
    }
}
