//! Two models get the same stories of a project, so that a model can be chosen by its own work and
//! not by its name. The questions are those of the analysis; nothing of the answers is used
//! elsewhere, and nothing changes in Jira.
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Result};
use futures::stream::{self, StreamExt};
use serde_json::{json, Value};

use crate::ai::{Ai, Entries};
use crate::analyzer::{coverage_map, Analyzer, StoryContext};
use crate::models::{GapAnalysis, Issue, ProjectBrief, StoryGap};
use crate::progress::Tracker;

/// Stories in one comparison, and how many the app picks by itself.
pub const MOST: usize = 10;
pub const USUAL: usize = 3;

/// Seconds with three decimals: what is stored is read back unchanged.
fn to_ms(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

fn key(project: &str) -> String {
    format!("ai_compare:{project}")
}

/// The stories that say most about a model: with several criteria, and tests that may check them.
fn telling<'a>(
    reqs: &'a [Issue],
    cov: &BTreeMap<String, Vec<Issue>>,
    many: usize,
) -> Vec<&'a Issue> {
    let mut all: Vec<&Issue> = reqs.iter().collect();
    let worth = |r: &Issue| {
        let criteria = crate::criteria::of(r).list.len().min(8);
        let tests = cov.get(&r.key).map_or(0, Vec::len).min(4);
        // tests without criteria, or criteria without tests, leave less to judge
        criteria * 2 + tests + if criteria > 0 && tests > 0 { 10 } else { 0 }
    };
    all.sort_by_key(|r| std::cmp::Reverse(worth(r)));
    all.truncate(many);
    all
}

/// How many criteria both models judged, and how many of them the same way.
fn agreement(a: &StoryGap, b: &StoryGap) -> (usize, usize) {
    let both = a.criteria.iter().filter_map(|x| {
        let y = b.criteria.iter().find(|y| y.id == x.id)?;
        (!x.verdict.is_empty() && !y.verdict.is_empty()).then_some(x.verdict == y.verdict)
    });
    both.fold((0, 0), |(same, all), s| (same + usize::from(s), all + 1))
}

