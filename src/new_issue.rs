//! Fields that Jira requires for a new issue and nothing in the app fills in ("Team", "Customer").
//!
//! They are asked for in the dialog that approves the creation. The values entered last are kept
//! for the project and the issue type, and go with every new issue as long as Jira requires them.
use std::collections::BTreeMap;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::config::JiraDeployment;
use crate::jira::{is_precondition_name, CreateField, FieldOption, FieldValue};
use crate::store::Store;

/// issue type (lower case) -> its values
type Kept = BTreeMap<String, Vec<FieldValue>>;

fn setting(project: &str) -> String {
    format!("new-issue-values:{project}")
}

fn kept(store: &Store, project: &str) -> Kept {
    let v = store.get_setting(&setting(project)).ok().flatten();
    v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// The values kept for new issues of this type.
pub fn values(store: &Store, project: &str, issue_type: &str) -> Vec<FieldValue> {
    kept(store, project)
        .remove(&issue_type.to_lowercase())
        .unwrap_or_default()
}

/// Always filled in by Jira itself or by the app, whatever is created.
const ALWAYS: &[&str] = &[
    "project",
    "issuetype",
    "summary",
    "description",
    "reporter",
    "attachment",
    "issuelinks",
];

/// What the app creates, for the fields it fills in itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Test,
    Precondition,
    Story,
    Epic,
    Execution,
    TestSet,
    /// A bug or an NCR: its dialog has its own fields for the usual ones.
    Report,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Test,
        Kind::Precondition,
        Kind::TestSet,
        Kind::Execution,
        Kind::Story,
        Kind::Epic,
        Kind::Report,
    ];
    /// Its name in requests.
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Test => "test",
            Kind::Precondition => "precondition",
            Kind::Story => "story",
            Kind::Epic => "epic",
            Kind::Execution => "execution",
            Kind::TestSet => "set",
            Kind::Report => "report",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Kind::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// How the app asks for the value of a field.
fn widget(f: &CreateField) -> &'static str {
    let custom = f.custom.rsplit(':').next().unwrap_or_default();
    let list = !f.options.is_empty();
    if f.id == "comment" {
        return "area";
    }
    match f.kind.as_str() {
        "option-with-child" if list => "cascade",
        "array" if list => "multi",
        "array" if f.items == "user" => "users",
        "array" => "list",
        _ if list => "select",
        "number" => "number",
        "date" => "date",
        "datetime" => "datetime",
        "user" => "user",
        _ if custom == "textarea" || f.id == "environment" => "area",
        _ => "text",
    }
}

/// One of the values of a list, as Jira takes it.
fn option(f: &CreateField, all: &[FieldOption], want: &str) -> Result<(Value, FieldOption)> {
    let Some(o) = all.iter().find(|o| o.id == want || o.name == want) else {
        bail!("{} has no value {want} in Jira any more", f.name);
    };
    let v = match (o.id.as_str(), f.kind.as_str()) {
        ("", "option" | "option-with-child") => json!({ "value": o.name }),
        ("", "string") => json!(o.name),
        ("", _) if f.items == "option" => json!({ "value": o.name }),
        ("", _) => json!({ "name": o.name }),
        (id, _) => json!({ "id": id }),
    };
    Ok((v, o.clone()))
}

/// What was entered for a field, as Jira takes it. None: nothing was entered.
pub fn jira_value(f: &CreateField, input: &Value, cloud: bool) -> Result<Option<Value>> {
    let text = |v: &Value| match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Object(o) => o["id"].as_str().unwrap_or_default().trim().to_string(),
        _ => String::new(),
    };
    let user = |id: String| match cloud {
        true => json!({ "accountId": id }),
        false => json!({ "name": id }),
    };
    let one = text(input);
    let many: Vec<String> = match input {
        Value::Array(a) => a.iter().map(text).filter(|t| !t.is_empty()).collect(),
        _ => one
            .split([',', '\n'])
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
    };
    if many.is_empty() {
        return Ok(None);
    }
    Ok(Some(match widget(f) {
        "select" => option(f, &f.options, &one)?.0,
        "multi" => {
            let all = many.iter().map(|w| Ok(option(f, &f.options, w)?.0));
            json!(all.collect::<Result<Vec<_>>>()?)
        }
        "cascade" => {
            let (mut v, first) = option(f, &f.options, &many[0])?;
            if let Some(second) = many.get(1) {
                v["child"] = option(f, &first.children, second)?.0;
            }
            v
        }
        "number" => match one.replace(',', ".").parse::<f64>() {
            Ok(n) if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 => json!(n as i64),
            Ok(n) if n.is_finite() => json!(n),
            _ => bail!("{} needs a number", f.name),
        },
        "date" => match one.parse::<jiff::civil::Date>() {
            Ok(d) => json!(d.to_string()),
            Err(_) => bail!("{} needs a date", f.name),
        },
        "datetime" => {
            let at = one
                .parse::<jiff::civil::DateTime>()
                .ok()
                .and_then(|d| d.to_zoned_datetime(jiff::tz::TimeZone::system()).ok());
            match at {
                Some(z) => json!(z.strftime("%Y-%m-%dT%H:%M:%S.000%z").to_string()),
                None => bail!("{} needs a date and a time", f.name),
            }
        }
        "user" => user(one),
        "users" => json!(many.into_iter().map(user).collect::<Vec<_>>()),
        "list" => json!(many),
        _ if f.kind == "issuelink" || f.kind == "project" => json!({ "key": one }),
        _ if f.kind == "group" => json!({ "name": one }),
        // a longer text keeps its lines
        _ => json!(input.as_str().map(str::trim).unwrap_or(&one)),
    }))
}

