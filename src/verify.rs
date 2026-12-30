//! NCR verification: was each resolved non-conformance report closed properly, and did its fix hold?
//!
//! For every resolved NCR: is there a verification test (linked, or one that looks like it), is the
//! root cause clear and the corrective action concrete (AI), did the problem come back (a later
//! NCR or bug about the same thing), was it closed without a linked fix or with verification fields
//! empty. The user marks an NCR verified once its test passed after the fix.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use futures::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{Entries, Learned, NoAnswers};
use crate::ai_work::Work;
use crate::analyzer::{language_rule, wait_cancelled, Analyzer, Cancelled};
use crate::fit;
use crate::models::{Issue, Link, SuggestedTest};
use crate::ncr::{score, words};
use crate::progress::{Stage, Tracker};

pub const VERIFY_SYSTEM: &str = "You are a quality engineer checking that non-conformance reports \
(NCRs) were closed properly. For each resolved NCR judge:
- root_cause: \"clear\" (a specific technical or process cause), \"vague\" or \"missing\".
- corrective_action: \"concrete\" (a specific change that removes the cause and can be checked), \
  \"vague\" (e.g. 'team informed', 'be more careful', 'fixed', 'will monitor') or \"missing\".
- addresses_root_cause: true only when the corrective action removes the stated root cause.
- reason: one concrete sentence: the main weakness, or why the closure is sound.
- verification_test: when the NCR has NO linked verification test, write one test case that proves \
  the problem cannot happen again: the situation of the NCR including the conditions named in the \
  root cause. title (<= 120 chars), covers = the NCR key, scenario, type \"regression\", priority, \
  preconditions, 3-8 steps each with an expected result and in data the exact values to use \
  (empty when it needs none). Otherwise null.
Return one entry in `ncrs` for every NCR you were given.";

/// Bump when the prompt or the result format changes, so cached verdicts are not re-used.
const VERIFY_VERSION: &str = "verify-2";
/// How alike a later NCR or bug must be to count as the same problem coming back: 4 shared
/// significant words, or 3 and the same component, with 2 shared title words (stricter than
/// "related", which only adds context). A later issue linked to the NCR always counts.
const RECURRENCE_SCORE: u32 = 4;
/// Characters of an NCR's description that are sent: the cause and the action often come last.
const NCR_TEXT: usize = 12_000;
/// NCRs per AI request.
const BATCH: usize = 6;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct Verdicts {
    pub ncrs: Vec<Verdict>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Verdict {
    /// Jira key of the NCR
    pub key: String,
    /// clear | vague | missing
    #[schemars(extend("enum" = ["clear", "vague", "missing"]))]
    pub root_cause: String,
    /// concrete | vague | missing
    #[schemars(extend("enum" = ["concrete", "vague", "missing"]))]
    pub corrective_action: String,
    pub addresses_root_cause: bool,
    /// One concrete sentence
    pub reason: String,
    /// Only when the NCR has no linked verification test
    #[serde(default)]
    pub verification_test: Option<SuggestedTest>,
}

/// The overall state of one NCR, most serious first.
pub fn status(row: &Value, marked: bool) -> &'static str {
    let flag = |f: &str| {
        row["flags"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["kind"] == f))
    };
    if flag("recurred") {
        "recurred"
    } else if marked {
        "verified"
    } else if flag("weak_action") {
        "weak_action"
    } else if row["tests"].as_array().is_none_or(Vec::is_empty) {
        "no_test"
    } else {
        "unconfirmed"
    }
}

/// NCRs whose closure is in doubt, and those that only have no verification test: many teams never
/// link one, and all their NCRs would need attention.
pub fn to_check(counts: &Value) -> (u64, u64) {
    let n = |k: &str| counts[k].as_u64().unwrap_or(0);
    (n("recurred") + n("weak_action"), n("no_test"))
}

/// Add the manual marks and each NCR's status to a saved verification result.
pub fn with_marks(mut result: Value, marks: &HashMap<String, (String, String)>) -> Value {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for row in result["ncrs"].as_array_mut().into_iter().flatten() {
        let key = row["key"].as_str().unwrap_or_default().to_string();
        let mark = marks.get(&key);
        let st = status(row, mark.is_some());
        *counts.entry(st).or_default() += 1;
        row["status"] = json!(st);
        row["mark"] = match mark {
            Some((note, at)) => json!({"note": note, "at": at}),
            None => Value::Null,
        };
    }
    // most serious first
    let order = [
        "recurred",
        "weak_action",
        "no_test",
        "unconfirmed",
        "verified",
    ];
    if let Some(rows) = result["ncrs"].as_array_mut() {
        rows.sort_by_key(|r| {
            (
                order.iter().position(|o| r["status"] == *o).unwrap_or(9),
                r["resolved"].as_str().unwrap_or_default().to_string(),
            )
        });
    }
    result["counts"] = json!(counts);
    result
}