impl Analyzer {
    /// `clients`: each model's name, and a client that asks only this one. `stories`: their keys;
    /// none: the app picks some.
    pub async fn compare_models(
        &self,
        project: &str,
        clients: &[(String, Arc<dyn Ai>)],
        stories: &[String],
        tracker: &Tracker,
    ) -> Result<Value> {
        let (fetched, ncrs) = tokio::join!(self.fetch(project), self.fetch_ncrs_with_note(project));
        let (reqs, mut tests) = fetched?;
        let ncrs = ncrs.map(|n| n.0).unwrap_or_default();
        let cov = coverage_map(&reqs, &tests);
        let picked: Vec<Issue> = match stories.is_empty() {
            true => telling(&reqs, &cov, USUAL).into_iter().cloned().collect(),
            false => {
                let known = |k: &&String| !reqs.iter().any(|r| r.key.eq_ignore_ascii_case(k));
                let unknown: Vec<&str> = stories.iter().filter(known).map(|k| &**k).collect();
                if !unknown.is_empty() {
                    bail!(
                        "Not among the stories of {project} that are analyzed: {}",
                        unknown.join(", ")
                    );
                }
                let asked = |r: &&Issue| stories.iter().any(|k| r.key.eq_ignore_ascii_case(k));
                reqs.iter().filter(asked).take(MOST).cloned().collect()
            }
        };
        if picked.is_empty() {
            bail!("{project} has no stories to compare the models with.");
        }
        tracker.set_total(picked.len() * clients.len());

        // the same question as in the analysis
        let linked: HashSet<String> = picked
            .iter()
            .flat_map(|r| cov.get(&r.key).into_iter().flatten())
            .map(|t| t.key.clone())
            .collect();
        tests.retain(|t| linked.contains(&t.key));
        self.read_steps(&mut tests, &linked).await;
        let comments = self.story_comments(project, &picked).await;
        let ctx = StoryContext {
            cov: coverage_map(&picked, &tests),
            possible: Default::default(),
            related: crate::ncr::relate(&picked, &ncrs),
            changes: Default::default(),
            comments: comments.unwrap_or_default(),
            knowledge: self.knowledge(project),
        };
        let last = self.store.latest_report(project)?.unwrap_or_default();
        let brief: ProjectBrief = serde_json::from_value(last["brief"].clone()).unwrap_or_default();
        let brief = self.effective_brief(project, &brief);
        let (system, head) = self.story_question(&brief, &ctx).await;
        let (system, head) = (system.as_str(), head.as_str());

        tracker.stage(crate::progress::Stage::Analyse);
        let mut models = vec![];
        let mut answers: Vec<Vec<(Value, Option<StoryGap>)>> = vec![];
        // one model after the other: a local server holds only one at a time
        for (name, ai) in clients {
            let asked: Vec<(Value, Option<StoryGap>)> = stream::iter(0..picked.len())
                .map(|i| {
                    let (r, ctx) = (&picked[i], &ctx);
                    async move {
                        let learned = Default::default();
                        let question = Entries {
                            ai: ai.as_ref(),
                            system,
                            head,
                            entries: vec![(r.key.clone(), self.story_prompt(r, ctx).0)],
                            learned: &learned,
                            stop: &|| tracker.cancelled(),
                        };
                        let started = Instant::now();
                        let mut a = question
                            .each(false, |g: GapAnalysis| {
                                let named = |s: StoryGap| (s.key.clone(), s);
                                g.stories.into_iter().map(named).collect()
                            })
                            .await;
                        let seconds = to_ms(started.elapsed().as_secs_f64());
                        let gap = a.found.remove(&0).map(|g| {
                            let mut g = g.of(&r.key);
                            let criteria = crate::criteria::of(r).list;
                            crate::criteria::judge(&mut g, &criteria, &ctx.shown_tests(&r.key));
                            g
                        });
                        let error = gap.is_none().then(|| match &a.error {
                            Some(e) => crate::trouble::text(e),
                            None => "The model gave no answer about this story.".into(),
                        });
                        let ok = usize::from(gap.is_some());
                        tracker.batch_done(ok, 1 - ok);
                        let shown = json!({"seconds": seconds, "error": error, "answer": gap});
                        (shown, gap)
                    }
                })
                .buffered(self.s.ai_concurrency.max(1))
                .collect()
                .await;
            if tracker.cancelled() {
                bail!(crate::progress::Cancelled);
            }
            let meter = ai.meter();
            let used = meter.as_ref().map(|m| m.totals()).unwrap_or_default();
            let read = meter.map(|m| m.answers.view()).unwrap_or_default();
            let n = |f: fn(&StoryGap) -> usize| -> usize {
                asked.iter().filter_map(|a| a.1.as_ref()).map(f).sum()
            };
            let seconds: f64 = asked.iter().filter_map(|a| a.0["seconds"].as_f64()).sum();
            models.push(json!({
                "model": name,
                "answered": asked.iter().filter(|a| a.1.is_some()).count(),
                "seconds": to_ms(seconds / asked.len() as f64),
                "requests": used.requests,
                "input_tokens": used.input_tokens,
                "output_tokens": used.output_tokens,
                "estimated": used.estimated_requests > 0,
                "asked_again": read["problems"].as_array().map_or(0, Vec::len),
                "criteria": n(|g| g.criteria.iter().filter(|c| !c.verdict.is_empty()).count()),
                "scenarios": n(|g| g.missing_scenarios.len()),
                "tests": n(|g| g.suggested_tests.len()),
                "steps": n(|g| g.suggested_tests.iter().map(|t| t.steps.len()).sum()),
            }));
            answers.push(asked);
        }
        let (mut same, mut judged) = (0, 0);
        if let [a, b] = &answers[..] {
            for (r, (x, y)) in picked.iter().zip(a.iter().zip(b)) {
                // without criteria in the story each model finds its own
                let listed = !crate::criteria::of(r).list.is_empty();
                if let (true, Some(x), Some(y)) = (listed, &x.1, &y.1) {
                    let (s, j) = agreement(x, y);
                    (same, judged) = (same + s, judged + j);
                }
            }
        }
        let criteria: usize = picked
            .iter()
            .map(|r| crate::criteria::of(r).list.len())
            .sum();
        let result = json!({
            "project": project,
            "at": crate::store::now(),
            "models": models,
            "criteria": criteria,
            "same": same,
            "judged_by_both": judged,
            "stories": picked.iter().enumerate().map(|(i, r)| json!({
                "key": r.key,
                "summary": r.summary,
                "existing_tests": ctx.cov.get(&r.key).map_or(0, Vec::len),
                "answers": answers.iter().map(|a| a[i].0.clone()).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
        self.store.put_setting(&key(project), &result)?;
        Ok(result)
    }

    /// The last comparison in a project.
    pub fn last_comparison(&self, project: &str) -> Result<Option<Value>> {
        self.store.get_setting(&key(project))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(key: &str, criteria: &str) -> Issue {
        Issue {
            key: key.into(),
            acceptance_criteria: criteria.into(),
            ..Default::default()
        }
    }

    #[test]
    fn picks_stories_with_criteria_and_tests() {
        let reqs = [
            story("A-1", ""),
            story("A-2", "* one\n* two\n* three\n* four"),
            story("A-3", "* one\n* two"),
        ];
        let cov = BTreeMap::from([
            ("A-1".to_string(), vec![story("T-1", ""), story("T-2", "")]),
            ("A-3".to_string(), vec![story("T-3", "")]),
        ]);
        let keys: Vec<&str> = telling(&reqs, &cov, 2).iter().map(|r| &*r.key).collect();
        assert_eq!(keys, ["A-3", "A-2"]);
    }

    #[test]
    fn counts_the_same_verdicts() {
        let gap = |v: &[&str]| {
            let mut g = StoryGap::empty("A-1");
            for (i, v) in v.iter().enumerate() {
                g.criteria.push(crate::models::CriterionCheck {
                    id: format!("C{}", i + 1),
                    verdict: v.to_string(),
                    ..Default::default()
                });
            }
            g
        };
        let (a, b) = (
            gap(&["covered", "missing", "partial", ""]),
            gap(&["covered", "covered", "", "missing"]),
        );
        assert_eq!(agreement(&a, &b), (1, 2));
    }
}
