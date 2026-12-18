//! Records every change the app makes in Jira (the "Changes in Jira" history).
//!
//! [`Audited`] wraps a Jira connection: reads pass through, and each write that succeeds is
//! logged in the store with the issue, what was done and when.
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;

use crate::jira::{FieldChange, JiraApi};
use crate::models::{Issue, Project, TestRun, TestStep, Version};
use crate::store::Store;

pub struct Audited {
    inner: Arc<dyn JiraApi>,
    store: Arc<Store>,
}

impl Audited {
    pub fn wrap(inner: Arc<dyn JiraApi>, store: Arc<Store>) -> Arc<dyn JiraApi> {
        Arc::new(Self { inner, store })
    }

    fn log(&self, action: &str, issue: &str, detail: impl AsRef<str>) {
        let project = issue.rsplit_once('-').map(|(p, _)| p).unwrap_or(issue);
        if let Err(e) = self
            .store
            .log_jira_write(project, action, issue, detail.as_ref())
        {
            tracing::warn!("could not record the Jira change on {issue}: {e:#}");
        }
    }
}

fn short(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if t.len() < s.len() {
        t + "…"
    } else {
        t
    }
}

pub fn describe(change: &FieldChange) -> String {
    match change {
        FieldChange::Components(v) => format!("Components → {}", v.join(", ")),
        FieldChange::Priority(v) => format!("Priority → {v}"),
        FieldChange::Severity(v) => format!("Severity → {v}"),
        FieldChange::Labels(v) => format!("Labels → {}", v.join(", ")),
    }
}

#[async_trait]
impl JiraApi for Audited {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        self.inner.list_projects().await
    }
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        self.inner.search(jql, limit).await
    }
    async fn create_issue(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        description: &str,
        labels: &[String],
        priority: Option<&str>,
    ) -> Result<String> {
        let key = self
            .inner
            .create_issue(project, issue_type, summary, description, labels, priority)
            .await?;
        self.log(
            "created",
            &key,
            format!("{issue_type}: {}", short(summary, 160)),
        );
        Ok(key)
    }
    async fn create_test(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        description: &str,
        labels: &[String],
        priority: Option<&str>,
        fix_versions: &[String],
    ) -> Result<(String, Vec<String>)> {
        let (key, dropped) = self
            .inner
            .create_test(
                project,
                issue_type,
                summary,
                description,
                labels,
                priority,
                fix_versions,
            )
            .await?;
        let mut d = format!("{issue_type}: {}", short(summary, 160));
        if !fix_versions.is_empty() && dropped.is_empty() {
            d.push_str(&format!(" · fix version {}", fix_versions.join(", ")));
        }
        self.log("created", &key, d);
        Ok((key, dropped))
    }
    async fn add_test_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        let r = self.inner.add_test_steps(key, steps).await?;
        if let Some(api) = r {
            self.log(
                "test steps",
                key,
                format!(
                    "{} steps ({})",
                    steps.len(),
                    if api == "xray" { "Xray" } else { "Zephyr" }
                ),
            );
        }
        Ok(r)
    }
    async fn set_description(&self, key: &str, description: &str) -> Result<()> {
        self.inner.set_description(key, description).await
    }
    async fn link(&self, test_key: &str, requirement_key: &str, link_type: &str) -> Result<()> {
        self.inner
            .link(test_key, requirement_key, link_type)
            .await?;
        self.log("linked", test_key, format!("{link_type} {requirement_key}"));
        Ok(())
    }
    async fn execution_runs(&self, execution_key: &str) -> Result<Option<Vec<TestRun>>> {
        self.inner.execution_runs(execution_key).await
    }
    async fn add_tests_to_execution(
        &self,
        execution_key: &str,
        tests: &[String],
        link_type: &str,
    ) -> Result<&'static str> {
        let how = self
            .inner
            .add_tests_to_execution(execution_key, tests, link_type)
            .await?;
        self.log(
            "tests added",
            execution_key,
            format!(
                "{} tests{}: {}",
                tests.len(),
                if how == "links" { " (as links)" } else { "" },
                short(&tests.join(", "), 300)
            ),
        );
        Ok(how)
    }
    async fn components(&self, project: &str) -> Result<Vec<String>> {
        self.inner.components(project).await
    }
    async fn severities(&self) -> Result<Vec<String>> {
        self.inner.severities().await
    }
    async fn priorities(&self) -> Result<Vec<String>> {
        self.inner.priorities().await
    }
    async fn issue_types(&self, project: &str) -> Result<Vec<String>> {
        self.inner.issue_types(project).await
    }
    async fn link_types(&self) -> Result<Vec<String>> {
        self.inner.link_types().await
    }
    async fn fields(&self) -> Result<Vec<(String, String)>> {
        self.inner.fields().await
    }
    async fn versions(&self, project: &str) -> Result<Vec<Version>> {
        self.inner.versions(project).await
    }
    async fn add_comment(&self, key: &str, body: &str) -> Result<()> {
        self.inner.add_comment(key, body).await?;
        self.log("commented", key, short(body.trim(), 200));
        Ok(())
    }
    async fn test_set_tests(&self, set_key: &str) -> Result<Option<Vec<String>>> {
        self.inner.test_set_tests(set_key).await
    }
    async fn change_test_set(
        &self,
        set_key: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.inner.change_test_set(set_key, add, remove).await?;
        let mut d = vec![];
        if !add.is_empty() {
            d.push(format!("added {}", short(&add.join(", "), 200)));
        }
        if !remove.is_empty() {
            d.push(format!("removed {}", short(&remove.join(", "), 200)));
        }
        self.log("test set changed", set_key, d.join(" · "));
        Ok(())
    }
    async fn set_field(&self, key: &str, change: &FieldChange) -> Result<()> {
        self.inner.set_field(key, change).await?;
        self.log("field changed", key, describe(change));
        Ok(())
    }
    async fn find_users(&self, query: &str) -> Result<Vec<crate::models::JiraUser>> {
        self.inner.find_users(query).await
    }
    async fn create_epic(
        &self,
        project: &str,
        issue_type: &str,
        name: &str,
        description: &str,
    ) -> Result<String> {
        let key = self
            .inner
            .create_epic(project, issue_type, name, description)
            .await?;
        self.log(
            "created",
            &key,
            format!("{issue_type}: {}", short(name, 160)),
        );
        Ok(key)
    }
    async fn set_epic(&self, key: &str, epic: &str) -> Result<()> {
        self.inner.set_epic(key, epic).await?;
        self.log("epic set", key, format!("under {epic}"));
        Ok(())
    }
    async fn set_text(&self, key: &str, field: &str, text: &str) -> Result<()> {
        self.inner.set_text(key, field, text).await?;
        self.log(
            "field changed",
            key,
            format!("{field}: {}", short(text, 120)),
        );
        Ok(())
    }
    async fn assign(&self, key: &str, user_id: &str, name: &str) -> Result<()> {
        self.inner.assign(key, user_id, name).await?;
        let who = if user_id.is_empty() {
            "nobody".to_string()
        } else if name.is_empty() {
            user_id.to_string()
        } else {
            name.to_string()
        };
        self.log("assigned", key, format!("to {who}"));
        Ok(())
    }
}
