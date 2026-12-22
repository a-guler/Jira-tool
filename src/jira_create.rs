//! Creating an issue in a Jira whose screens and priorities are the company's own.
//!
//! Jira refuses a whole new issue for one field that is not on the project's create screen or a
//! value it does not know. [`JiraClient::make`] looks at the screen first, leaves such a field out
//! and writes it on the new issue afterwards; what cannot be set at all is said by name.
use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::{bail, Result};
use reqwest::StatusCode;
use serde_json::{json, Value};

use super::{new_key, refusal, severity_forms, CreateField, FieldChange, JiraClient};
use crate::sync::Locked;
use crate::trouble;

/// An issue to create.
#[derive(Default)]
pub(super) struct New<'a> {
    pub project: &'a str,
    pub issue_type: &'a str,
    pub summary: &'a str,
    pub description: &'a str,
    pub labels: &'a [String],
    pub priority: Option<&'a str>,
    pub fix_versions: &'a [String],
    pub fields: &'a [FieldChange],
    pub more: Vec<Extra>,
}

/// A field that goes with the request that creates an issue.
pub(super) struct Extra {
    id: String,
    /// The field, for a message.
    name: String,
    /// The ways to write its value; Jira may take only one of them.
    forms: Vec<Value>,
    /// Those not tried yet.
    left: VecDeque<Value>,
    /// Why Jira refused it first.
    refused: Option<String>,
}

impl Extra {
    pub(super) fn new(id: &str, name: &str, forms: Vec<Value>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            left: forms.iter().cloned().collect(),
            forms,
            refused: None,
        }
    }
}

/// The longest text Jira keeps in a field: a longer one is refused on every screen.
const LONGEST_TEXT: usize = 32_767;

/// The priorities the app works with, the most important first.
const PRIORITIES: [&str; 4] = ["highest", "high", "medium", "low"];

/// The name `own` (a project's priorities, the most important first) has for `wanted`: the same
/// name, one that contains it ("2 - High"), or for the app's own four the one at that place.
/// None: `own` has no name for it.
pub fn own_priority(wanted: &str, own: &[String]) -> Option<String> {
    let want = wanted.trim().to_lowercase();
    if let Some(p) = own.iter().find(|p| p.trim().to_lowercase() == want) {
        return Some(p.clone());
    }
    let has = |p: &&String| {
        let p = p.to_lowercase();
        let mut words = p.split(|c: char| !c.is_alphanumeric());
        !want.is_empty() && words.any(|w| w == want)
    };
    let mut named = own.iter().filter(has);
    if let (Some(p), None) = (named.next(), named.next()) {
        return Some(p.clone());
    }
    let place = PRIORITIES.iter().position(|p| *p == want)?;
    let set: Vec<&String> = own
        .iter()
        .filter(|p| {
            let p = p.trim().to_lowercase();
            let none = [
                "none",
                "not set",
                "unset",
                "unprioritized",
                "undefined",
                "tbd",
            ];
            !none.contains(&p.as_str())
        })
        .collect();
    let at = match set.len() {
        0 | 1 => return None,
        2 => place / 2,
        3 => place.saturating_sub(1),
        n => place.min(n - 1),
    };
    set.get(at).map(|p| p.to_string())
}

impl JiraClient {
    /// The create screen of an issue type, read once. None: Jira does not show it (an old version
    /// or no right to create issues).
    pub(super) async fn screen(
        &self,
        project: &str,
        issue_type: &str,
    ) -> Option<Arc<Vec<CreateField>>> {
        let id = (project.to_string(), issue_type.to_lowercase());
        if let Some(known) = self.screens.locked().get(&id) {
            return known.clone();
        }
        let screen = match self.create_fields(project, issue_type).await {
            Ok(f) => Some(Arc::new(f)),
            Err(e) => {
                tracing::debug!("the create screen of {issue_type} in {project}: {e:#}");
                // Jira was busy or away: ask again next time
                if trouble::of(&e).is_some_and(|r| r.general()) {
                    return None;
                }
                None
            }
        };
        self.screens.locked().insert(id, screen.clone());
        screen
    }

