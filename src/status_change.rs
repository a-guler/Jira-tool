//! Changing the status of an issue in Jira ("Close Issue"), as the user approved it.
use anyhow::{anyhow, Result};
use serde_json::{json, Map, Value};

use crate::analyzer::Analyzer;
use crate::config::JiraDeployment;
use crate::new_issue::{field_form, jira_value};

impl Analyzer {
    /// The status of an issue and the changes Jira offers now, with the fields it requires.
    pub async fn status_changes(&self, key: &str) -> Result<Value> {
        let (issue, ways) = tokio::join!(self.issue(key), self.jira.transitions(key));
        let (issue, ways) = (issue?, ways?);
        let ways = ways.iter().map(|t| {
            json!({"id": t.id, "name": t.name, "to": t.to, "done": t.done,
                   "fields": t.required.iter().map(|f| field_form(f, None)).collect::<Vec<_>>()})
        });
        Ok(
            json!({"key": issue.key, "status": issue.status, "done": issue.done,
                  "changes": ways.collect::<Vec<_>>()}),
        )
    }

    /// Make the change `id` of [`Self::status_changes`]. `entered`: the required fields, by id.
    pub async fn change_status_of(
        &self,
        key: &str,
        id: &str,
        entered: &Map<String, Value>,
    ) -> Result<Value> {
        let ways = self.jira.transitions(key).await?;
        let way = ways.iter().find(|t| t.id == id).ok_or_else(|| {
            anyhow!("Jira does not offer this change of status for {key} any more. Open the dialog again")
        })?;
        let cloud = self.s.jira_deployment == JiraDeployment::Cloud;
        let mut fields = Map::new();
        for f in &way.required {
            let value = match entered.get(&f.id) {
                Some(input) => jira_value(f, input, cloud)?,
                None => None,
            };
            let value = value.ok_or_else(|| anyhow!("Jira requires {} for this change", f.name))?;
            fields.insert(f.id.clone(), value);
        }
        if self.s.dry_run {
            tracing::info!("[dry-run] would change the status of {key} to {}", way.to);
            return Ok(json!({"dry_run": true, "status": way.to}));
        }
        self.jira.change_status(key, way, &fields).await?;
        Ok(json!({"dry_run": false, "status": way.to}))
    }
}