/// The checks that need no AI, for one resolved NCR.
fn facts(
    n: &Issue,
    tests: &[Issue],
    later: &[&Issue],
    verification_fields: &[String],
    is_fix: &dyn Fn(&Link) -> bool,
) -> (Vec<String>, Vec<Value>, Vec<Value>, Vec<Value>) {
    let test_keys: BTreeSet<&str> = tests.iter().map(|t| t.key.as_str()).collect();
    // linked verification tests (the link may be stored on either side)
    let mut linked: Vec<String> = n
        .links
        .iter()
        .filter(|l| test_keys.contains(l.key.as_str()))
        .map(|l| l.key.clone())
        .collect();
    for t in tests {
        if t.links.iter().any(|l| l.key == n.key) && !linked.contains(&t.key) {
            linked.push(t.key.clone());
        }
    }
    // unlinked tests that look like they check the same thing
    let nw = words(&format!("{} {}", n.summary, n.description));
    let mut maybe: Vec<(u32, &Issue)> = tests
        .iter()
        .filter(|t| !linked.contains(&t.key))
        .filter_map(|t| {
            let tw = words(&format!("{} {}", t.summary, t.description));
            Some((score(t, &tw, n, &nw)?, t))
        })
        .collect();
    maybe.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    let possible: Vec<Value> = maybe
        .iter()
        .take(3)
        .map(|(_, t)| json!({"key": t.key, "summary": t.summary}))
        .collect();

    let mut flags = Vec::new();
    // a later NCR or bug about the same thing: the fix did not hold
    let resolved = crate::dates::time(&n.resolved);
    let recurrences: Vec<Value> = later
        .iter()
        .filter(|o| o.key != n.key)
        .filter(|o| {
            match (crate::dates::time(&o.created), resolved) {
                (Some(c), Some(r)) => c > r,
                _ => false,
            }
        })
        .filter(|o| {
            let ow = words(&format!("{} {}", o.summary, o.description));
            // the titles must name the same problem too, not just the same area
            let titles = words(&o.summary).intersection(&words(&n.summary)).count();
            score(o, &ow, n, &nw).is_some_and(|s| s >= 1000 || (s >= RECURRENCE_SCORE && titles >= 2))
        })
        .map(|o| json!({"key": o.key, "summary": o.summary, "type": o.issue_type, "created": o.created, "status": o.status}))
        .collect();
    if !recurrences.is_empty() {
        flags.push(json!({"kind": "recurred", "text": format!(
            "The problem recurred: {} raised after this NCR was closed",
            recurrences.iter().filter_map(|r| r["key"].as_str()).collect::<Vec<_>>().join(", "))}));
    }
    // closed without any linked fix (bug, story, change …)
    let fix_links = n
        .links
        .iter()
        .filter(|l| !test_keys.contains(l.key.as_str()) && is_fix(l))
        .count();
    if fix_links == 0 {
        flags.push(json!({"kind": "no_fix_link", "text": "Closed with no linked fix (bug, story or change)"}));
    }
    for f in verification_fields
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
    {
        if !n.details.iter().any(|(l, _)| l.eq_ignore_ascii_case(f)) {
            flags.push(json!({"kind": "missing_field", "text": format!("{f} is empty")}));
        }
    }
    (linked, possible, recurrences, flags)
}

impl Analyzer {
    /// Check the project's resolved NCRs, save the result and draft missing verification tests.
    pub async fn verify_ncrs(&self, project: &str, tracker: &Tracker) -> Result<Value> {
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::Fetch);
        // bugs of every type and status, also where they are not analysed like stories
        let (fetched, ncrs, bugs) = tokio::join!(
            self.fetch_all(project),
            self.fetch_ncrs_noted(project),
            self.bugs_of(project),
        );
        let (fetched, (ncrs, type_note)) = (fetched?, ncrs?);
        let bugs = bugs.unwrap_or_else(|e| {
            tracing::warn!("{project}: bugs not read: {e:#}");
            let of = fetched.all().into_iter();
            of.filter(|r| crate::bugs::is_bug_name(&r.issue_type))
                .collect()
        });
        let tests = fetched.tests;
        let resolved: Vec<&Issue> = ncrs.iter().filter(|n| n.done).collect();
        // what can show a problem came back: NCRs and bugs
        let later: Vec<&Issue> = ncrs.iter().chain(&bugs).collect();

