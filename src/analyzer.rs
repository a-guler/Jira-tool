//! Pipeline: fetch -> project brief -> coverage map -> gap analysis -> report + drafts.
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use serde_json::{json, Value};

use crate::ai::{complete_json, Ai};
use crate::config::Settings;
use crate::jira::JiraApi;
use crate::models::{Category, GapAnalysis, Issue, ProjectBrief, StoryGap};
use crate::store::Store;

pub const BRIEF_SYSTEM: &str = "You are a senior QA architect. You read a Jira project's backlog and write a \
concise brief that another QA engineer can use to understand the product: what it does, its main modules, \
the user roles involved, and the riskiest areas that deserve the most testing.";

pub const GAP_SYSTEM: &str = "You are a senior QA engineer reviewing test coverage for Jira requirements.
For each requirement you get its description, acceptance criteria and the existing linked test cases.
1. Judge how well the existing tests cover the requirement (coverage_score 0-100; 0 if no tests).
2. List the missing scenarios concretely: unverified acceptance criteria, negative paths, boundary values,
   permissions/roles, error handling, data validation, integration points, regressions for bugs.
3. Write suggested_tests ONLY for missing scenarios; never duplicate an existing test.
   Each test: clear title (<= 120 chars), preconditions, 3-10 concrete steps each with an expected result,
   type (functional|negative|edge|security|performance|regression), priority (Highest|High|Medium|Low).
   Set `covers` to the requirement key. At most 5 suggested tests per requirement, most valuable first.
Return one entry in `stories` for every requirement you were given.
Do not invent behaviour that contradicts the requirement; when something is ambiguous, test the stated
requirement and mention the ambiguity in `scenario`.";

fn clip(text: &str, n: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= n {
        t.to_string()
    } else {
        format!("{} …[truncated]", t.chars().take(n).collect::<String>())
    }
}

#[derive(Clone)]
pub struct Analyzer {
    pub s: Settings,
    pub jira: Arc<dyn JiraApi>,
    pub ai: Arc<dyn Ai>,
    pub store: Arc<Store>,
}

/// Requirement key -> tests linked to it (links may be stored on either side).
pub fn coverage_map(reqs: &[Issue], tests: &[Issue]) -> BTreeMap<String, Vec<Issue>> {
    let mut cov: BTreeMap<String, Vec<Issue>> =
        reqs.iter().map(|r| (r.key.clone(), vec![])).collect();
    let mut add = |req: &str, t: &Issue| {
        if let Some(v) = cov.get_mut(req) {
            if !v.iter().any(|x| x.key == t.key) {
                v.push(t.clone());
            }
        }
    };
    for r in reqs {
        for l in &r.links {
            if let Some(t) = tests.iter().find(|t| t.key == l.key) {
                add(&r.key, t);
            }
        }
    }
    for t in tests {
        for l in &t.links {
            add(&l.key, t);
        }
    }
    cov
}

impl Analyzer {
    pub async fn fetch(&self, project: &str) -> Result<(Vec<Issue>, Vec<Issue>)> {
        let types = self
            .s
            .requirement_types
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let extra = if self.s.extra_jql.is_empty() {
            String::new()
        } else {
            format!(" AND {}", self.s.extra_jql)
        };
        let reqs = self
            .jira
            .search(
                &format!("project = \"{project}\" AND issuetype in ({types}){extra} ORDER BY key"),
                2000,
            )
            .await?;
        let tests = self
            .jira
            .search(
                &format!(
                    "project = \"{project}\" AND issuetype = \"{}\" ORDER BY key",
                    self.s.test_issue_type
                ),
                5000,
            )
            .await?;
        tracing::info!(
            "{project}: {} requirements, {} tests",
            reqs.len(),
            tests.len()
        );
        Ok((reqs, tests))
    }

    pub async fn project_brief(&self, project: &str, reqs: &[Issue]) -> Result<ProjectBrief> {
        let lines: Vec<String> = reqs
            .iter()
            .take(300)
            .map(|i| {
                let comps = if i.components.is_empty() {
                    String::new()
                } else {
                    format!(" {{{}}}", i.components.join(", "))
                };
                format!("- {} [{}] {}{}", i.key, i.issue_type, i.summary, comps)
            })
            .collect();
        let user = format!("Project {project}. Backlog items:\n{}", lines.join("\n"));
        complete_json(self.ai.as_ref(), BRIEF_SYSTEM, &user, self.s.redact_pii).await
    }

