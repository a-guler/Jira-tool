//! Creates approved drafts as Jira test issues and links them to their requirement.
use std::collections::{BTreeSet, HashMap};

use anyhow::Result;
use serde::Serialize;

use crate::config::Settings;
use crate::jira::JiraApi;
use crate::models::SuggestedTest;
use crate::store::Store;

#[derive(Debug, Serialize, Default)]
pub struct PublishResult {
    pub created: Vec<Created>,
    pub failed: Vec<Failed>,
    pub dry_run: bool,
}
#[derive(Debug, Serialize)]
pub struct Created {
    pub draft: i64,
    pub jira_key: Option<String>,
    /// Fix versions set on the test (empty: none)
    pub fix_versions: Vec<String>,
    /// Where the steps went: "xray", "zephyr" or "description"
    pub steps: String,
    /// Problems that did not stop the test from being created
    pub warnings: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct Failed {
    pub draft: i64,
    pub error: String,
}

/// Jira wiki-markup description (accepted by REST v2 on Cloud and Server).
pub fn render_description(t: &SuggestedTest) -> String {
    description(t, true)
}

/// The description with the test as a Gherkin scenario in place of the steps table.
pub fn gherkin_description(t: &SuggestedTest) -> String {
    let d = description(t, false);
    let (head, foot) = d.rsplit_once("\n\n").unwrap_or((&d, ""));
    format!(
        "{}\n\nh3. Scenario\n{{code:gherkin}}\n{}{{code}}\n\n{foot}",
        head.trim_end(),
        crate::gherkin::scenario(t, &[], 0)
    )
}

/// The description; `steps`: with the steps table (when they are not written as test steps).
pub fn description(t: &SuggestedTest, steps: bool) -> String {
    let cell = |s: &str| s.replace('|', "/").replace('\n', " ");
    let mut l = vec![
        format!("*Covers:* {}", t.covers),
        format!("*Type:* {}    *Scenario:* {}", t.test_type, t.scenario),
        String::new(),
    ];
    if !t.preconditions.is_empty() {
        l.extend([
            "h3. Preconditions".into(),
            t.preconditions.clone(),
            String::new(),
        ]);
    }
    if steps {
        let with_data = t.steps.iter().any(|s| !s.data.trim().is_empty());
        l.push("h3. Steps".into());
        l.push(if with_data {
            "||#||Action||Test data||Expected result||".into()
        } else {
            "||#||Action||Expected result||".into()
        });
        for (i, s) in t.steps.iter().enumerate() {
            l.push(if with_data {
                format!(
                    "|{}|{}|{}|{}|",
                    i + 1,
                    cell(&s.action),
                    cell(if s.data.trim().is_empty() {
                        " "
                    } else {
                        &s.data
                    }),
                    cell(&s.expected)
                )
            } else {
                format!("|{}|{}|{}|", i + 1, cell(&s.action), cell(&s.expected))
            });
        }
    }
    l.extend([
        String::new(),
        "_Drafted by Jira Test Assistant (AI) and approved by a reviewer._".into(),
    ]);
    l.join("\n")
}

/// The labels a new test gets: the configured ones plus the reviewer's, without repeats.
pub fn labels_for(configured: &[String], extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in configured.iter().chain(extra) {
        let l = l.trim().replace(' ', "_");
        if !l.is_empty() && !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

/// Publish approved drafts (only `ids` if given). With AUTO_PUBLISH, unreviewed drafts are included.
pub async fn publish(
    project: &str,
    s: &Settings,
    jira: &dyn JiraApi,
    store: &Store,
    ids: Option<&[i64]>,
) -> Result<PublishResult> {
    publish_with(project, s, jira, store, ids, None).await
}

/// The fix versions for a new test of `covers`: `choice` "story" copies the covered issue's,
/// "" means none, anything else is a version name.
fn versions_for(
    choice: &str,
    covers: &str,
    of_story: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    match choice.trim() {
        "" => vec![],
        "story" => of_story.get(covers).cloned().unwrap_or_default(),
        v => vec![v.to_string()],
    }
}

/// [`publish`] with a fix version choice (None: the setting `test_fix_version`).
pub async fn publish_with(
    project: &str,
    s: &Settings,
    jira: &dyn JiraApi,
    store: &Store,
    ids: Option<&[i64]>,
    fix_version: Option<&str>,
) -> Result<PublishResult> {
    let _writing = store.begin_write(project, "creating test cases")?;
    let mut candidates = store.list_drafts(project, Some("approved"))?;
    match ids {
        Some(ids) => candidates.retain(|d| ids.contains(&d.id)),
        None if s.auto_publish => candidates.extend(store.list_drafts(project, Some("draft"))?),
        None => {}
    }
    candidates.truncate(s.max_publish_per_run);
    let choice = fix_version.unwrap_or(&s.test_fix_version).to_string();
    // the covered stories' fix versions, in one search
    let mut of_story: HashMap<String, Vec<String>> = HashMap::new();
    if choice.trim() == "story" && !candidates.is_empty() && !s.dry_run {
        let keys: BTreeSet<&str> = candidates.iter().map(|d| d.test.covers.as_str()).collect();
        let jql = format!(
            "key in ({})",
            keys.iter().copied().collect::<Vec<_>>().join(", ")
        );
        match jira.search(&jql, keys.len()).await {
            Ok(found) => of_story.extend(found.into_iter().map(|i| (i.key, i.fix_versions))),
            Err(e) => tracing::warn!("reading the stories' fix versions failed: {e:#}"),
        }
    }

    let mut res = PublishResult {
        dry_run: s.dry_run,
        ..Default::default()
    };
    for d in candidates {
        let t = &d.test;
        if s.dry_run {
            tracing::info!(
                "[dry-run] would create {project} test '{}' linked to {}",
                t.title,
                t.covers
            );
            res.created.push(Created {
                draft: d.id,
                jira_key: None,
                fix_versions: versions_for(&choice, &t.covers, &of_story),
                steps: String::new(),
                warnings: vec![],
            });
            continue;
        }
        let mut versions = versions_for(&choice, &t.covers, &of_story);
        let gherkin = s.test_format == "gherkin";
        let text = if gherkin {
            gherkin_description(t)
        } else {
            render_description(t)
        };
        match jira
            .create_test(
                project,
                &s.test_issue_type,
                &t.title,
                &text,
                &labels_for(&s.test_labels, &t.labels),
                Some(&t.priority),
                &versions,
            )
            .await
        {
            Ok((key, dropped)) => {
                store.mark_published(d.id, &key)?;
                let mut warnings = vec![];
                if dropped.iter().any(|f| f == "fixVersions") {
                    warnings.push(format!(
                        "fix version {} not set (Jira refused it)",
                        versions.join(", ")
                    ));
                    versions.clear();
                }
                // The issue exists even if a later step fails: keep the key, record the problem.
                let steps = if gherkin {
                    let body = crate::gherkin::steps_body(&t.preconditions, &t.steps);
                    match jira.set_cucumber(&key, &body).await {
                        Ok(true) => {
                            // a Cucumber test now: the scenario is in its own field
                            if let Err(e) = jira.set_description(&key, &description(t, false)).await
                            {
                                tracing::warn!("{key}: removing the scenario from the description failed: {e:#}");
                            }
                            "cucumber".to_string()
                        }
                        Ok(false) => "description".to_string(),
                        Err(e) => {
                            tracing::warn!("{key}: making it a Cucumber test failed: {e:#}");
                            warnings.push(format!("scenario kept in the description: {e}"));
                            "description".to_string()
                        }
                    }
                } else {
                    match jira.add_test_steps(&key, &t.steps).await {
                        Ok(Some(api)) => {
                            // the steps are test steps now: take the table out of the description
                            if let Err(e) = jira.set_description(&key, &description(t, false)).await
                            {
                                tracing::warn!("{key}: removing the steps table from the description failed: {e:#}");
                            }
                            api.to_string()
                        }
                        Ok(None) => "description".to_string(),
                        Err(e) => {
                            tracing::warn!("{key}: adding test steps failed: {e:#}");
                            warnings.push(format!("steps kept in the description: {e}"));
                            "description".to_string()
                        }
                    }
                };
                if !t.components.is_empty() {
                    let change = crate::jira::FieldChange::Components(t.components.clone());
                    if let Err(e) = jira.set_field(&key, &change).await {
                        tracing::warn!("{key}: setting components failed: {e:#}");
                        warnings.push(format!("components not set: {e}"));
                    }
                }
                if let Err(e) = jira.link(&key, &t.covers, &s.test_link_type).await {
                    tracing::warn!("created {key} but linking to {} failed: {e:#}", t.covers);
                    warnings.push(format!("link failed: {e}"));
                }
                let mut note: Vec<String> = vec![];
                if !versions.is_empty() {
                    note.push(format!("fix version {}", versions.join(", ")));
                }
                match steps.as_str() {
                    "description" => {}
                    "cucumber" => note.push("Xray Cucumber scenario".into()),
                    api => note.push(format!(
                        "{} steps",
                        if api == "xray" { "Xray" } else { "Zephyr" }
                    )),
                }
                note.extend(warnings.iter().cloned());
                if !note.is_empty() {
                    store.set_status(d.id, "published", None, Some(&note.join(" · ")))?;
                }
                res.created.push(Created {
                    draft: d.id,
                    jira_key: Some(key),
                    fix_versions: versions,
                    steps,
                    warnings,
                });
            }
            Err(e) => {
                tracing::error!("publishing draft {} failed: {e:#}", d.id);
                let msg: String = e.to_string().chars().take(500).collect();
                store.set_status(d.id, "failed", None, Some(&msg))?;
                res.failed.push(Failed {
                    draft: d.id,
                    error: msg,
                });
            }
        }
    }
    Ok(res)
}