        let mut rows: Vec<Value> = Vec::new();
        let mut blocks: Vec<(String, String, String)> = Vec::new(); // key, block, fingerprint
        let system = format!("{VERIFY_SYSTEM}{}", language_rule(&self.s.output_language));
        let mut verdicts: HashMap<String, Verdict> = HashMap::new();
        // a test plan or execution is where the problem was found, not its fix
        let (plans, executions) = self.plan_types_for(project).await;
        let runs = [plans, executions].concat();
        for n in &resolved {
            let is_fix = |l: &Link| {
                !runs.iter().any(|t| t.eq_ignore_ascii_case(&l.issue_type))
                    && crate::linkrules::is_fix(&self.s.link_rules, &n.issue_type, l)
            };
            let fields = &self.s.ncr_verification_fields;
            let (linked, possible, recurrences, flags) = facts(n, &tests, &later, fields, &is_fix);
            let mut b = format!(
                "\n=== {} [{}] {}\nStatus: {} (resolved {}) | Severity: {} | Components: {}\nDescription: {}",
                n.key,
                n.issue_type,
                n.summary,
                n.status,
                if n.resolved.is_empty() { "?" } else { &n.resolved[..n.resolved.len().min(10)] },
                if n.severity.is_empty() { "(none)" } else { &n.severity },
                if n.components.is_empty() { "(none)".into() } else { n.components.join(", ") },
                fit::text(&n.key, &n.description, NCR_TEXT),
            );
            for (l, v) in &n.details {
                b.push_str(&format!("\n{l}: {}", fit::text(&n.key, v, fit::FIELD)));
            }
            b.push_str("\nLinked verification tests: ");
            if linked.is_empty() {
                b.push_str("(none)");
            }
            for k in &linked {
                let s = tests
                    .iter()
                    .find(|t| &t.key == k)
                    .map(|t| t.summary.as_str())
                    .unwrap_or_default();
                b.push_str(&format!("{k} \"{s}\"; "));
            }
            let fp = self.fingerprint(Work::Analysis, &format!("{VERIFY_VERSION}{system}"), &b);
            match self
                .store
                .cached_result(project, &format!("verify:{}", n.key), &fp)?
                .and_then(|v| serde_json::from_value::<Verdict>(v).ok())
            {
                Some(v) => {
                    verdicts.insert(n.key.clone(), v);
                }
                None => blocks.push((n.key.clone(), b, fp)),
            }
            rows.push(json!({
                "key": n.key, "summary": n.summary, "status_jira": n.status, "severity": n.severity,
                "components": n.components, "resolved": n.resolved,
                "details": n.details.iter().map(|(l, v)| json!({"label": l, "value": v})).collect::<Vec<_>>(),
                "tests": linked, "possible_tests": possible, "recurrences": recurrences, "flags": flags,
            }));
        }
        // how the linked tests went the last time, wherever they were run
        let of = |r: &Value| r["tests"].as_array().cloned().unwrap_or_default();
        let linked = rows.iter().flat_map(of);
        let linked: Vec<String> = linked.filter_map(|t| Some(t.as_str()?.into())).collect();
        if !linked.is_empty() {
            let (last, _) = self.last_results(project, &linked).await;
            for r in &mut rows {
                let ran = of(r).into_iter().filter_map(|t| {
                    let t = t.as_str()?;
                    let l = last.get(t)?;
                    let kind = crate::run_status::kind(&l.status);
                    let run = json!({"status": l.status, "result": kind, "execution": l.execution, "day": l.day});
                    Some((t.to_string(), run))
                });
                r["results"] = Value::Object(ran.collect());
            }
        }
        tracker.set_total(resolved.len());
        tracker.reused(resolved.len() - blocks.len());
        tracker.stage(Stage::Verify);