/// A field for the page's form, with what was entered last.
pub(crate) fn field_form(f: &CreateField, entered: Option<Value>) -> Value {
    json!({"id": f.id, "name": f.name, "widget": widget(f), "options": f.options, "input": entered})
}

impl Analyzer {
    /// The issue type the app creates for `kind` in a project. None: the project has none.
    pub(crate) async fn type_of_new(
        &self,
        project: &str,
        kind: Kind,
        given: &str,
    ) -> Option<String> {
        match kind {
            Kind::Test => Some(self.s.test_issue_type.clone()),
            Kind::Story => Some(self.story_type(project).await),
            Kind::Epic => Some(self.epic_type(project).await),
            Kind::Execution => self.plan_types_for(project).await.1.into_iter().next(),
            Kind::TestSet => self.test_set_type_for(project).await.0,
            Kind::Precondition => {
                let mode = self.s.test_preconditions.trim().to_lowercase();
                let all = match mode.as_str() {
                    "auto" | "xray" => self.issue_type_names(project).await,
                    _ => vec![],
                };
                all.into_iter().find(|t| is_precondition_name(t))
            }
            Kind::Report => given.split(',').next().map(|t| t.trim().to_string()),
        }
    }

    /// The app fills this field in for every issue of this kind.
    fn fills_in(&self, kind: Kind, f: &CreateField) -> bool {
        let is = |setting: &str| {
            let s = setting.trim();
            !s.is_empty() && (s == f.id || s.eq_ignore_ascii_case(&f.name))
        };
        // Xray's own fields: it has defaults for them, or the app writes them
        if ALWAYS.contains(&f.id.as_str()) || f.custom.starts_with("com.xpandit.") {
            return true;
        }
        match kind {
            Kind::Test => {
                f.id == "priority" || (f.id == "labels" && !self.s.test_labels.is_empty())
            }
            Kind::Precondition => false,
            Kind::Story => f.id == "labels" || is(&self.s.acceptance_criteria_field),
            Kind::Epic => f.custom.ends_with(":gh-epic-label") || is("Epic Name"),
            Kind::Execution | Kind::TestSet => f.id == "labels" && !self.s.test_labels.is_empty(),
            Kind::Report => {
                let own = ["priority", "labels", "components", "versions"];
                own.contains(&f.id.as_str()) || is(&self.s.severity_field)
            }
        }
    }