    /// The project's own name for a priority; `wanted` itself when its names are not known.
    pub(super) async fn priority_name(
        &self,
        screen: Option<&[CreateField]>,
        wanted: &str,
    ) -> String {
        let on_screen = screen
            .and_then(|s| s.iter().find(|f| f.id == "priority"))
            .map(|f| f.values.clone())
            .filter(|v| !v.is_empty());
        let own = match on_screen {
            Some(v) => v,
            None => self.priority_names().await.unwrap_or_default(),
        };
        let name = own_priority(wanted, &own).unwrap_or_else(|| wanted.to_string());
        if name != wanted {
            tracing::debug!("priority {wanted} is {name} in this Jira");
        }
        name
    }

    /// Create an issue: its key, and what could not be set ("labels not set: …").
    pub(super) async fn make(&self, new: New<'_>) -> Result<(String, Vec<String>)> {
        let New {
            project,
            issue_type,
            ..
        } = new;
        let screen = self.screen(project, issue_type).await;
        let on_screen = |id: &str| screen.as_ref().map(|s| s.iter().any(|f| f.id == id));
        let names =
            |v: &[String]| json!(v.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>());
        let mut not_set = vec![];
        let mut body = json!({
            "project": {"key": project},
            "issuetype": {"name": issue_type},
            "summary": new.summary.chars().take(250).collect::<String>(),
        });
        let mut more: Vec<Extra> = vec![];
        if !new.description.is_empty() {
            match new.description.chars().count() > LONGEST_TEXT {
                true => body["description"] = json!(new.description),
                false => {
                    let text = vec![json!(new.description)];
                    more.push(Extra::new("description", "description", text));
                }
            }
        }
        if !new.labels.is_empty() {
            more.push(Extra::new("labels", "labels", vec![json!(new.labels)]));
        }
        if let Some(p) = new.priority {
            let p = self
                .priority_name(screen.as_ref().map(|s| s.as_slice()), p)
                .await;
            more.push(Extra::new(
                "priority",
                "priority",
                vec![json!({ "name": p })],
            ));
        }
        if !new.fix_versions.is_empty() {
            let name = format!("fix version {}", new.fix_versions.join(", "));
            let forms = vec![names(new.fix_versions)];
            more.push(Extra::new("fixVersions", &name, forms));
        }
        for change in new.fields {
            let (id, forms) = match change {
                FieldChange::Components(c) => ("components".to_string(), vec![names(c)]),
                FieldChange::AffectsVersions(v) => ("versions".to_string(), vec![names(v)]),
                FieldChange::Priority(p) => ("priority".to_string(), vec![json!({ "name": p })]),
                FieldChange::Labels(l) => ("labels".to_string(), vec![json!(l)]),
                FieldChange::Severity(s) => {
                    let ids = self.severity_ids().await?;
                    let here = ids.iter().find(|i| on_screen(i) == Some(true));
                    let id = here.or(ids.first()).cloned().unwrap_or_default();
                    let forms = severity_forms(s, &self.field_type(&id).await);
                    (id, forms)
                }
            };
            if id.is_empty() {
                not_set.push(format!(
                    "{} not set: no such field is set in Settings → Jira",
                    change.name()
                ));
                continue;
            }
            more.retain(|x| x.id != id);
            more.push(Extra::new(&id, change.name(), forms));
        }
        more.extend(new.more);
        for x in &mut more {
            if on_screen(&x.id) == Some(false) {
                x.refused = Some(format!(
                    "this field is not on Jira's screens for {issue_type}"
                ));
            } else if let Some(form) = x.left.pop_front() {
                body[&x.id] = form;
            }
        }
        let key = self
            .post_until_taken(issue_type, &mut body, &mut more)
            .await?;
        // what the create screen did not take, the edit screen may
        for x in more.iter().filter(|x| body.get(&x.id).is_none()) {
            if self.edit_any(&key, &x.id, &x.forms).await.is_ok() {
                continue;
            }
            let why = x.refused.as_deref().unwrap_or("Jira refused it");
            tracing::warn!("{key}: {} not set: {why}", x.name);
            not_set.push(format!("{} not set: {why}", x.name));
        }
        Ok((key, not_set))
    }