    pub async fn gap_analysis(
        &self,
        brief: &ProjectBrief,
        reqs: &[Issue],
        cov: &BTreeMap<String, Vec<Issue>>,
    ) -> Vec<StoryGap> {
        let context = format!(
            "PROJECT BRIEF\n{}\nModules: {}\nRoles: {}\nKey risks: {}\n",
            brief.summary,
            brief.modules.join(", "),
            brief.user_roles.join(", "),
            brief.key_risks.join(", ")
        );
        let mut out = Vec::new();
        for (n, batch) in reqs.chunks(self.s.ai_batch_size).enumerate() {
            let mut p = vec![context.clone(), "\nREQUIREMENTS TO REVIEW".into()];
            for r in batch {
                p.push(format!(
                    "\n=== {} [{}] {}\nPriority: {} | Components: {}\nDescription:\n{}",
                    r.key,
                    r.issue_type,
                    r.summary,
                    r.priority,
                    r.components.join(", "),
                    clip(&r.description, 3000)
                ));
                if !r.acceptance_criteria.is_empty() {
                    p.push(format!(
                        "Acceptance criteria:\n{}",
                        clip(&r.acceptance_criteria, 2000)
                    ));
                }
                let existing = cov.get(&r.key).map(Vec::as_slice).unwrap_or_default();
                p.push(format!("Existing tests ({}):", existing.len()));
                for t in existing {
                    p.push(format!(
                        "  - {}: {}\n    {}",
                        t.key,
                        t.summary,
                        clip(&t.description, 600)
                    ));
                }
            }
            tracing::info!(
                "gap analysis batch {} ({} requirements)",
                n + 1,
                batch.len()
            );
            let keys: HashSet<&str> = batch.iter().map(|r| r.key.as_str()).collect();
            match complete_json::<GapAnalysis>(
                self.ai.as_ref(),
                GAP_SYSTEM,
                &p.join("\n"),
                self.s.redact_pii,
            )
            .await
            {
                Ok(g) => {
                    let mut seen = HashSet::new();
                    for mut sg in g
                        .stories
                        .into_iter()
                        .filter(|g| keys.contains(g.key.as_str()))
                    {
                        sg.coverage_score = sg.coverage_score.min(100);
                        seen.insert(sg.key.clone());
                        out.push(sg);
                    }
                    for r in batch.iter().filter(|r| !seen.contains(&r.key)) {
                        out.push(StoryGap {
                            key: r.key.clone(),
                            coverage_score: 0,
                            missing_scenarios: vec![
                                "(not analysed: model skipped this requirement)".into(),
                            ],
                            suggested_tests: vec![],
                            failed: true,
                        });
                    }
                }
                Err(e) => {
                    tracing::error!("batch failed: {e:#}");
                    for r in batch {
                        out.push(StoryGap {
                            key: r.key.clone(),
                            coverage_score: 0,
                            missing_scenarios: vec![format!("(analysis failed: {e})")],
                            failed: true,
                            suggested_tests: vec![],
                        });
                    }
                }
            }
        }
        out
    }

    /// Run the full pipeline, store the report and new drafts, and return the report.
    pub async fn run(&self, project: &str) -> Result<Value> {
        let (reqs, tests) = self.fetch(project).await?;
        let brief = if reqs.is_empty() {
            ProjectBrief {
                summary: "No open requirements.".into(),
                ..Default::default()
            }
        } else {
            self.project_brief(project, &reqs).await?
        };
        let cov = coverage_map(&reqs, &tests);
        let mut gaps = self.gap_analysis(&brief, &reqs, &cov).await;

        let existing: HashSet<String> = tests
            .iter()
            .map(|t| t.summary.trim().to_lowercase())
            .collect();
        let mut new_drafts = 0;
        for g in &mut gaps {
            for t in &mut g.suggested_tests {
                t.covers = g.key.clone();
                if existing.contains(&t.title.trim().to_lowercase()) {
                    continue;
                }
                if self.store.add_draft(project, t)?.is_some() {
                    new_drafts += 1;
                }
            }
        }
        let covered = cov.values().filter(|v| !v.is_empty()).count();
        let pct = if reqs.is_empty() {
            100.0
        } else {
            (1000.0 * covered as f64 / reqs.len() as f64).round() / 10.0
        };
        let scored: Vec<&StoryGap> = gaps.iter().filter(|g| !g.failed).collect();
        let avg = (!scored.is_empty()).then(|| {
            (10.0 * scored.iter().map(|g| g.coverage_score as f64).sum::<f64>()
                / scored.len() as f64)
                .round()
                / 10.0
        });

        let find = |k: &str| reqs.iter().find(|r| r.key == k);
        let mut rows: Vec<(Category, Value)> = gaps
            .iter()
            .map(|g| {
                let linked: Vec<String> = cov
                    .get(&g.key)
                    .map(|v| v.iter().map(|t| t.key.clone()).collect())
                    .unwrap_or_default();
                let cat = Category::classify(
                    linked.len(),
                    g.coverage_score,
                    g.failed,
                    self.s.coverage_weak_below,
                    self.s.coverage_good_from,
                );
                let row = json!({
                    "key": g.key,
                    "summary": find(&g.key).map(|r| r.summary.as_str()).unwrap_or_default(),
                    "type": find(&g.key).map(|r| r.issue_type.as_str()).unwrap_or_default(),
                    "category": cat,
                    "linked_tests": linked,
                    "coverage_score": g.coverage_score,
                    "missing_scenarios": g.missing_scenarios,
                    "suggested_count": g.suggested_tests.len(),
                    "suggested_titles": g.suggested_tests.iter().map(|t| t.title.clone()).collect::<Vec<_>>(),
                });
                (cat, row)
            })
            .collect();
        // Most urgent first: category order, then lowest score
        rows.sort_by_key(|(c, r)| {
            let order = Category::ALL.iter().position(|x| x == c).unwrap_or(9);
            (order, r["coverage_score"].as_u64().unwrap_or(0))
        });
        let categories: serde_json::Map<String, Value> = Category::ALL
            .iter()
            .map(|c| {
                let n = rows.iter().filter(|(rc, _)| rc == c).count();
                (
                    c.as_str().to_string(),
                    json!({"label": c.label(), "count": n}),
                )
            })
            .collect();

        let report = json!({
            "project": project,
            "generated_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "brief": brief,
            "thresholds": {"weak_below": self.s.coverage_weak_below, "good_from": self.s.coverage_good_from},
            "totals": {
                "requirements": reqs.len(), "tests": tests.len(), "covered": covered,
                "uncovered": reqs.len() - covered, "coverage_pct": pct, "avg_coverage_score": avg,
                "new_drafts": new_drafts,
            },
            "categories": categories,
            "requirements": rows.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
        });
        self.store.save_report(project, &report)?;
        Ok(report)
    }
}

