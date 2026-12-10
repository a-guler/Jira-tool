//! Creates approved drafts as Jira test issues and links them to their requirement.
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
}
#[derive(Debug, Serialize)]
pub struct Failed {
    pub draft: i64,
    pub error: String,
}

/// Jira wiki-markup description (accepted by REST v2 on Cloud and Server).
pub fn render_description(t: &SuggestedTest) -> String {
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
    l.extend(["h3. Steps".into(), "||#||Action||Expected result||".into()]);
    for (i, s) in t.steps.iter().enumerate() {
        l.push(format!(
            "|{}|{}|{}|",
            i + 1,
            cell(&s.action),
            cell(&s.expected)
        ));
    }
    l.extend([
        String::new(),
        "_Drafted by Jira Test Assistant (AI) and approved by a reviewer._".into(),
    ]);
    l.join("\n")
}

/// Publish approved drafts (only `ids` if given). With AUTO_PUBLISH, unreviewed drafts are included.
pub async fn publish(
    project: &str,
    s: &Settings,
    jira: &dyn JiraApi,
    store: &Store,
    ids: Option<&[i64]>,
) -> Result<PublishResult> {
    let mut candidates = store.list_drafts(project, Some("approved"))?;
    match ids {
        Some(ids) => candidates.retain(|d| ids.contains(&d.id)),
        None if s.auto_publish => candidates.extend(store.list_drafts(project, Some("draft"))?),
        None => {}
    }
    candidates.truncate(s.max_publish_per_run);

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
            });
            continue;
        }
        match jira
            .create_issue(
                project,
                &s.test_issue_type,
                &t.title,
                &render_description(t),
                &s.test_labels,
                Some(&t.priority),
            )
            .await
        {
            Ok(key) => {
                store.mark_published(d.id, &key)?;
                if let Err(e) = jira.link(&key, &t.covers, &s.test_link_type).await {
                    // The issue exists even if linking failed: keep the key, record the problem.
                    tracing::warn!("created {key} but linking to {} failed: {e:#}", t.covers);
                    store.set_status(
                        d.id,
                        "published",
                        None,
                        Some(&format!("link failed: {e}")),
                    )?;
                }
                res.created.push(Created {
                    draft: d.id,
                    jira_key: Some(key),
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