    /// Jira names the fields it refuses, and creates nothing then: try the next form of such a
    /// field, and at last leave it out. The new issue's key.
    async fn post_until_taken(
        &self,
        issue_type: &str,
        body: &mut Value,
        more: &mut [Extra],
    ) -> Result<String> {
        loop {
            let (status, v) = self.post_issue(body).await?;
            if status != StatusCode::BAD_REQUEST {
                return new_key(status, &v);
            }
            let refused = v["errors"].as_object().cloned().unwrap_or_default();
            let unnamed = refused.is_empty();
            let mut again = false;
            let obj = body.as_object_mut().expect("an object");
            for x in more.iter_mut() {
                if !obj.contains_key(&x.id) || !(unnamed || refused.contains_key(&x.id)) {
                    continue;
                }
                // without a name: the text is the last to blame
                if unnamed && x.id == "description" {
                    continue;
                }
                again = true;
                x.refused.get_or_insert_with(|| refusal(&v, Some(&x.id)));
                match x.left.pop_front().filter(|_| !unnamed) {
                    Some(form) => obj.insert(x.id.clone(), form),
                    None => obj.remove(&x.id),
                };
            }
            if !again {
                // what was refused before is why a required field is missing now
                let mut why = vec![refusal(&v, None)];
                let earlier = more.iter().filter(|x| refused.contains_key(&x.id));
                why.extend(earlier.filter_map(|x| x.refused.clone()));
                why.dedup();
                bail!("Jira did not create the {issue_type}: {}", why.join("; "));
            }
            tracing::warn!("creating the {issue_type}: {}", refusal(&v, None));
        }
    }

    /// Write a field of an issue in the first form Jira takes.
    pub(super) async fn edit_any(&self, key: &str, id: &str, forms: &[Value]) -> Result<()> {
        let mut first = None;
        for form in forms {
            let put = self
                .req(reqwest::Method::PUT, &format!("/rest/api/2/issue/{key}"))
                .json(&json!({ "fields": { id: form } }));
            match self.send(put).await {
                Ok(_) => return Ok(()),
                Err(e) => first = first.or(Some(e)),
            }
        }
        Err(first.unwrap_or_else(|| anyhow::anyhow!("no value given")))
    }
}

#[cfg(test)]
mod tests {
    use super::own_priority;

    fn all(own: &[&str]) -> Vec<String> {
        let own: Vec<String> = own.iter().map(|s| s.to_string()).collect();
        ["Highest", "High", "Medium", "Low"]
            .iter()
            .map(|p| own_priority(p, &own).unwrap_or_else(|| "-".into()))
            .collect()
    }

    #[test]
    fn priorities_have_the_projects_own_names() {
        let same = ["Highest", "High", "Medium", "Low", "Lowest"];
        assert_eq!(all(&same), &same[..4]);
        let classic = ["Blocker", "Critical", "Major", "Minor", "Trivial"];
        assert_eq!(all(&classic), &classic[..4]);
        assert_eq!(
            all(&["Blocker", "Critical", "Major", "Minor"]),
            ["Blocker", "Critical", "Major", "Minor"]
        );
        // three steps: the two highest share one
        assert_eq!(
            all(&["Yüksek", "Orta", "Düşük"]),
            ["Yüksek", "Yüksek", "Orta", "Düşük"]
        );
        assert_eq!(
            all(&["Urgent", "Normal"]),
            ["Urgent", "Urgent", "Normal", "Normal"]
        );
        // the name counts more than the place
        assert_eq!(
            all(&["P0 - Showstopper", "P1 - High", "P2 - Medium", "P3 - Low"]),
            ["P0 - Showstopper", "P1 - High", "P2 - Medium", "P3 - Low"]
        );
        assert_eq!(
            all(&["high", "medium", "low"]),
            ["high", "high", "medium", "low"]
        );
        // one name for everything says nothing, nor does an unknown list
        assert_eq!(all(&["None", "Normal"]), ["-"; 4]);
        assert_eq!(all(&[]), ["-"; 4]);
        // a name of its own is not guessed
        let own: Vec<String> = classic.iter().map(|s| s.to_string()).collect();
        assert_eq!(own_priority("critical", &own).as_deref(), Some("Critical"));
        assert_eq!(own_priority("Acil", &own), None);
    }
}