/// Render a stored report as Markdown (for Confluence, email, PR descriptions ...).
pub fn report_to_markdown(rep: &Value) -> String {
    let t = &rep["totals"];
    let s = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => "–".into(),
        o => o.to_string(),
    };
    let mut out = vec![
        format!("# Test coverage report — {}", s(&rep["project"])),
        format!("_Generated {}_", s(&rep["generated_at"])),
        String::new(),
        "## Project brief".into(),
        s(&rep["brief"]["summary"]),
        String::new(),
    ];
    if let Some(r) = rep["brief"]["key_risks"]
        .as_array()
        .filter(|r| !r.is_empty())
    {
        out.push(format!(
            "**Key risks:** {}",
            r.iter().map(s).collect::<Vec<_>>().join("; ")
        ));
        out.push(String::new());
    }
    out.push("## Summary".into());
    out.push("| Requirements | Tests | Covered | Uncovered | Coverage | Avg. quality score | New drafts |".into());
    out.push("|---|---|---|---|---|---|---|".into());
    out.push(format!(
        "| {} | {} | {} | {} | {}% | {} | {} |",
        s(&t["requirements"]),
        s(&t["tests"]),
        s(&t["covered"]),
        s(&t["uncovered"]),
        s(&t["coverage_pct"]),
        s(&t["avg_coverage_score"]),
        s(&t["new_drafts"])
    ));
    out.push(String::new());
    let cats: Vec<String> = Category::ALL
        .iter()
        .filter_map(|c| {
            let n = rep["categories"][c.as_str()]["count"].as_u64()?;
            (n > 0).then(|| format!("{}: **{n}**", c.label()))
        })
        .collect();
    if !cats.is_empty() {
        out.push(cats.join(" · "));
        out.push(String::new());
    }
    for cat in Category::ALL {
        let rows: Vec<&Value> = rep["requirements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["category"] == cat.as_str())
            .collect();
        if rows.is_empty() {
            continue;
        }
        out.push(format!("## {} ({})", cat.label(), rows.len()));
        out.push(String::new());
        for r in rows {
            let linked: Vec<String> = r["linked_tests"]
                .as_array()
                .into_iter()
                .flatten()
                .map(s)
                .collect();
            out.push(format!(
                "### {} — {}  (score {}/100)",
                s(&r["key"]),
                s(&r["summary"]),
                s(&r["coverage_score"])
            ));
            out.push(format!(
                "Linked tests: {}  ",
                if linked.is_empty() {
                    "**none**".into()
                } else {
                    linked.join(", ")
                }
            ));
            let missing: Vec<String> = r["missing_scenarios"]
                .as_array()
                .into_iter()
                .flatten()
                .map(s)
                .collect();
            if !missing.is_empty() {
                out.push("**Missing:**".into());
                out.extend(missing.iter().map(|m| format!("- {m}")));
            }
            let titles: Vec<String> = r["suggested_titles"]
                .as_array()
                .into_iter()
                .flatten()
                .map(s)
                .collect();
            if !titles.is_empty() {
                out.push("**Test cases that could be added (drafts ready for review):**".into());
                out.extend(titles.iter().map(|t| format!("- [ ] {t}")));
            }
            out.push(String::new());
        }
    }
    out.join("\n")
}
