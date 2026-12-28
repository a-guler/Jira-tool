//! Creating an issue in a Jira whose screens and priorities are the company's own.
//!
//! Jira refuses a whole new issue for one field that is not on the project's create screen or a
//! value it does not know. [`JiraClient::make`] looks at the screen first, leaves such a field out
//! and writes it on the new issue afterwards; what cannot be set at all is said by name.
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use anyhow::{bail, Result};
use reqwest::StatusCode;
use serde_json::{json, Value};

use super::{
    new_key, refusal, severity_forms, AnswerLost, CreateField, FieldChange, JiraApi, JiraClient,
};
use crate::config::JiraDeployment;
use crate::models::{JiraUser, TestStep};
use crate::sync::Locked;
use crate::trouble;

/// An issue to create, with all that can go with the request that creates it.
#[derive(Clone, Debug, Default)]
pub struct NewIssue {
    pub project: String,
    pub issue_type: String,
    pub summary: String,
    pub description: String,
    pub labels: Vec<String>,
    pub priority: Option<String>,
    pub fix_versions: Vec<String>,
    pub fields: Vec<FieldChange>,
    /// Text for fields: the field's name or id, and the text.
    pub texts: Vec<(String, String)>,
    pub assignee: Option<JiraUser>,
    /// The steps of a test, for a test tool that takes them with the request.
    pub steps: Vec<TestStep>,
    /// The description when the test tool keeps the steps.
    pub without_steps: String,
}

/// Something of a new issue that could not be set.
#[derive(Clone, Debug, PartialEq)]
pub struct NotSet {
    /// The field's id in Jira, or the name it was given by.
    pub field: String,
    /// The field, for a message: "labels", "fix version 2.4".
    pub name: String,
    pub why: String,
}

impl fmt::Display for NotSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} not set: {}", self.name, self.why)
    }
}

/// A new issue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Made {
    pub key: String,
    pub not_set: Vec<NotSet>,
    /// The test tool that has the steps already ("xray"); the description is without them then.
    pub steps: Option<&'static str>,
    /// The issue is assigned as wanted.
    pub assigned: bool,
    /// Jira's answer was lost and the issue was found afterwards: what it has is not known.
    pub found: bool,
}

impl Made {
    pub fn new(key: &str) -> Self {
        Self {
            key: key.into(),
            ..Default::default()
        }
    }
    /// The sentences on what could not be set.
    pub fn warnings(&self) -> Vec<String> {
        self.not_set.iter().map(NotSet::to_string).collect()
    }
    pub fn lacks(&self, field: &str) -> bool {
        self.not_set.iter().any(|n| n.field == field)
    }
}

/// How the test tool takes steps with the request that creates a test.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum StepsForm {
    /// Not tried yet.
    #[default]
    Unknown,
    /// In this one of [`step_forms`].
    Works(usize),
    /// Not at all: they are written afterwards.
    Never,
}

/// Steps as Xray's field "Manual Test Steps" takes them: from version 4, and before.
fn step_forms(steps: &[TestStep]) -> Vec<Value> {
    let all = |one: &dyn Fn(usize, &TestStep) -> Value| json!({ "steps": steps.iter().enumerate().map(|(i, s)| one(i, s)).collect::<Vec<_>>() });
    vec![
        all(&|i, s| {
            json!({"index": i + 1, "fields":
                {"Action": s.action, "Data": s.data, "Expected Result": s.expected}})
        }),
        all(&|i, s| json!({"index": i, "step": s.action, "data": s.data, "result": s.expected})),
    ]
}

/// The steps Jira shows for a new test are those that were sent.
fn same_steps(there: &[TestStep], sent: &[TestStep]) -> bool {
    let filled = |s: &TestStep| (s.action.trim().is_empty(), s.expected.trim().is_empty());
    there.len() == sent.len() && there.iter().zip(sent).all(|(a, b)| filled(a) == filled(b))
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
    /// Nothing is said or tried when Jira does not take it: the caller sees to it.
    quiet: bool,
}

