//! Where the preconditions of a new test go: a text field of its own (named like
//! "Pre-Condition"), Xray Pre-Condition issues associated with the test (an identical one is
//! reused), or, when neither is there, the description.
use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::{json, Value};

use crate::jira::{is_precondition_name, JiraApi};
use crate::store::Store;

/// Most Pre-Conditions remembered per project.
const MAX_REMEMBERED: usize = 500;

/// Where a test's preconditions went.
#[derive(Clone, Debug, PartialEq)]
pub enum Placed {
    /// In the text field with this name.
    Field(String),
    /// In this Xray Pre-Condition; true when it already existed.
    Issue(String, bool),
}

impl Placed {
    /// For the draft's note: "preconditions in Pre-Condition", "Pre-Condition SHOP-210".
    pub fn note(&self) -> String {
        match self {
            Placed::Field(f) => format!("preconditions in {f}"),
            Placed::Issue(k, false) => format!("Pre-Condition {k}"),
            Placed::Issue(k, true) => format!("Pre-Condition {k} (existing)"),
        }
    }
    /// For the publish result: the field name or the Pre-Condition's key.
    pub fn short(&self) -> String {
        match self {
            Placed::Field(f) => f.clone(),
            Placed::Issue(k, _) => k.clone(),
        }
    }
}

/// The same precondition, whatever its case, spacing or final full stop.
pub fn normal(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', ';', ':'])
        .to_lowercase()
}

/// A Pre-Condition's summary: the first line of the text, at most 120 characters.
pub fn summary(text: &str) -> String {
    let first = text
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '•']).trim())
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let mut s: String = first.chars().take(120).collect();
    if first.chars().count() > 120 {
        s = s.trim_end().to_string() + "…";
    }
    s.trim_end_matches(['.', ';', ':']).to_string()
}

fn remembered_key(project: &str) -> String {
    format!("preconditions:{project}")
}

/// Places the preconditions of the tests of one publish run; reads Jira only once, when the
/// first test with preconditions needs it.
pub struct Preconditions<'a> {
    mode: String,
    project: &'a str,
    jira: &'a dyn JiraApi,
    store: &'a Store,
    /// The text field: None until looked for, then Some(None) when there is none (or it failed).
    field: Option<Option<(String, String)>>,
    /// Xray's Pre-Condition issue type: None until looked for.
    pc_type: Option<Option<String>>,
    /// precondition (normalised) -> Pre-Condition key
    known: BTreeMap<String, String>,
}

impl<'a> Preconditions<'a> {
    pub fn new(mode: &str, project: &'a str, jira: &'a dyn JiraApi, store: &'a Store) -> Self {
        Self {
            mode: mode.trim().to_lowercase(),
            project,
            jira,
            store,
            field: None,
            pc_type: None,
            known: BTreeMap::new(),
        }
    }

    async fn field(&mut self) -> Option<(String, String)> {
        if self.field.is_none() {
            let f = match self.jira.precondition_field().await {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!("finding the precondition field failed: {e:#}");
                    None
                }
            };
            self.field = Some(f);
        }
        self.field.clone().flatten()
    }

    /// Xray's Pre-Condition type, and the Pre-Conditions there are: the team's by summary, then
    /// those this app made.
    async fn pc_type(&mut self) -> Option<String> {
        if let Some(t) = &self.pc_type {
            return t.clone();
        }
        let t = self
            .jira
            .issue_types(self.project)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|t| is_precondition_name(t));
        if let Some(t) = &t {
            let jql = format!(
                "project = \"{}\" AND issuetype = \"{t}\" ORDER BY key DESC",
                self.project
            );
            match self.jira.search(&jql, 1000).await {
                Ok(found) => {
                    for i in found {
                        self.known.entry(normal(&i.summary)).or_insert(i.key);
                    }
                }
                Err(e) => tracing::warn!("reading the Pre-Conditions failed: {e:#}"),
            }
            if let Ok(Some(Value::Object(m))) =
                self.store.get_setting(&remembered_key(self.project))
            {
                for (k, v) in m {
                    if let Some(v) = v.as_str() {
                        self.known.insert(k, v.to_string());
                    }
                }
            }
        }
        self.pc_type = Some(t.clone());
        t
    }

    fn remember(&self, text: &str, key: &str) {
        let k = remembered_key(self.project);
        let mut m = match self.store.get_setting(&k) {
            Ok(Some(Value::Object(m))) => m,
            _ => serde_json::Map::new(),
        };
        m.insert(normal(text), json!(key));
        while m.len() > MAX_REMEMBERED {
            let Some(first) = m.keys().next().cloned() else {
                break;
            };
            m.remove(&first);
        }
        if let Err(e) = self.store.put_setting(&k, &Value::Object(m)) {
            tracing::warn!("remembering Pre-Condition {key} failed: {e:#}");
        }
    }

    /// The preconditions will most likely have a place of their own.
    pub async fn has_place(&mut self) -> bool {
        match self.mode.as_str() {
            "field" => self.field().await.is_some(),
            "xray" => self.pc_type().await.is_some(),
            "auto" => self.field().await.is_some() || self.pc_type().await.is_some(),
            _ => false,
        }
    }

    /// Put `text` where the test tool keeps preconditions. None: nowhere (it stays in the
    /// description).
    pub async fn place(&mut self, test: &str, text: &str) -> Result<Option<Placed>> {
        let text = text.trim();
        if text.is_empty() || !matches!(self.mode.as_str(), "auto" | "field" | "xray") {
            return Ok(None);
        }
        if self.mode != "xray" {
            if let Some((id, name)) = self.field().await {
                match self.jira.set_text(test, &id, text).await {
                    Ok(()) => return Ok(Some(Placed::Field(name))),
                    Err(e) if self.mode == "field" => return Err(e),
                    Err(e) => {
                        // e.g. not on the test's screen: not tried again in this run
                        tracing::warn!("{test}: writing the preconditions to {name} failed: {e:#}");
                        self.field = Some(None);
                    }
                }
            }
            if self.mode == "field" {
                return Ok(None);
            }
        }
        let Some(t) = self.pc_type().await else {
            return Ok(None);
        };
        let n = normal(text);
        if let Some(k) = self.known.get(&n).cloned() {
            match self.jira.add_precondition(&k, test).await {
                Ok(()) => return Ok(Some(Placed::Issue(k, true))),
                // e.g. deleted since: a new one is made
                Err(e) => {
                    tracing::warn!("{test}: adding Pre-Condition {k} failed: {e:#}");
                    self.known.remove(&n);
                }
            }
        }
        let Some(k) = self
            .jira
            .create_precondition(self.project, &t, &summary(text), text)
            .await?
        else {
            return Ok(None);
        };
        self.known.insert(n, k.clone());
        self.remember(text, &k);
        self.jira.add_precondition(&k, test).await?;
        Ok(Some(Placed::Issue(k, false)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preconditions_are_compared_and_summarised() {
        assert_eq!(normal("  User is   logged in. "), "user is logged in");
        assert_eq!(normal("User is logged in"), normal("user is LOGGED in."));
        assert_eq!(
            summary("- A user is logged in.\n- The cart is empty"),
            "A user is logged in"
        );
        let long = "x".repeat(200);
        assert_eq!(summary(&long).chars().count(), 121);
        assert_eq!(
            Placed::Issue("P-1".into(), true).note(),
            "Pre-Condition P-1 (existing)"
        );
        assert_eq!(
            Placed::Field("Pre-Condition".into()).note(),
            "preconditions in Pre-Condition"
        );
    }
}
