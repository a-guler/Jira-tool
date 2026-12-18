//! Records every change the app makes in Jira (the "Changes in Jira" history).
//!
//! [`Audited`] wraps a Jira connection: reads pass through, and each write that succeeds is
//! logged in the store with the issue, what was done and when.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::jira::{FieldChange, JiraApi};
use crate::models::{Issue, Project, TestRun, TestStep, Version};
use crate::store::Store;

/// Issues the app created more than once (e.g. a double click before 0.38): the same type and
/// summary in the same project, linked to the same issues. `rows` are [`Store::jira_log`] rows;
/// groups whose id is in `dismissed` are left out. Newest first.
pub fn duplicates(rows: &[Value], dismissed: &HashSet<String>) -> Vec<Value> {
    // (project, type, summary, links) -> [(key, at, summary)]
    type GroupKey = (String, String, String, String);
    type Created = (String, String, String);
    let s = |r: &Value, k: &str| r[k].as_str().unwrap_or("").to_string();
    let mut links: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r["action"] == "linked") {
        let (a, detail) = (s(r, "issue"), s(r, "detail"));
        if let Some(b) = detail.split_whitespace().last() {
            links.entry(a.clone()).or_default().insert(b.to_string());
            links.entry(b.to_string()).or_default().insert(a);
        }
    }
    let norm = |t: &str| {
        t.to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches(['.', '!', ' '])
            .to_string()
    };
    let mut groups: BTreeMap<GroupKey, Vec<Created>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r["action"] == "created") {
        let detail = s(r, "detail");
        let Some((kind, rest)) = detail.split_once(": ") else {
            continue;
        };
        let summary = rest.rsplit_once(" · fix version ").map_or(rest, |(a, _)| a);
        let key = s(r, "issue");
        let linked = links
            .get(&key)
            .map(|l| l.iter().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_default();
        groups
            .entry((s(r, "project"), kind.to_lowercase(), norm(summary), linked))
            .or_default()
            .push((key, s(r, "at"), summary.to_string()));
    }
    let mut out: Vec<Value> = groups
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .filter_map(|((project, _, _, linked), mut v)| {
            v.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
            let keys: Vec<&str> = v.iter().map(|x| x.0.as_str()).collect();
            let id = format!("d{}", crate::analyzer::fingerprint(&keys));
            if dismissed.contains(&id) {
                return None;
            }
            let first = rows
                .iter()
                .find(|r| r["action"] == "created" && r["issue"] == v[0].0.as_str())
                .map(|r| s(r, "detail"))
                .unwrap_or_default();
            Some(json!({
                "id": id,
                "project": project,
                "type": first.split_once(": ").map_or("", |(k, _)| k),
                "summary": v[0].2,
                "links": if linked.is_empty() { vec![] } else { linked.split(',').collect::<Vec<_>>() },
                "issues": v.iter().map(|(k, at, _)| json!({"key": k, "at": at})).collect::<Vec<_>>(),
                "latest": v.last().map(|x| x.1.clone()),
            }))
        })
        .collect();
    out.sort_by(|a, b| b["latest"].as_str().cmp(&a["latest"].as_str()));
    out
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(action: &str, issue: &str, detail: &str, at: &str) -> Value {
        json!({"project": "SHOP", "action": action, "issue": issue, "detail": detail, "at": at})
    }

    #[test]
    fn issues_created_twice_are_found() {
        let rows = vec![
            row(
                "created",
                "SHOP-10",
                "Test: Login works · fix version 2.4",
                "2026-01-01T10:00:00Z",
            ),
            row("linked", "SHOP-10", "Tests SHOP-1", "2026-01-01T10:00:01Z"),
            row(
                "created",
                "SHOP-11",
                "Test: Login  works",
                "2026-01-01T10:00:02Z",
            ),
            row("linked", "SHOP-11", "Tests SHOP-1", "2026-01-01T10:00:03Z"),
            // the same title for another story is not a copy
            row(
                "created",
                "SHOP-12",
                "Test: Login works",
                "2026-01-01T10:00:04Z",
            ),
            row("linked", "SHOP-12", "Tests SHOP-2", "2026-01-01T10:00:05Z"),
            // a story linked from its evidence
            row(
                "created",
                "SHOP-20",
                "Story: Wishlist",
                "2026-01-02T10:00:00Z",
            ),
            row(
                "linked",
                "SHOP-7",
                "Relates SHOP-20",
                "2026-01-02T10:00:01Z",
            ),
            row(
                "created",
                "SHOP-21",
                "Story: Wishlist",
                "2026-01-02T10:00:02Z",
            ),
            row(
                "linked",
                "SHOP-7",
                "Relates SHOP-21",
                "2026-01-02T10:00:03Z",
            ),
            row(
                "created",
                "SHOP-30",
                "Epic: Shopping",
                "2026-01-03T10:00:00Z",
            ),
        ];
        let d = duplicates(&rows, &HashSet::new());
        assert_eq!(d.len(), 2, "{d:#?}");
        // newest first
        assert_eq!(d[0]["type"], "Story");
        assert_eq!(d[0]["links"], json!(["SHOP-7"]));
        assert_eq!(d[1]["summary"], "Login works");
        let keys: Vec<&str> = d[1]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["SHOP-10", "SHOP-11"]);
        // handled groups are hidden; a new copy makes a new group
        let gone: HashSet<String> = [d[0]["id"].as_str().unwrap().to_string()].into();
        assert_eq!(duplicates(&rows, &gone).len(), 1);
        let mut more = rows.clone();
        more.push(row(
            "created",
            "SHOP-22",
            "Story: Wishlist",
            "2026-01-04T10:00:00Z",
        ));
        more.push(row(
            "linked",
            "SHOP-7",
            "Relates SHOP-22",
            "2026-01-04T10:00:01Z",
        ));
        assert_eq!(duplicates(&more, &gone).len(), 2);
    }
}