    /// The fields Jira requires for new issues of these kinds that have to be entered, by issue
    /// type, with the values entered last. `given`: the types of bugs and NCRs, by commas.
    pub async fn new_issue_fields(&self, project: &str, kinds: &[Kind], given: &str) -> Vec<Value> {
        let mut out: Vec<Value> = vec![];
        let mut wanted: Vec<(Kind, String)> = vec![];
        for kind in kinds {
            if *kind == Kind::Report {
                let given = given.split(',').map(str::trim).filter(|t| !t.is_empty());
                wanted.extend(given.map(|t| (*kind, t.to_string())));
            } else if let Some(ty) = self.type_of_new(project, *kind, given).await {
                wanted.push((*kind, ty));
            }
        }
        for (kind, ty) in wanted {
            let screen = match self.jira.create_screen(project, &ty).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::info!("required fields of {ty} in {project} not read: {e:#}");
                    out.push(json!({"type": ty, "fields": [], "unread": crate::trouble::text(&e)}));
                    continue;
                }
            };
            let kept = values(&self.store, project, &ty);
            let cloud = self.s.jira_deployment == JiraDeployment::Cloud;
            let fields: Vec<Value> = screen
                .iter()
                .filter(|f| f.required && !self.fills_in(kind, f))
                .map(|f| {
                    let old = kept.iter().find(|v| v.id == f.id).map(|v| v.input.clone());
                    // a value that Jira does not have any more has to be chosen again
                    let old = old.filter(|v| matches!(jira_value(f, v, cloud), Ok(Some(_))));
                    field_form(f, old)
                })
                .collect();
            out.push(json!({"type": ty, "fields": fields}));
        }
        out
    }

    /// Keep what was entered for the required fields of an issue type: field id -> input.
    pub async fn keep_new_issue_values(
        &self,
        project: &str,
        issue_type: &str,
        entered: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        let screen = self.jira.create_screen(project, issue_type).await?;
        let cloud = self.s.jira_deployment == JiraDeployment::Cloud;
        let mut new: Vec<FieldValue> = vec![];
        for (id, input) in entered {
            let Some(f) = screen.iter().find(|f| f.id == *id) else {
                bail!("Jira has no field {id} for a new {issue_type}");
            };
            if let Some(value) = jira_value(f, input, cloud)? {
                new.push(FieldValue {
                    id: id.clone(),
                    name: f.name.clone(),
                    input: input.clone(),
                    value,
                });
            }
        }
        self.store.change_setting(&setting(project), |old| {
            let mut all: Kept = old
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let mine = all.entry(issue_type.to_lowercase()).or_default();
            mine.retain(|v| !entered.contains_key(&v.id));
            mine.extend(new.clone());
            Ok(json!(all))
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(kind: &str, items: &str, options: &[(&str, &str)]) -> CreateField {
        CreateField {
            id: "customfield_1".into(),
            name: "Team".into(),
            required: true,
            kind: kind.into(),
            items: items.into(),
            options: options
                .iter()
                .map(|(id, name)| FieldOption {
                    id: id.to_string(),
                    name: name.to_string(),
                    children: vec![],
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn values_are_written_as_jira_takes_them() {
        let teams = [("11", "Red"), ("12", "Blue")];
        let get = |f: &CreateField, v: Value| jira_value(f, &v, false).unwrap();
        let f = field("option", "", &teams);
        assert_eq!(get(&f, json!("12")), Some(json!({"id": "12"})));
        assert_eq!(get(&f, json!("")), None);
        // gone from Jira since
        let e = jira_value(&f, &json!("13"), false).unwrap_err();
        assert!(e.to_string().contains("no value 13"), "{e}");
        let f = field("array", "option", &teams);
        assert_eq!(
            get(&f, json!(["11", "12"])),
            Some(json!([{"id": "11"}, {"id": "12"}]))
        );
        assert_eq!(get(&f, json!([])), None);
        let f = field("option", "", &[("", "Red")]);
        assert_eq!(get(&f, json!("Red")), Some(json!({"value": "Red"})));
        let mut f = field("option-with-child", "", &[("1", "Hardware")]);
        f.options[0].children = vec![FieldOption {
            id: "2".into(),
            name: "Radar".into(),
            children: vec![],
        }];
        assert_eq!(
            get(&f, json!(["1", "2"])),
            Some(json!({"id": "1", "child": {"id": "2"}}))
        );
        let f = field("number", "", &[]);
        assert_eq!(get(&f, json!("3,5")), Some(json!(3.5)));
        assert_eq!(get(&f, json!("4")), Some(json!(4)));
        assert!(jira_value(&f, &json!("four"), false).is_err());
        let f = field("date", "", &[]);
        assert_eq!(get(&f, json!("2026-12-24")), Some(json!("2026-12-24")));
        assert!(jira_value(&f, &json!("24.12."), false).is_err());
        let at = get(&field("datetime", "", &[]), json!("2026-12-24T09:30")).unwrap();
        assert!(at.as_str().unwrap().starts_with("2026-12-24T09:30:00.000"));
        let who = json!({"id": "jdoe", "name": "J. Doe"});
        let f = field("user", "", &[]);
        assert_eq!(get(&f, who.clone()), Some(json!({"name": "jdoe"})));
        assert_eq!(
            jira_value(&f, &who, true).unwrap(),
            Some(json!({"accountId": "jdoe"}))
        );
        assert_eq!(
            get(&field("array", "string", &[]), json!("a, b")),
            Some(json!(["a", "b"]))
        );
        assert_eq!(
            get(&field("string", "", &[]), json!(" one, two ")),
            Some(json!("one, two"))
        );
    }
}