impl Extra {
    pub(super) fn new(id: &str, name: &str, forms: Vec<Value>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            left: forms.iter().cloned().collect(),
            forms,
            refused: None,
            quiet: false,
        }
    }
    fn quiet(self) -> Self {
        Self {
            quiet: true,
            ..self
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

    /// Create an issue. `more`: further fields that go with it.
    pub(super) async fn make(&self, new: &NewIssue, mut more: Vec<Extra>) -> Result<Made> {
        let NewIssue {
            project,
            issue_type,
            ..
        } = new;
        let screen = self.screen(project, issue_type).await;
        let on_screen = |id: &str| screen.as_ref().map(|s| s.iter().any(|f| f.id == id));
        let names =
            |v: &[String]| json!(v.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>());
        let mut made = Made::default();
        let mut body = json!({
            "project": {"key": project},
            "issuetype": {"name": issue_type},
            "summary": new.summary.chars().take(250).collect::<String>(),
        });
        // the steps of a test, where the test tool takes them with the request
        let form = *self.steps_form.locked();
        let steps_field = self.steps_field(new, screen.as_ref().map(|s| s.as_slice()));
        let forms = step_forms(&new.steps);
        let steps_field = steps_field.filter(|_| form != StepsForm::Never);
        if let Some((id, kind)) = &steps_field {
            let tried = match form {
                StepsForm::Works(i) => vec![forms[i].clone()],
                _ => forms.clone(),
            };
            more.push(Extra::new(id, "steps", tried).quiet());
            if let Some((id, manual)) = kind {
                more.push(Extra::new(id, "type", vec![manual.clone()]).quiet());
            }
        }
        // the first time, the steps stay in the description until Xray is seen to have them
        let short = steps_field.is_some() && form != StepsForm::Unknown;
        let text = match short {
            true => &new.without_steps,
            false => &new.description,
        };
        if text.chars().count() > LONGEST_TEXT {
            body["description"] = json!(text);
        } else if !text.is_empty() {
            more.push(Extra::new("description", "description", vec![json!(text)]));
        }
        if !new.labels.is_empty() {
            more.push(Extra::new("labels", "labels", vec![json!(new.labels)]));
        }
        if let Some(p) = &new.priority {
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
            let forms = vec![names(&new.fix_versions)];
            more.push(Extra::new("fixVersions", &name, forms));
        }
        for change in &new.fields {
            let (id, forms) = match change {
                FieldChange::Title(t) => ("summary".to_string(), vec![json!(t)]),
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
                made.not_set.push(NotSet {
                    field: change.name().into(),
                    name: change.name().into(),
                    why: "no such field is set in Settings → NCRs and severity".into(),
                });
                continue;
            }
            more.retain(|x| x.id != id);
            more.push(Extra::new(&id, change.name(), forms));
        }
        // a text field that is not on this screen is looked for on the new issue
        let mut later: Vec<&(String, String)> = vec![];
        for t in &new.texts {
            let ids = self.field_ids(&t.0).await.unwrap_or_default();
            match ids.iter().find(|i| on_screen(i) == Some(true)) {
                Some(id) => more.push(Extra::new(id, &t.0, vec![json!(t.1)])),
                None => later.push(t),
            }
        }
        if let Some(u) = new.assignee.as_ref().filter(|u| !u.id.is_empty()) {
            if on_screen("assignee") == Some(true) {
                let who = match self.s.jira_deployment {
                    JiraDeployment::Cloud => json!({ "accountId": u.id }),
                    JiraDeployment::Server => json!({ "name": u.id }),
                };
                more.push(Extra::new("assignee", "assignee", vec![who]).quiet());
            }
        }
        // what Jira requires and nothing above fills in: the values entered for this project
        let kept = (project.to_string(), issue_type.to_lowercase());
        let kept = self.values.locked().get(&kept).cloned().unwrap_or_default();
        for v in kept {
            let field = screen.as_ref().map(|s| s.iter().find(|f| f.id == v.id));
            let wanted = field.is_none_or(|f| f.is_some_and(|f| f.required));
            if wanted && !more.iter().any(|x| x.id == v.id) {
                more.push(Extra::new(&v.id, &v.name, vec![v.value]));
            }
        }
        for x in &mut more {
            if on_screen(&x.id) == Some(false) {
                x.refused = Some(format!(
                    "this field is not on Jira's screens for {issue_type}"
                ));
            } else if let Some(form) = x.left.pop_front() {
                body[&x.id] = form;
            }
        }
        let posted = self
            .post_until_taken(issue_type, &mut body, &mut more)
            .await;
        made.key = match (posted, &steps_field) {
            // perhaps an Xray that stumbles over the steps: look for the test, then without them
            (Err(e), Some(_)) if form == StepsForm::Unknown => {
                return Err(match e.downcast::<AnswerLost>() {
                    Ok(lost) => {
                        *self.steps_form.locked() = StepsForm::Never;
                        AnswerLost { busy: true, ..lost }.into()
                    }
                    Err(e) => e,
                });
            }
            (posted, _) => posted?,
        };
        let key = made.key.clone();
        made.assigned = body.get("assignee").is_some();
        if let Some((id, _)) = &steps_field {
            let sent = body.get(id).and_then(|v| forms.iter().position(|f| f == v));
            made.steps = self.steps_taken(new, &key, sent, short).await;
        }
        // what the create screen did not take, the edit screen may
        for x in more.iter().filter(|x| body.get(&x.id).is_none()) {
            if x.quiet || self.edit_any(&key, &x.id, &x.forms).await.is_ok() {
                continue;
            }
            let why = x.refused.as_deref().unwrap_or("Jira refused it");
            made.not_set.push(NotSet {
                field: x.id.clone(),
                name: x.name.clone(),
                why: why.into(),
            });
        }
        for (field, text) in later {
            if let Err(e) = self.set_text(&key, field, text).await {
                made.not_set.push(NotSet {
                    field: field.clone(),
                    name: field.clone(),
                    why: trouble::text(&e),
                });
            }
        }
        for n in &made.not_set {
            tracing::warn!("{key}: {n}");
        }
        Ok(made)
    }

    /// The field on the create screen that takes a test's steps, and the one for the type of the
    /// test with its value for a test with steps. None: the steps are written afterwards.
    #[allow(clippy::type_complexity)]
    pub(super) fn steps_field(
        &self,
        new: &NewIssue,
        screen: Option<&[CreateField]>,
    ) -> Option<(String, Option<(String, Value)>)> {
        let xray = matches!(self.s.test_steps_mode.as_str(), "auto" | "xray");
        let here = self.s.jira_deployment == JiraDeployment::Server && self.xray.is_none();
        if new.steps.is_empty() || !xray || !here {
            return None;
        }
        let screen = screen?;
        let find = |name: &str, custom: &str| {
            let named = screen.iter().find(|f| f.name.eq_ignore_ascii_case(name));
            named.or(screen.iter().find(|f| f.custom.ends_with(custom)))
        };
        let steps = find("Manual Test Steps", "xray:manual-test-steps-custom-field")?;
        let kind = find("Test Type", "xray:test-type-custom-field").and_then(|f| {
            let manual = f.values.iter().find(|v| v.eq_ignore_ascii_case("manual"))?;
            Some((f.id.clone(), json!({ "value": manual })))
        });
        Some((steps.id.clone(), kind))
    }

    /// After a test was created with its steps in form `sent` (None: Jira refused them): whether
    /// Xray has them. The description is left as it must be: with the steps unless Xray has them.
    async fn steps_taken(
        &self,
        new: &NewIssue,
        key: &str,
        sent: Option<usize>,
        short: bool,
    ) -> Option<&'static str> {
        let describe = async |text: &str| {
            if let Err(e) = self.set_description(key, text).await {
                tracing::warn!("{key}: changing the description failed: {e:#}");
            }
        };
        let Some(form) = sent else {
            if short {
                describe(&new.description).await;
            }
            *self.steps_form.locked() = StepsForm::Never;
            return None;
        };
        if short {
            return Some("xray");
        }
        let path = format!("/rest/raven/1.0/api/test/{key}/step");
        match self.xray_steps(&path).await {
            Ok(there) if same_steps(&there, &new.steps) => {
                tracing::info!("Xray takes the steps with the request that creates a test");
                *self.steps_form.locked() = StepsForm::Works(form);
                describe(&new.without_steps).await;
                Some("xray")
            }
            Ok(there) => {
                tracing::warn!(
                    "{key}: Xray has {} of {} steps sent with the new test; they are written one by one",
                    there.len(),
                    new.steps.len()
                );
                *self.steps_form.locked() = StepsForm::Never;
                if !there.is_empty() {
                    if let Err(e) = self.remove_steps(&path).await {
                        tracing::warn!("{key}: removing its steps failed: {e:#}");
                    }
                }
                None
            }
            // Jira took them; the description keeps them as well
            Err(e) => {
                tracing::warn!("{key}: reading its steps failed: {e:#}");
                Some("xray")
            }
        }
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