        let batches: Vec<Vec<(String, String, String)>> = fit::batches(blocks, BATCH, |b| &b.1);
        let head = format!("Project {project}. RESOLVED NCRS TO CHECK");
        let (head, system, learned) = (head.as_str(), system.as_str(), &Learned::default());
        let fresh: Vec<(Vec<Verdict>, usize, Option<anyhow::Error>)> = stream::iter(batches)
            .map(|batch| async move {
                let stop = || tracker.cancelled() || tracker.over_budget();
                if stop() {
                    return (vec![], batch.len(), None);
                }
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head,
                    entries: batch.iter().map(|b| (b.0.clone(), b.1.clone())).collect(),
                    learned,
                    stop: &stop,
                };
                let call = question.each(false, |r: Verdicts| {
                    let named = |v: Verdict| (v.key.clone(), v);
                    r.ncrs.into_iter().map(named).collect()
                });
                let answers = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return (vec![], batch.len(), None),
                };
                let mut got = vec![];
                for (i, v) in answers.found {
                    let (key, _, fp) = &batch[i];
                    let v = Verdict {
                        key: key.clone(),
                        ..v
                    };
                    if let Ok(j) = serde_json::to_value(&v) {
                        let item = format!("verify:{key}");
                        let _ = self.store.put_cached_result(project, &item, fp, &j);
                    }
                    got.push(v);
                }
                let failed = batch.len() - got.len();
                tracker.batch_done(got.len(), failed);
                (got, failed, answers.error)
            })
            .buffer_unordered(self.s.ai_concurrency.max(1))
            .collect()
            .await;
        if tracker.cancelled() {
            return Err(Cancelled.into());
        }
        let (mut unchecked, mut why) = (0, None);
        for (got, failed, e) in fresh {
            verdicts.extend(got.into_iter().map(|v| (v.key.clone(), v)));
            unchecked += failed;
            why = why.or(e);
        }

        let item = format!("verify:{project}");
        if verdicts.is_empty() && unchecked > 0 && self.store.get_setting(&item)?.is_some() {
            return Err(NoAnswers {
                what: "NCRs",
                of: unchecked,
                why: why.map_or_else(String::new, |e| format!("{e:#}")),
            }
            .into());
        }

        // Add the verdicts; draft a verification test where none is linked
        let mut new_drafts = 0;
        let drafted: BTreeSet<String> = self
            .store
            .list_drafts(project, None)?
            .into_iter()
            .map(|d| d.covers)
            .collect();
        for row in &mut rows {
            let key = row["key"].as_str().unwrap_or_default().to_string();
            let Some(v) = verdicts.get(&key) else {
                row["verdict"] = Value::Null;
                continue;
            };
            let weak = v.corrective_action != "concrete" || !v.addresses_root_cause;
            if weak {
                let text = match v.corrective_action.as_str() {
                    "missing" => "No corrective action recorded".to_string(),
                    "vague" => format!("Corrective action is vague: {}", v.reason),
                    _ => format!(
                        "Corrective action does not remove the root cause: {}",
                        v.reason
                    ),
                };
                row["flags"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"kind": "weak_action", "text": text}));
            }
            if v.root_cause != "clear" {
                row["flags"].as_array_mut().unwrap().push(json!({"kind": "root_cause", "text": format!("Root cause is {}", v.root_cause)}));
            }
            if row["tests"].as_array().is_none_or(Vec::is_empty) {
                if let Some(t) = &v.verification_test {
                    let t = SuggestedTest {
                        covers: key.clone(),
                        test_type: "regression".into(),
                        ..t.clone()
                    };
                    if self.store.add_draft(project, &t)?.is_some() {
                        new_drafts += 1;
                    }
                    row["draft_title"] = json!(t.title);
                }
            }
            row["has_draft"] = json!(drafted.contains(&key) || row.get("draft_title").is_some());
            row["verdict"] = json!({
                "root_cause": v.root_cause, "corrective_action": v.corrective_action,
                "addresses_root_cause": v.addresses_root_cause, "reason": v.reason,
            });
        }
        let result = json!({
            "project": project,
            "checked_at": crate::dates::stamp(),
            "resolved": resolved.len(),
            "open": ncrs.len() - resolved.len(),
            "not_checked_by_ai": rows.iter().filter(|r| r["verdict"].is_null()).count(),
            "why": why.map(|e| format!("{e:#}")),
            "new_drafts": new_drafts,
            "verification_fields": self.s.ncr_verification_fields,
            "type_note": type_note,
            "ncrs": rows,
        });
        self.store.put_setting(&item, &result)?;
        tracker.stage(Stage::Finished);
        Ok(with_marks(result, &self.store.ncr_marks(project)?))
    }

    /// The last verification result with the current manual marks (None: never checked).
    pub fn last_verification(&self, project: &str) -> Result<Option<Value>> {
        let marks = self.store.ncr_marks(project)?;
        Ok(self
            .store
            .get_setting(&format!("verify:{project}"))?
            .map(|r| with_marks(r, &marks)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_order() {
        let row = |flags: Value, tests: Value| json!({"flags": flags, "tests": tests});
        assert_eq!(
            status(&row(json!([{"kind": "recurred"}]), json!(["T-1"])), true),
            "recurred"
        );
        assert_eq!(
            status(&row(json!([{"kind": "weak_action"}]), json!([])), true),
            "verified"
        );
        assert_eq!(
            status(&row(json!([{"kind": "weak_action"}]), json!([])), false),
            "weak_action"
        );
        assert_eq!(status(&row(json!([]), json!([])), false), "no_test");
        assert_eq!(
            status(&row(json!([]), json!(["T-1"])), false),
            "unconfirmed"
        );
    }
}
