//! Jira REST client (Cloud and Server/Data Center, REST API v2).
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{JiraDeployment, Settings};
use crate::jira_check::ServerInfo;
use crate::kept::Kept;
use crate::models::{
    FieldEdit, Issue, IssueComment, IssueNews, JiraUser, Link, LinkKind, NewFile, Project,
    RunDetail, RunStatuses, RunStep, RunUpdate, Sprint, TestRun, TestStep, Version,
};
use crate::polite::{Gate, SendVia};
use crate::release::LastRun;
use crate::sync::Locked;
use crate::trouble::{self, json_of, Reached, Refused};

#[path = "jira_create.rs"]
mod create;
use create::Extra;
pub use create::{own_priority, Made, NewIssue, NotSet};
#[path = "jira_more.rs"]
mod more;
#[path = "jira_steps.rs"]
mod steps;
pub use more::{Transition, TEST_PLAN};

/// What the rest of the app needs from Jira. Implemented by [`JiraClient`] and the demo fake.
// create_test takes the issue's fields one by one, like create_issue
#[allow(clippy::too_many_arguments)]
#[async_trait]
pub trait JiraApi: Send + Sync {
    /// Forget what was read from Jira and kept for a while (see [`crate::jira_cache`]), so the
    /// next reads ask Jira again ("Read Jira again").
    fn forget(&self) {}
    /// Counts what the app changed in Jira, and every [`Self::forget`]: what was read before the
    /// last one may be out of date.
    fn changes(&self) -> u64 {
        0
    }
    async fn list_projects(&self) -> Result<Vec<Project>>;
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>>;
    /// The issues `jql` finds with their history and comments. Without a history (a connection
    /// that has none) the edits and comments are empty.
    async fn news(&self, jql: &str, limit: usize) -> Result<Vec<IssueNews>> {
        let found = self.search(jql, limit).await?;
        let plain = |issue| IssueNews {
            issue,
            ..Default::default()
        };
        Ok(found.into_iter().map(plain).collect())
    }
    async fn create_issue(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        description: &str,
        labels: &[String],
        priority: Option<&str>,
    ) -> Result<String>;
    /// Create an issue with all of its fields. Where the connection can, they go with the request
    /// that creates it: Jira may require one of them, and it is one request instead of many.
    async fn create(&self, new: &NewIssue) -> Result<Made> {
        let (labels, priority) = (&new.labels, new.priority.as_deref());
        let key = self
            .create_issue(
                &new.project,
                &new.issue_type,
                &new.summary,
                &new.description,
                labels,
                priority,
            )
            .await?;
        let mut made = Made::new(&key);
        if !new.fix_versions.is_empty() {
            made.not_set.push(NotSet {
                field: "fixVersions".into(),
                name: format!("fix version {}", new.fix_versions.join(", ")),
                why: "Jira does not have it".into(),
            });
        }
        for f in &new.fields {
            if let Err(e) = self.set_field(&key, f).await {
                made.not_set.push(NotSet {
                    field: f.name().into(),
                    name: f.name().into(),
                    why: format!("{e:#}"),
                });
            }
        }
        for (field, text) in &new.texts {
            if let Err(e) = self.set_text(&key, field, text).await {
                made.not_set.push(NotSet {
                    field: field.clone(),
                    name: field.clone(),
                    why: format!("{e:#}"),
                });
            }
        }
        Ok(made)
    }
    /// The fields on the screen on which `issue_type` is created. An error: Jira could not say.
    async fn create_screen(&self, _project: &str, _issue_type: &str) -> Result<Vec<CreateField>> {
        Ok(vec![])
    }
    /// The version of this Jira.
    async fn server_info(&self) -> Result<ServerInfo> {
        Ok(ServerInfo::default())
    }
    /// The permissions of the account in a project, by Jira's name for them.
    async fn permissions(&self, _project: &str) -> Result<Vec<(String, bool)>> {
        Ok(vec![])
    }
    /// The test tool that gets the steps of new tests, and whether it takes them with the request
    /// that creates the test. None: they stay in the description.
    async fn steps_go_to(
        &self,
        _project: &str,
        _test_type: &str,
    ) -> Result<Option<(&'static str, bool)>> {
        Ok(None)
    }
    /// The values new issues of this type get in required fields that nothing else fills in.
    fn use_values(&self, _project: &str, _issue_type: &str, _values: Vec<FieldValue>) {}
    /// The severity field as Jira offers it when an issue of this type is created. None: the type
    /// is created without it. An error: Jira could not say.
    async fn severity_field(
        &self,
        _project: &str,
        _issue_type: &str,
    ) -> Result<Option<SeverityField>> {
        let values = self.severities().await?;
        Ok((!values.is_empty()).then_some(SeverityField {
            values,
            required: false,
            free: false,
        }))
    }
    /// Write a test's steps as real test steps (Xray or Zephyr). `None`: no step API, so the steps
    /// stay in the description; otherwise the tool that took them ("xray" / "zephyr").
    async fn add_test_steps(
        &self,
        _key: &str,
        _steps: &[TestStep],
    ) -> Result<Option<&'static str>> {
        Ok(None)
    }
    async fn set_description(&self, _key: &str, _description: &str) -> Result<()> {
        Ok(())
    }
    /// Make `key` an Xray Cucumber test with `steps` (Given / When / Then lines) as its scenario.
    /// false: the connection has no Cucumber fields (the scenario stays in the description).
    async fn set_cucumber(&self, _key: &str, _steps: &str) -> Result<bool> {
        Ok(false)
    }
    /// Link `test_key` to `requirement_key` so the test "tests" the requirement.
    async fn link(&self, test_key: &str, requirement_key: &str, link_type: &str) -> Result<()>;
    /// Each test's run in a test execution (status e.g. PASS, FAIL, TODO), where the test tool
    /// offers it (Xray Server / Data Center). None: not available.
    async fn execution_runs(&self, _execution_key: &str) -> Result<Option<Vec<TestRun>>> {
        Ok(None)
    }
    /// A test's steps as the test tool keeps them (Xray / Zephyr on Server / Data Center).
    /// Empty: none there (they may be in the description).
    async fn test_steps(&self, _key: &str) -> Result<Vec<TestStep>> {
        Ok(vec![])
    }
    /// The steps of many tests, by their keys, where a test tool keeps them (also a Gherkin
    /// scenario, as one step). Tests without any may be left out.
    async fn steps_of(&self, keys: &[String]) -> Result<HashMap<String, Vec<TestStep>>> {
        let mut out = HashMap::new();
        for k in keys {
            out.insert(k.clone(), self.test_steps(k).await?);
        }
        Ok(out)
    }
    /// When each test of an execution was run: (test, day YYYY-MM-DD) for the runs that have a
    /// result. None: the test tool does not say.
    async fn run_dates(&self, _execution_key: &str) -> Result<Option<Vec<(String, String)>>> {
        Ok(None)
    }
    /// The status the test tool itself shows for each of these tests: of its last run, wherever
    /// that was. None: it does not tell.
    async fn test_statuses(&self, _tests: &[String]) -> Result<Option<HashMap<String, String>>> {
        Ok(None)
    }
    /// All runs of a test, in every execution. None: the test tool does not tell.
    async fn runs_of_test(&self, _test: &str) -> Result<Option<Vec<LastRun>>> {
        Ok(None)
    }
    /// The test executions of a test plan. None: the test tool does not tell.
    async fn plan_executions(&self, _plan: &str) -> Result<Option<Vec<String>>> {
        Ok(None)
    }
    /// Add the bug `defect` to the run of `test` in `execution` (Xray Server / Data Center).
    /// false: the connection cannot.
    async fn add_run_defect(&self, _execution: &str, _test: &str, _defect: &str) -> Result<bool> {
        Ok(false)
    }
    /// The run of `test` in `execution` with its steps, read now, to record a result in.
    /// None: the connection cannot.
    async fn run_detail(&self, _execution: &str, _test: &str) -> Result<Option<RunDetail>> {
        Ok(None)
    }
    /// The results a run and a step can get, without "to do" and "executing".
    async fn run_statuses(&self) -> Result<RunStatuses> {
        let v = vec!["PASS".to_string(), "FAIL".to_string()];
        Ok(RunStatuses {
            run: v.clone(),
            step: v,
            todo: "TODO".into(),
        })
    }
    /// Write a result to the run `run` of `test` in `execution`.
    async fn save_run(
        &self,
        _execution: &str,
        _test: &str,
        _run: &RunDetail,
        _result: &RunUpdate,
    ) -> Result<()> {
        anyhow::bail!("test results cannot be written through this Jira connection")
    }
    /// Add a file to a test run as evidence.
    async fn add_evidence(
        &self,
        _execution: &str,
        _test: &str,
        _run: &RunDetail,
        _file: &NewFile,
    ) -> Result<()> {
        anyhow::bail!("evidence cannot be added through this Jira connection")
    }
    /// The text in the test's own precondition field, which can be changed. None: Jira has no
    /// such field.
    async fn precondition_text(&self, _test: &str) -> Result<Option<String>> {
        Ok(None)
    }
    /// What must be true before the test is run: its preconditions in the test tool.
    async fn test_preconditions(&self, _test: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }
    /// Attach a file to an issue.
    async fn attach(&self, _key: &str, _file: &NewFile) -> Result<()> {
        anyhow::bail!("files cannot be attached through this Jira connection")
    }
    /// The largest file Jira takes, in bytes (0: attachments are turned off; None: unknown).
    async fn attachment_limit(&self) -> Result<Option<u64>> {
        Ok(None)
    }
    /// Remove the `link_type` link between two issues, whichever way it points.
    async fn unlink(&self, _a: &str, _b: &str, _link_type: &str) -> Result<()> {
        anyhow::bail!("removing links is not supported by this Jira connection")
    }
    /// The sprints of the project's scrum boards (Jira Software): active and future ones, and the
    /// last closed ones. Empty: no boards with sprints.
    async fn sprints(&self, _project: &str) -> Result<Vec<Sprint>> {
        Ok(vec![])
    }

    /// Add tests to a test execution. Returns how: "xray" (the test tool's own API) or "links"
    /// (issue links between the execution and each test, `link_type`).
    async fn add_tests_to_execution(
        &self,
        execution_key: &str,
        tests: &[String],
        link_type: &str,
    ) -> Result<&'static str> {
        for t in tests {
            self.link(t, execution_key, link_type).await?;
        }
        Ok("links")
    }

    /// The project's components (empty if unknown).
    async fn components(&self, _project: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }

    /// Severity values the connection knows (empty: use the setting or the values in use).
    async fn severities(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }

    /// The priorities Jira offers, highest first (empty if unknown).
    async fn priorities(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }

    /// The names of the project's issue types (empty if unknown).
    async fn issue_types(&self, _project: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }

    /// The issue types of the whole Jira, as far as the account sees them (empty if unknown).
    async fn all_issue_types(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }

    /// The project's versions (fix versions / releases), newest last as Jira lists them.
    async fn versions(&self, _project: &str) -> Result<Vec<Version>> {
        Ok(vec![])
    }

    /// The issue link types with their words for both sides (empty if unknown).
    async fn link_kinds(&self) -> Result<Vec<LinkKind>> {
        Ok(vec![])
    }

    /// The names of the issue link types (empty if unknown).
    async fn link_types(&self) -> Result<Vec<String>> {
        Ok(self
            .link_kinds()
            .await?
            .into_iter()
            .map(|k| k.name)
            .collect())
    }

    /// Every field as (id, name) (empty if unknown).
    async fn fields(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![])
    }

    /// The text field that holds a test's preconditions, as (id, name): the setting
    /// `test_precondition_field`, else a text field named like "Pre-Condition". None: none.
    async fn precondition_field(&self) -> Result<Option<(String, String)>> {
        Ok(None)
    }

    /// Create an Xray Pre-Condition issue of `issue_type` (Server / Data Center) and return its
    /// key. None: the connection cannot.
    async fn create_precondition(
        &self,
        _project: &str,
        _issue_type: &str,
        _summary: &str,
        _conditions: &str,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// Associate an Xray Pre-Condition with a test.
    async fn add_precondition(&self, _precondition: &str, _test: &str) -> Result<()> {
        anyhow::bail!("Pre-Conditions are not supported by this Jira connection")
    }

    /// Your name in Jira (empty when unknown).
    async fn me(&self) -> Result<String> {
        Ok(String::new())
    }

    /// You as a Jira user (None when unknown), e.g. to assign new tests to yourself.
    async fn myself(&self) -> Result<Option<JiraUser>> {
        Ok(None)
    }

    /// The changes of status the issue can make now.
    async fn transitions(&self, _key: &str) -> Result<Vec<Transition>> {
        Ok(vec![])
    }
    /// The fields that can be changed on an issue.
    async fn edit_fields(&self, _key: &str) -> Result<Vec<CreateField>> {
        Ok(vec![])
    }
    /// Give fields of an issue these values, by id.
    async fn enter_fields(
        &self,
        _key: &str,
        _fields: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        anyhow::bail!("changing fields is not supported by this Jira connection")
    }
    /// Make one of them. `fields`: the values of the fields Jira requires for it, by id.
    async fn change_status(
        &self,
        _key: &str,
        _change: &Transition,
        _fields: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        anyhow::bail!("changing the status is not supported by this Jira connection")
    }
    /// Turn a test's steps in Xray or Zephyr into these. None: they are not kept there, nothing
    /// was changed.
    async fn replace_steps(&self, _key: &str, _steps: &[TestStep]) -> Result<Option<&'static str>> {
        Ok(None)
    }
    /// Change the description of an issue that was there before.
    async fn change_description(&self, key: &str, description: &str) -> Result<()> {
        self.set_description(key, description).await
    }
    /// The comments of issues, the oldest first. An issue that is not listed was not read.
    async fn comments(&self, _keys: &[String]) -> Result<HashMap<String, Vec<IssueComment>>> {
        Ok(HashMap::new())
    }
    /// Put a test execution into an Xray test plan.
    async fn add_to_plan(&self, _execution: &str, _plan: &str) -> Result<()> {
        anyhow::bail!("test plans are not supported by this Jira connection")
    }
    /// The tests of an Xray test plan. None: not known, they need not be added.
    async fn plan_tests(&self, _plan: &str) -> Result<Option<Vec<String>>> {
        Ok(None)
    }
    async fn add_tests_to_plan(&self, _plan: &str, _tests: &[String]) -> Result<()> {
        anyhow::bail!("test plans are not supported by this Jira connection")
    }
    /// When the access token ends. None: Jira does not say.
    async fn token_ends(&self) -> Result<Option<String>> {
        Ok(None)
    }
    /// Add a comment to an issue.
    async fn add_comment(&self, _key: &str, _body: &str) -> Result<()> {
        anyhow::bail!("comments are not supported by this Jira connection")
    }

    /// The tests in a test set, when the connection keeps them apart from issue links (Xray on
    /// Server / Data Center). None: the set's members are the tests linked to it.
    async fn test_set_tests(&self, _set_key: &str) -> Result<Option<Vec<String>>> {
        Ok(None)
    }

    /// Add tests to and remove tests from a test set.
    async fn change_test_set(
        &self,
        _set_key: &str,
        _add: &[String],
        _remove: &[String],
    ) -> Result<()> {
        anyhow::bail!("changing test sets is not supported by this Jira connection")
    }

    /// Change one field of an issue.
    async fn set_field(&self, _key: &str, _change: &FieldChange) -> Result<()> {
        anyhow::bail!("changing fields is not supported by this Jira connection")
    }

    /// Jira users whose name or email matches `query` (at most 20).
    async fn find_users(&self, _query: &str) -> Result<Vec<JiraUser>> {
        anyhow::bail!("looking up users is not supported by this Jira connection")
    }

    /// Assign an issue to the user with Jira id `user_id` (empty: unassign). `name` is for the log.
    async fn assign(&self, _key: &str, _user_id: &str, _name: &str) -> Result<()> {
        anyhow::bail!("assigning issues is not supported by this Jira connection")
    }
    /// Create an epic and return its key (Server / DC also need its "Epic Name").
    async fn create_epic(
        &self,
        project: &str,
        issue_type: &str,
        name: &str,
        description: &str,
    ) -> Result<String> {
        self.create_issue(project, issue_type, name, description, &[], None)
            .await
    }
    /// Put an issue under an epic (Cloud: its parent; Server / DC: the "Epic Link" field);
    /// `epic` "" takes it out of its epic.
    async fn set_epic(&self, _key: &str, _epic: &str) -> Result<()> {
        anyhow::bail!("setting the epic is not supported by this Jira connection")
    }
    /// Write a text field given by name or id (e.g. the acceptance criteria field).
    async fn set_text(&self, _key: &str, _field: &str, _text: &str) -> Result<()> {
        anyhow::bail!("writing this field is not supported by this Jira connection")
    }
}

/// A field or issue type named like "Pre-Condition", "Preconditions" or "Ön koşul".
pub fn is_precondition_name(name: &str) -> bool {
    let n: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    [
        "precondition",
        "preconditions",
        "önkoşul",
        "önkoşullar",
        "önkoşulu",
        "önşart",
        "önşartlar",
        "onkosul",
        "onkosullar",
    ]
    .contains(&n.as_str())
}

/// A change to an issue field, from an accepted suggestion.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldChange {
    Title(String),
    Components(Vec<String>),
    Priority(String),
    Severity(String),
    Labels(Vec<String>),
    /// Affects Version/s, by version name.
    AffectsVersions(Vec<String>),
}

impl FieldChange {
    /// The field, for a message.
    pub fn name(&self) -> &'static str {
        match self {
            FieldChange::Title(_) => "title",
            FieldChange::Components(_) => "components",
            FieldChange::Priority(_) => "priority",
            FieldChange::Severity(_) => "severity",
            FieldChange::Labels(_) => "labels",
            FieldChange::AffectsVersions(_) => "affects version",
        }
    }
}

/// How Jira takes the severity of a new issue.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SeverityField {
    /// The values to choose from, in Jira's order. Empty: a text or number field.
    pub values: Vec<String>,
    pub required: bool,
    /// Any value may be typed; `values` are those in use.
    pub free: bool,
}

/// A field on the screen on which an issue type is created.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreateField {
    pub id: String,
    pub name: String,
    pub required: bool,
    /// The values to choose from, as text.
    pub values: Vec<String>,
    pub options: Vec<FieldOption>,
    /// "string", "option", "array", "user", "number", "date", …
    pub kind: String,
    /// What an array holds.
    pub items: String,
    /// The kind of a custom field, e.g. "com.atlassian.…customfieldtypes:textarea".
    pub custom: String,
}

/// A value to choose from.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FieldOption {
    pub id: String,
    pub name: String,
    /// The second choice of a cascading list.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<FieldOption>,
}

/// What new issues get in one field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldValue {
    pub id: String,
    pub name: String,
    /// As it was entered.
    pub input: Value,
    /// As Jira takes it.
    pub value: Value,
}

/// The fields of a create screen: a page of them (Data Center: "values", Cloud: "fields"), or
/// the older answer, where "fields" is an object by field id.
pub fn parse_create_fields(v: &Value) -> Vec<CreateField> {
    fn options(v: &Value) -> Vec<FieldOption> {
        let all = v.as_array().into_iter().flatten();
        all.filter(|a| a["disabled"] != true && a["archived"] != true)
            .map(|a| FieldOption {
                id: match &a["id"] {
                    Value::Number(n) => n.to_string(),
                    id => id.as_str().unwrap_or_default().to_string(),
                },
                name: field_text(a),
                children: options(&a["children"]),
            })
            .filter(|o| !o.name.is_empty())
            .collect()
    }
    let one = |id: &str, f: &Value| {
        let options = options(&f["allowedValues"]);
        CreateField {
            id: id.to_string(),
            name: str_at(f, &["name"]).to_string(),
            // Jira fills in a default by itself
            required: f["required"] == true && f["hasDefaultValue"] != true,
            values: options.iter().map(|o| o.name.clone()).collect(),
            options,
            kind: str_at(f, &["schema", "type"]).to_string(),
            items: str_at(f, &["schema", "items"]).to_string(),
            custom: str_at(f, &["schema", "custom"]).to_string(),
        }
    };
    let list = |a: &Vec<Value>| {
        a.iter()
            .map(|f| {
                let id = str_at(f, &["fieldId"]);
                one(
                    if id.is_empty() {
                        str_at(f, &["key"])
                    } else {
                        id
                    },
                    f,
                )
            })
            .collect()
    };
    match (&v["values"], &v["fields"]) {
        (Value::Array(a), _) | (_, Value::Array(a)) => list(a),
        (_, Value::Object(o)) => o.iter().map(|(id, f)| one(id, f)).collect(),
        _ => vec![],
    }
}

/// A severity in the forms Jira may want it, the one for this field type first: a select list
/// ("option") takes {"value": …}, a text field the text and a number field the number.
fn severity_forms(s: &str, field_type: &str) -> Vec<Value> {
    let s = s.trim();
    let mut forms = vec![json!({ "value": s }), json!(s)];
    if let Ok(n) = s.parse::<i64>() {
        forms.push(json!(n));
    } else if let Some(n) = s.parse::<f64>().ok().filter(|n| n.is_finite()) {
        forms.push(json!(n));
    }
    let fits = |v: &Value| match field_type {
        "number" => v.is_number(),
        "string" => v.is_string(),
        _ => v.is_object(),
    };
    forms.sort_by_key(|v| !fits(v));
    forms
}

/// Fields that hold a planned end date of a test plan or execution, tried in this order:
/// Xray's (Server / DC) "End Date", and Advanced Roadmaps' "Target end".
pub const END_DATE_FIELDS: &[&str] = &[
    "End Date",
    "Planned End Date",
    "Target end",
    "Target End Date",
];

/// A sprint as the agile API returns it (dates as YYYY-MM-DD).
pub fn parse_sprint(v: &Value, board: &str) -> Sprint {
    let day = |k: &str| {
        v[k].as_str()
            .unwrap_or("")
            .chars()
            .take(10)
            .collect::<String>()
    };
    Sprint {
        id: v["id"].as_u64().unwrap_or_default(),
        name: str_at(v, &["name"]).to_string(),
        state: str_at(v, &["state"]).to_lowercase(),
        start: day("startDate"),
        end: day("endDate"),
        goal: str_at(v, &["goal"]).to_string(),
        board: board.to_string(),
    }
}

/// The sprints in the "Sprint" field of an issue: objects, or the texts that Jira Data Center gives,
/// "com.atlassian…Sprint@1f[id=42,rapidViewId=7,state=ACTIVE,name=Sprint 42,startDate=…]".
pub fn sprints_in(field: &Value) -> Vec<Sprint> {
    let all = field.as_array().into_iter().flatten();
    let one = |v: &Value| match v {
        Value::Object(_) => parse_sprint(v, ""),
        _ => sprint_of_text(v.as_str().unwrap_or_default()),
    };
    all.map(one).filter(|s| s.id > 0).collect()
}

fn sprint_of_text(text: &str) -> Sprint {
    const KEYS: &[&str] = &[
        "id",
        "rapidViewId",
        "state",
        "name",
        "startDate",
        "endDate",
        "completeDate",
        "activatedDate",
        "sequence",
        "goal",
        "synced",
        "autoStartStop",
        "incompleteIssuesDestinationId",
    ];
    let inner = text.split_once('[').map_or("", |(_, t)| t);
    let inner = inner.strip_suffix(']').unwrap_or(inner);
    // a name or goal may have commas: a value goes up to the next key that is known
    let mut at: Vec<(usize, usize, &str)> = vec![];
    for k in KEYS {
        let first = format!("{k}=");
        let next = format!(",{k}=");
        if inner.starts_with(&first) {
            at.push((0, first.len(), k));
        } else if let Some(p) = inner.find(&next) {
            at.push((p, p + next.len(), k));
        }
    }
    at.sort_unstable();
    let mut out = serde_json::Map::new();
    for (n, (_, from, k)) in at.iter().enumerate() {
        let to = at.get(n + 1).map_or(inner.len(), |x| x.0);
        let v = inner.get(*from..to).unwrap_or_default();
        if v != "<null>" {
            out.insert(k.to_string(), v.into());
        }
    }
    let id = out.get("id").and_then(Value::as_str);
    let id = id.and_then(|v| v.parse::<u64>().ok()).unwrap_or_default();
    out.insert("id".into(), id.into());
    parse_sprint(&Value::Object(out), "")
}

/// The text of a step field as Xray or Zephyr return it: plain, `{"raw": …}` or
/// `{"value": …}`.
fn step_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Object(o) => ["raw", "value"]
            .iter()
            .filter_map(|k| o.get(*k))
            .map(step_text)
            .find(|t| !t.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Test steps from Xray Server / DC (`[{step, data, result}]`, or `{steps: [{fields: {Action,
/// Data, Expected Result}}]}` in newer versions) or Zephyr (`{stepBeanCollection: […]}`).
pub fn parse_steps(v: &Value) -> Vec<TestStep> {
    let list = v
        .as_array()
        .or_else(|| v["steps"].as_array())
        .or_else(|| v["stepBeanCollection"].as_array());
    let pick = |s: &Value, keys: &[&str]| {
        keys.iter()
            .map(|k| {
                let t = step_text(&s[*k]);
                if t.is_empty() {
                    step_text(&s["fields"][*k])
                } else {
                    t
                }
            })
            .find(|t| !t.is_empty())
            .unwrap_or_default()
    };
    list.into_iter()
        .flatten()
        .map(|s| TestStep {
            action: pick(s, &["step", "Action", "action"]),
            data: pick(s, &["data", "Data"]),
            expected: pick(s, &["result", "Expected Result", "expectedResult"]),
        })
        .filter(|s| !s.action.is_empty() || !s.expected.is_empty())
        .collect()
}

/// A run's or step's comment: its text, or its rendered form without the HTML.
fn comment_text(v: &Value) -> String {
    let raw = step_text(v);
    if !raw.is_empty() {
        return raw;
    }
    let html = regex::Regex::new(r"<[^>]*>").unwrap();
    html.replace_all(str_at(v, &["rendered"]), " ")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A test run of Xray Server / DC with its steps. The texts of a step are read like a test's own
/// ([`parse_steps`]); a comment comes as text or as `{raw, rendered}`.
pub fn parse_run(v: &Value) -> RunDetail {
    let id = |x: &Value| match x {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    };
    let status = |x: &Value| {
        x.as_str()
            .or_else(|| x["name"].as_str())
            .unwrap_or("TODO")
            .to_uppercase()
    };
    let iterations = v["iterations"].as_array().map_or(0, Vec::len);
    let steps = v["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let text = parse_steps(&json!([s])).pop();
            let text = text.unwrap_or(TestStep {
                action: String::new(),
                expected: String::new(),
                data: String::new(),
            });
            RunStep {
                id: id(&s["id"]),
                action: text.action,
                data: text.data,
                expected: text.expected,
                status: status(&s["status"]),
                comment: comment_text(&s["comment"]),
            }
        })
        .collect();
    RunDetail {
        id: id(&v["id"]),
        status: status(&v["status"]),
        comment: comment_text(&v["comment"]),
        steps,
        iterations,
        scenario: ["scenario", "scenarioOutline", "gherkin"]
            .iter()
            .map(|k| str_at(v, &[k]).trim().to_string())
            .find(|t| !t.is_empty())
            .unwrap_or_default(),
    }
}

/// What Xray Server / DC takes to update a run (`PUT /api/testrun/{id}`).
pub fn run_body(r: &RunUpdate) -> Value {
    let mut b = json!({"status": r.status});
    if let Some(c) = &r.comment {
        b["comment"] = json!(c);
    }
    if !r.steps.is_empty() {
        b["steps"] = r
            .steps
            .iter()
            .map(|s| {
                let mut x = json!({"id": s.id, "status": s.status});
                if let Some(c) = &s.comment {
                    x["comment"] = json!(c);
                }
                x
            })
            .collect();
    }
    b
}

/// The names of the results in an Xray status list, without "to do" and "executing"; pass and
/// fail first. None: the list has no pass and fail, so it is not usable.
pub fn result_names(v: &Value) -> Option<Vec<String>> {
    let kind = |n: &String| crate::lead::run_kind(n);
    let mut out: Vec<String> = v
        .as_array()?
        .iter()
        .filter_map(|s| s["name"].as_str())
        .map(str::to_uppercase)
        .filter(|n| !matches!(kind(n), "todo" | "executing"))
        .collect();
    out.sort_by_key(|n| match kind(n) {
        "pass" => 0,
        "fail" => 1,
        _ => 2,
    });
    (out.iter().any(|n| kind(n) == "pass") && out.iter().any(|n| kind(n) == "fail")).then_some(out)
}

const BASE_FIELDS: &[&str] = &[
    "summary",
    "description",
    "issuetype",
    "status",
    "priority",
    "components",
    "labels",
    "parent",
    "issuelinks",
    "created",
    "updated",
    "resolution",
    "resolutiondate",
    "fixVersions",
    "versions",
    "assignee",
    "duedate",
];

/// Flatten Atlassian Document Format (Cloud rich text) or plain strings to text.
pub fn adf_to_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(adf_to_text).collect(),
        Value::Object(o) => {
            if o.get("type").and_then(Value::as_str) == Some("text") {
                return o
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
            }
            let inner = o.get("content").map(adf_to_text).unwrap_or_default();
            let block = matches!(
                o.get("type").and_then(Value::as_str),
                Some("paragraph" | "heading" | "listItem" | "codeBlock" | "tableRow")
            );
            if block {
                inner + "\n"
            } else {
                inner
            }
        }
        other => other.to_string(),
    }
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_str().unwrap_or_default()
}

/// Convert a raw Jira issue JSON into our [`Issue`].
pub fn parse_issue(raw: &Value, ac_field: &str) -> Issue {
    parse_issue_with(raw, ac_field, "")
}

/// The first planned end date found in `ids` (date or date-time), as YYYY-MM-DD.
pub fn end_date_of(fields: &Value, ids: &[String]) -> String {
    ids.iter()
        .filter_map(|id| fields[id.as_str()].as_str())
        .filter_map(|v| v.get(..10))
        .find(|d| crate::dates::day(d).is_some())
        .unwrap_or_default()
        .to_string()
}

/// The text of a select / text / user-picker style custom field value.
fn field_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => ["value", "name", "displayName"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .unwrap_or_default()
            .to_string(),
        Value::Array(a) => a.iter().map(field_text).collect::<Vec<_>>().join(", "),
        Value::Null => String::new(),
        // Jira sends the 2 of a number field as 2.0
        Value::Number(n) => match n.as_f64() {
            Some(x) if x.fract() == 0.0 && x.abs() < 1e15 => format!("{x:.0}"),
            _ => n.to_string(),
        },
        o => o.to_string(),
    }
}

/// Text of a free-form field: plain or rich text (ADF), or the name of a select / user value.
fn detail_text(v: &Value) -> String {
    let rich = v.is_string() || v.get("type").and_then(Value::as_str) == Some("doc");
    let t = if rich { adf_to_text(v) } else { field_text(v) };
    t.trim().to_string()
}

/// Like [`parse_issue`], also reading the severity custom field `severity_field`.
pub fn parse_issue_with(raw: &Value, ac_field: &str, severity_field: &str) -> Issue {
    parse_issue_full(raw, ac_field, severity_field, &[])
}

/// Like [`parse_issue_with`], also reading `details`: (label, field id) pairs such as
/// ("Root cause", "customfield_10070"). Empty values are left out.
pub fn parse_issue_full(
    raw: &Value,
    ac_field: &str,
    severity_field: &str,
    details: &[(String, String)],
) -> Issue {
    let f = &raw["fields"];
    let mut links = Vec::new();
    for l in f["issuelinks"].as_array().into_iter().flatten() {
        for (field, dir) in [("inwardIssue", "inward"), ("outwardIssue", "outward")] {
            if let Some(other) = l.get(field) {
                links.push(Link {
                    link_type: str_at(l, &["type", "name"]).to_string(),
                    direction: dir.to_string(),
                    key: str_at(other, &["key"]).to_string(),
                    issue_type: str_at(other, &["fields", "issuetype", "name"]).to_string(),
                });
            }
        }
    }
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                c.get("name")
                    .and_then(Value::as_str)
                    .or(c.as_str())
                    .map(String::from)
            })
            .collect()
    };
    Issue {
        key: str_at(raw, &["key"]).to_string(),
        issue_type: str_at(f, &["issuetype", "name"]).to_string(),
        summary: str_at(f, &["summary"]).to_string(),
        description: adf_to_text(&f["description"]),
        acceptance_criteria: if ac_field.is_empty() {
            String::new()
        } else {
            adf_to_text(&f[ac_field])
        },
        status: str_at(f, &["status", "name"]).to_string(),
        done_in_jira: None,
        done: str_at(f, &["status", "statusCategory", "key"]) == "done",
        priority: str_at(f, &["priority", "name"]).to_string(),
        severity: if severity_field.is_empty() {
            String::new()
        } else {
            field_text(&f[severity_field])
        },
        components: names(&f["components"]),
        labels: names(&f["labels"]),
        details: details
            .iter()
            .map(|(label, id)| (label.clone(), detail_text(&f[id.as_str()])))
            .filter(|(_, v)| !v.is_empty())
            .collect(),
        parent: str_at(f, &["parent", "key"]).to_string(),
        links,
        other_links: vec![],
        created: str_at(f, &["created"]).to_string(),
        updated: str_at(f, &["updated"]).to_string(),
        resolved: str_at(f, &["resolutiondate"]).to_string(),
        resolution: str_at(f, &["resolution", "name"]).to_string(),
        fix_versions: names(&f["fixVersions"]),
        affects_versions: names(&f["versions"]),
        assignee: str_at(f, &["assignee", "displayName"]).to_string(),
        assignee_id: ["accountId", "name", "key"]
            .iter()
            .map(|k| str_at(f, &["assignee", k]))
            .find(|v| !v.is_empty())
            .unwrap_or_default()
            .to_string(),
        due_date: str_at(f, &["duedate"]).to_string(),
        end_date: String::new(),
        steps: vec![],
        sprints: vec![],
    }
}

/// A user of a history entry or a comment: name and Jira id.
fn person(v: &Value) -> (String, String) {
    let id = ["accountId", "name", "key"]
        .iter()
        .map(|k| str_at(v, &[k]))
        .find(|x| !x.is_empty());
    let name = str_at(v, &["displayName"]).to_string();
    (name, id.unwrap_or_default().to_string())
}

/// The history and comments of an issue read with `expand=changelog` and the comment field.
/// `named`: (id or name of a field, the name it gets in [`FieldEdit::field`]).
pub fn parse_news(raw: &Value, issue: Issue, named: &[(String, &str)]) -> IssueNews {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut edits = vec![];
    for h in list(&raw["changelog"]["histories"]) {
        let (by, by_id) = person(&h["author"]);
        for i in list(&h["items"]) {
            let (field, id) = (str_at(&i, &["field"]), str_at(&i, &["fieldId"]));
            let known = named
                .iter()
                .find(|(n, _)| !n.is_empty() && (n == id || n.eq_ignore_ascii_case(field)));
            edits.push(FieldEdit {
                at: str_at(&h, &["created"]).to_string(),
                by: by.clone(),
                by_id: by_id.clone(),
                field: known.map_or_else(|| field.to_lowercase(), |(_, n)| n.to_string()),
                from: str_at(&i, &["fromString"]).to_string(),
                to: str_at(&i, &["toString"]).to_string(),
                to_id: str_at(&i, &["to"]).to_string(),
            });
        }
    }
    let comments = list(&raw["fields"]["comment"]["comments"])
        .iter()
        .map(more::comment)
        .collect();
    let (creator, creator_id) = person(&raw["fields"]["creator"]);
    IssueNews {
        issue,
        creator,
        creator_id,
        edits,
        comments,
    }
}

type Screen = Option<Arc<Vec<CreateField>>>;

/// Fields known by their type: an administrator may have renamed or translated them. Jira
/// Software's two are looked for by type first, Xray's by name first.
const BY_TYPE: &[(&str, &str)] = &[
    ("Epic Link", "com.pyxis.greenhopper.jira:gh-epic-link"),
    ("Epic Name", "com.pyxis.greenhopper.jira:gh-epic-label"),
    ("Sprint", "com.pyxis.greenhopper.jira:gh-sprint"),
    (
        "Test Type",
        "com.xpandit.plugins.xray:test-type-custom-field",
    ),
    (
        more::TEST_PLAN,
        "com.xpandit.plugins.xray:test-plan-custom-field",
    ),
    (
        steps::MANUAL_STEPS,
        "com.xpandit.plugins.xray:manual-test-steps-custom-field",
    ),
];

pub struct JiraClient {
    http: Client,
    s: Settings,
    /// All Jira fields as (id, name, type, custom type), kept to resolve field names. Like the
    /// next two, an answer is kept only when Jira gave one, until "Read Jira again".
    all_fields: Kept<std::sync::Arc<Vec<[String; 4]>>>,
    /// Xray Server / Data Center is installed in this Jira.
    xray_here: Kept<bool>,
    /// Create screens by (project, issue type); None where Jira does not show one.
    screens: Mutex<HashMap<(String, String), Screen>>,
    /// What new issues get in required fields, by (project, issue type).
    values: Mutex<HashMap<(String, String), Vec<FieldValue>>>,
    /// How Xray takes the steps of a new test.
    steps_form: Mutex<create::StepsForm>,
    /// The names of Jira's priorities, the most important first.
    priority_list: Kept<Vec<String>>,
    /// Issues asked for by key that a list did not have: the key they have now (moved to another
    /// project), or None (deleted, or not to be seen).
    moved: Mutex<HashMap<String, Option<String>>>,
    /// The test step API found in auto mode (None: none)
    steps_api: Kept<Option<&'static str>>,
    /// Where the steps of many tests are read.
    /// Names of fields that Jira does not have, as said in the log
    missing: std::sync::Mutex<std::collections::HashSet<String>>,
    steps_read: Mutex<Option<steps::From>>,
    /// Xray Cloud's API, on Jira Cloud with an Xray API key.
    xray: Option<crate::xray_cloud::XrayCloud>,
    /// Few requests at a time; waits and retries when Jira says it is busy (429 / 503).
    gate: Gate,
}

impl JiraClient {
    pub fn new(s: &Settings) -> Result<Self> {
        let http = crate::http::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()?;
        let xray = (s.jira_deployment == JiraDeployment::Cloud
            && !s.xray_client_id.is_empty()
            && !s.xray_client_secret.is_empty())
        .then(|| {
            crate::xray_cloud::XrayCloud::new(
                http.clone(),
                &s.xray_cloud_url,
                &s.xray_client_id,
                &s.xray_client_secret,
            )
        });
        Ok(Self {
            xray,
            http,
            s: s.clone(),
            all_fields: Default::default(),
            xray_here: Default::default(),
            screens: Default::default(),
            values: Default::default(),
            steps_form: Default::default(),
            priority_list: Default::default(),
            moved: Default::default(),
            steps_api: Default::default(),
            missing: Default::default(),
            steps_read: Default::default(),
            gate: Gate::default(),
        })
    }

    /// The severity field ids: the setting itself (customfield_…), or those of the fields with that
    /// name, lists of values first: a Jira may have several "Severity" fields, one per project.
    async fn severity_ids(&self) -> Result<Vec<String>> {
        let mut ids = self.field_ids(&self.s.severity_field).await?;
        if ids.len() > 1 {
            let all = self.field_list().await?;
            let list = |id: &String| all.iter().any(|[i, _, t, _]| i == id && t == "option");
            ids.sort_by_key(|id| !list(id));
        }
        Ok(ids)
    }

    /// A field's id: the first of [`Self::field_ids`], empty when nothing is set or found.
    async fn field_id(&self, want: &str) -> Result<String> {
        let ids = self.field_ids(want).await?;
        Ok(ids.into_iter().next().unwrap_or_default())
    }

    /// `want` itself when it already is an id (customfield_…, priority, …), else the ids of the
    /// fields with that name: several fields may share one.
    async fn field_ids(&self, want: &str) -> Result<Vec<String>> {
        let want = want.trim();
        if want.is_empty() {
            return Ok(vec![]);
        }
        if want.starts_with("customfield_") || BASE_FIELDS.contains(&want) || want == "environment"
        {
            return Ok(vec![want.to_string()]);
        }
        let all = self.field_list().await?;
        let ids = |fits: &dyn Fn(&[String; 4]) -> bool| -> Vec<String> {
            let found = all.iter().filter(|f| fits(f));
            found.map(|[id, ..]| id.clone()).collect()
        };
        let named = ids(&|[_, n, ..]| n.eq_ignore_ascii_case(want));
        let known = BY_TYPE.iter().find(|(n, _)| n.eq_ignore_ascii_case(want));
        let typed = match known {
            Some((_, custom)) => ids(&|[.., c]| c == custom),
            None => vec![],
        };
        let jira_own = known.is_some_and(|(_, c)| c.starts_with("com.pyxis"));
        let found = match typed.is_empty() || (!jira_own && !named.is_empty()) {
            true => named,
            false => typed,
        };
        if found.is_empty() {
            // asked for with every search: said once
            if self.missing.locked().insert(want.to_lowercase()) {
                tracing::debug!("field \"{want}\" not found in Jira");
            }
        }
        Ok(found)
    }

    /// Which of several fields with one name an issue has: the one on its edit screen.
    async fn id_on(&self, key: &str, ids: Vec<String>) -> Result<String> {
        if ids.len() > 1 {
            let path = format!("/rest/api/2/issue/{key}/editmeta");
            let v = self.send(self.req(reqwest::Method::GET, &path)).await?;
            if let Some(id) = ids.iter().find(|id| v["fields"].get(id.as_str()).is_some()) {
                return Ok(id.clone());
            }
        }
        Ok(ids.into_iter().next().unwrap_or_default())
    }

    /// The names of Jira's priorities, the most important first.
    async fn priority_names(&self) -> Result<Vec<String>> {
        self.priority_list
            .get(async {
                let v = self
                    .send(self.req(reqwest::Method::GET, "/rest/api/2/priority"))
                    .await?;
                let names = v.as_array().into_iter().flatten();
                Ok(names
                    .map(|p| str_at(p, &["name"]).to_string())
                    .filter(|n| !n.is_empty())
                    .collect())
            })
            .await
    }

    /// The key an issue has now, when it was moved to another project: Jira finds it by its old
    /// key, but names it by the new one.
    async fn key_now(&self, key: &str) -> Option<String> {
        if let Some(known) = self.moved.locked().get(key) {
            return known.clone();
        }
        let ask = self
            .req(reqwest::Method::GET, &format!("/rest/api/2/issue/{key}"))
            .query(&[("fields", "summary")]);
        let now = match self.send(ask).await {
            Ok(v) => Some(str_at(&v, &["key"]).to_string())
                .filter(|k| !k.is_empty() && !k.eq_ignore_ascii_case(key)),
            Err(e) if trouble::of(&e).is_none_or(|r| r.general()) => return None,
            Err(_) => None,
        };
        if let Some(k) = &now {
            tracing::info!("{key} is {k} now");
        }
        self.moved.locked().insert(key.to_string(), now.clone());
        now
    }

    /// Add the issues of `asked` that were moved to another project, under the key they were
    /// asked for: whoever knows them by it finds them, and Jira takes it as well.
    async fn with_moved(&self, asked: &[String], mut found: Vec<Issue>) -> Result<Vec<Issue>> {
        let missing: Vec<String> = asked
            .iter()
            .filter(|k| !found.iter().any(|i| i.key.eq_ignore_ascii_case(k)))
            .take(MOVED_AT_MOST)
            .cloned()
            .collect();
        if missing.is_empty() {
            return Ok(found);
        }
        let now: Vec<Option<(String, String)>> = stream::iter(missing)
            .map(|k| async move { self.key_now(&k).await.map(|n| (k, n)) })
            .buffered(crate::polite::MAX_PARALLEL)
            .collect()
            .await;
        let now: Vec<(String, String)> = now.into_iter().flatten().collect();
        let unread: Vec<&str> = now
            .iter()
            .map(|(_, n)| n.as_str())
            .filter(|n| !found.iter().any(|i| i.key == *n))
            .collect();
        if !unread.is_empty() {
            let jql = format!("key in ({})", unread.join(", "));
            found.extend(self.search_once(&jql, unread.len()).await?);
        }
        for (old, new) in now {
            let Some(at) = found.iter().position(|i| i.key == new) else {
                continue;
            };
            if asked.contains(&new) {
                let mut i = found[at].clone();
                i.key = old;
                found.push(i);
            } else {
                found[at].key = old;
            }
        }
        Ok(found)
    }

    /// The type of a field in Jira ("option", "string", "number", …); empty when not known.
    async fn field_type(&self, id: &str) -> String {
        let all = self.field_list().await.unwrap_or_default();
        let found = all.iter().find(|[i, ..]| i == id);
        found.map(|[_, _, t, _]| t.clone()).unwrap_or_default()
    }

    /// Every field as [id, name, type, custom type]. An error when Jira could not say: reading
    /// issues without their severity or epic would look as if they had none.
    async fn field_list(&self) -> Result<std::sync::Arc<Vec<[String; 4]>>> {
        self.all_fields
            .get(async {
                let resp = self
                    .req(reqwest::Method::GET, "/rest/api/2/field")
                    .send_via(&self.gate)
                    .await
                    .reached("Jira")
                    .context("reading Jira's fields")?;
                if matches!(
                    resp.status(),
                    StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
                ) {
                    tracing::warn!("Jira does not list its fields ({})", resp.status());
                    return Ok(Default::default());
                }
                let fields = json_of("Jira", resp)
                    .await
                    .context("reading Jira's fields")?;
                Ok(std::sync::Arc::new(
                    fields
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|f| {
                            [
                                str_at(f, &["id"]).to_string(),
                                str_at(f, &["name"]).to_string(),
                                str_at(f, &["schema", "type"]).to_string(),
                                str_at(f, &["schema", "custom"]).to_string(),
                            ]
                        })
                        .collect(),
                ))
            })
            .await
    }

    /// Whether Xray Server / Data Center is installed: its list of test statuses exists. An error
    /// when it could not be asked (nothing is assumed then).
    async fn xray_here(&self) -> Result<bool> {
        self.xray_here
            .get(async {
                let r = self
                    .req(
                        reqwest::Method::GET,
                        "/rest/raven/1.0/api/settings/teststatuses",
                    )
                    .send_via(&self.gate)
                    .await
                    .reached("Jira")
                    .context("asking for Xray")?;
                let here = match r.status() {
                    c if c.is_success() => {
                        // what the team's own results mean
                        crate::run_status::learn(&r.json().await.unwrap_or_default());
                        true
                    }
                    // it is there, this account may not read its settings
                    StatusCode::FORBIDDEN => true,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => false,
                    c => {
                        json_of("Jira", r).await.context("asking for Xray")?;
                        bail!("Xray could not be asked ({c})")
                    }
                };
                tracing::info!("Xray: {}", if here { "installed" } else { "not found" });
                Ok(here)
            })
            .await
    }

    /// Every item of a paged Xray list (`page`, `limit`), each `id` once. None: Xray has no such
    /// list ([`StatusCode::NOT_FOUND`]).
    async fn xray_pages(&self, path: &str, id: &str) -> Result<Option<Vec<Value>>> {
        let mut out: Vec<Value> = vec![];
        let mut seen = std::collections::HashSet::new();
        for page in 1..=XRAY_PAGES {
            let resp = self
                .req(reqwest::Method::GET, path)
                .query(&[("page", page.to_string()), ("limit", XRAY_PAGE.to_string())])
                .send_via(&self.gate)
                .await
                .reached("Jira")
                .context("reading from Xray")?;
            if resp.status() == StatusCode::NOT_FOUND {
                if page == 1 {
                    return Ok(None);
                }
                break;
            }
            let v = json_of("Jira", resp).await.context("reading from Xray")?;
            let got = v.as_array().cloned().unwrap_or_default();
            let n = got.len();
            let before = out.len();
            out.extend(
                got.into_iter()
                    .filter(|x| seen.insert(str_at(x, &[id]).to_string())),
            );
            // the last page is short; a round number may be Xray's own, lower maximum. A server
            // that does not page sends the same list again: nothing new, so it ends there too.
            if n == 0 || out.len() == before || (n < XRAY_PAGE && !n.is_multiple_of(50)) {
                break;
            }
        }
        Ok(Some(out))
    }

    /// One search, as it is.
    async fn search_once(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        let found = self.search_raw(jql, limit, false).await?;
        Ok(found.into_iter().map(|(i, _)| i).collect())
    }

    /// One search: the issues, and as Jira sent them. `news`: with their history and comments.
    async fn search_raw(&self, jql: &str, limit: usize, news: bool) -> Result<Vec<(Issue, Value)>> {
        let severities = self.severity_ids().await?;
        let severity = severities.first().cloned().unwrap_or_default();
        let details = self.detail_fields().await?;
        let mut fields: Vec<&str> = BASE_FIELDS.to_vec();
        if !self.s.acceptance_criteria_field.is_empty() {
            fields.push(&self.s.acceptance_criteria_field);
        }
        fields.extend(severities.iter().map(String::as_str));
        fields.extend(details.iter().map(|(_, id)| id.as_str()));
        let ends = self.end_date_fields().await?;
        fields.extend(ends.iter().map(String::as_str));
        // Server / DC keep the epic in the "Epic Link" field (Cloud: parent)
        let epic_link = match self.s.jira_deployment {
            JiraDeployment::Server => self.field_id("Epic Link").await?,
            JiraDeployment::Cloud => String::new(),
        };
        if !epic_link.is_empty() {
            fields.push(&epic_link);
        }
        let sprint = self.field_id("Sprint").await?;
        if !sprint.is_empty() {
            fields.push(&sprint);
        }
        if news {
            fields.extend(["comment", "creator"]);
        }
        let expand = if news { "changelog" } else { "" };
        let fields = fields.join(",");
        let mut raw: Vec<Value> = Vec::new();
        match self.s.jira_deployment {
            JiraDeployment::Cloud => {
                // Enhanced search with token pagination (the old /search is retired on Cloud)
                let mut token: Option<String> = None;
                while raw.len() < limit {
                    let mut q = vec![
                        ("jql", jql.to_string()),
                        ("fields", fields.clone()),
                        ("maxResults", "100".into()),
                    ];
                    if news {
                        q.push(("expand", expand.into()));
                    }
                    if let Some(t) = &token {
                        q.push(("nextPageToken", t.clone()));
                    }
                    let v = self
                        .send(
                            self.req(reqwest::Method::GET, "/rest/api/2/search/jql")
                                .query(&q),
                        )
                        .await
                        .context("Jira search failed")?;
                    raw.extend(v["issues"].as_array().cloned().unwrap_or_default());
                    token = v["nextPageToken"].as_str().map(String::from);
                    if token.is_none() || v["isLast"].as_bool() == Some(true) {
                        break;
                    }
                }
            }
            JiraDeployment::Server => {
                // the first page says how many there are; the other pages are read at the same
                // time (the polite layer keeps at most MAX_PARALLEL requests open)
                let want = SERVER_PAGE.min(limit.max(1));
                let page_at = |start: usize| {
                    let mut q = vec![
                        ("jql", jql.to_string()),
                        ("fields", fields.clone()),
                        ("startAt", start.to_string()),
                        ("maxResults", want.to_string()),
                    ];
                    if news {
                        q.push(("expand", expand.into()));
                    }
                    async move {
                        let v = self
                            .send(
                                self.req(reqwest::Method::GET, "/rest/api/2/search")
                                    .query(&q),
                            )
                            .await
                            .context("Jira search failed")?;
                        let total = v["total"].as_u64().unwrap_or(0) as usize;
                        anyhow::Ok((v["issues"].as_array().cloned().unwrap_or_default(), total))
                    }
                };
                let (first, total) = page_at(0).await?;
                // Jira may send fewer than asked (its own maximum): the pages follow its size
                let starts = later_pages(first.len(), total, limit);
                raw.extend(first);
                if !starts.is_empty() {
                    let pages: Vec<Result<(Vec<Value>, usize)>> = stream::iter(starts)
                        .map(page_at)
                        .buffered(crate::polite::MAX_PARALLEL)
                        .collect()
                        .await;
                    for p in pages {
                        raw.extend(p?.0);
                    }
                    // an issue moved between pages while they were read is kept once
                    let mut seen = std::collections::HashSet::new();
                    raw.retain(|i| seen.insert(i["key"].as_str().unwrap_or_default().to_string()));
                }
            }
        }
        raw.truncate(limit);
        Ok(raw
            .into_iter()
            .map(|r| {
                let mut i =
                    parse_issue_full(&r, &self.s.acceptance_criteria_field, &severity, &details);
                if i.severity.is_empty() {
                    let others = severities.iter().skip(1);
                    let filled = others.map(|id| field_text(&r["fields"][id.as_str()]));
                    i.severity = filled
                        .into_iter()
                        .find(|v| !v.is_empty())
                        .unwrap_or_default();
                }
                i.end_date = end_date_of(&r["fields"], &ends);
                if i.parent.is_empty() && !epic_link.is_empty() {
                    i.parent = str_at(&r["fields"], &[epic_link.as_str()]).to_string();
                }
                if !sprint.is_empty() {
                    i.sprints = sprints_in(&r["fields"][sprint.as_str()]);
                }
                (i, if news { r } else { Value::Null })
            })
            .collect())
    }

    /// The fields on the screen on which `issue_type` is created. An error when Jira does not say
    /// (an old version, or no right to create issues).
    async fn create_fields(&self, project: &str, issue_type: &str) -> Result<Vec<CreateField>> {
        let v = self
            .send(self.req(
                reqwest::Method::GET,
                &format!("/rest/api/2/project/{project}"),
            ))
            .await?;
        let id = v["issueTypes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| str_at(t, &["name"]).eq_ignore_ascii_case(issue_type))
            .map(|t| str_at(t, &["id"]).to_string())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("{project} has no issue type {issue_type}"))?;
        let mut all: Vec<CreateField> = vec![];
        // Jira sends at most 50 or so a page; no screen has thousands of fields
        for _ in 0..40 {
            let path = format!("/rest/api/2/issue/createmeta/{project}/issuetypes/{id}");
            let start = all.len().to_string();
            let page = self
                .req(reqwest::Method::GET, &path)
                .query(&[("startAt", start.as_str()), ("maxResults", "100")]);
            let r = page.send_via(&self.gate).await.reached("Jira")?;
            // before Jira 8.4: the older address
            if all.is_empty() && r.status() == StatusCode::NOT_FOUND {
                let old = self
                    .req(reqwest::Method::GET, "/rest/api/2/issue/createmeta")
                    .query(&[
                        ("projectKeys", project),
                        ("issuetypeNames", issue_type),
                        ("expand", "projects.issuetypes.fields"),
                    ]);
                let v = self.send(old).await?;
                all = parse_create_fields(&v["projects"][0]["issuetypes"][0]);
                break;
            }
            let v = json_of("Jira", r).await?;
            let found = parse_create_fields(&v);
            let last = found.is_empty() || v["isLast"] == true;
            all.extend(found);
            if last || v["total"].as_u64().is_none_or(|t| all.len() as u64 >= t) {
                break;
            }
        }
        if all.is_empty() {
            bail!("Jira lists no fields to create a {issue_type} in {project}");
        }
        Ok(all)
    }

    /// Ask Jira to create an issue. [`AnswerLost`] when Jira may have created it without saying
    /// so: the connection was lost after the request went out, or the server failed (5xx).
    async fn post_issue(&self, fields: &Value) -> Result<(StatusCode, Value)> {
        let lost = |why: String| AnswerLost {
            summary: str_at(fields, &["summary"]).to_string(),
            why,
            busy: false,
        };
        let sent = self
            .req(reqwest::Method::POST, "/rest/api/2/issue")
            .json(&json!({ "fields": fields }))
            .send_via(&self.gate)
            .await;
        let resp = match sent {
            Ok(r) => r,
            // Jira was not reached, so nothing was created
            Err(e) if e.is_connect() || e.is_builder() => {
                return Err(Refused::lost("Jira", &e).into())
            }
            Err(e) if e.is_timeout() => bail!(lost("it did not answer in time".into())),
            Err(e) => bail!(lost(format!("the connection was lost: {e}"))),
        };
        let status = resp.status();
        if status.is_server_error() {
            let text = trouble::said(&resp.text().await.unwrap_or_default());
            bail!(AnswerLost {
                busy: status == StatusCode::SERVICE_UNAVAILABLE,
                ..lost(format!("it answered {status} {text}").trim().into())
            });
        }
        // 400 names what is wrong with the issue: the caller may leave it out
        if !status.is_success() && status != StatusCode::BAD_REQUEST {
            json_of("Jira", resp).await?;
            bail!("Jira did not create the issue ({status})");
        }
        let v: Value = match resp.text().await {
            Ok(t) => serde_json::from_str(&t).unwrap_or(Value::Null),
            Err(_) => Value::Null,
        };
        if status.is_success() && str_at(&v, &["key"]).is_empty() {
            bail!(lost("its answer did not name the new issue".into()));
        }
        Ok((status, v))
    }

    /// Which test step API the server has: Xray (Server/DC) or Zephyr Squad, tried on `key`. An
    /// error when Jira could not say; "none" is kept only when neither tool is installed, as one
    /// test may refuse for a reason of its own.
    async fn find_steps_api(&self, key: &str) -> Result<Option<&'static str>> {
        if let Some(known) = self.steps_api.now() {
            return Ok(known);
        }
        let ask = |path: String| async move {
            let r = self
                .req(reqwest::Method::GET, &path)
                .send_via(&self.gate)
                .await
                .reached("Jira")
                .context("looking for the test step API")?;
            match r.status() {
                c if c.is_success() => Ok(true),
                c if c == StatusCode::UNAUTHORIZED || c.is_server_error() => {
                    json_of("Jira", r).await?;
                    bail!("the test step API could not be asked ({c})")
                }
                _ => Ok(false),
            }
        };
        let found = if ask(format!("/rest/raven/1.0/api/test/{key}/step")).await? {
            Some("xray")
        } else if ask(format!(
            "/rest/zapi/latest/teststep/{}",
            self.issue_id(key).await?
        ))
        .await?
        {
            Some("zephyr")
        } else {
            None
        };
        if found.is_some() || !self.xray_here().await? {
            tracing::info!(
                "test steps: {}",
                found.unwrap_or("in the description (no Xray or Zephyr step API)")
            );
            self.steps_api.set(found);
        }
        Ok(found)
    }

    async fn issue_id(&self, key: &str) -> Result<String> {
        let v = self
            .send(
                self.req(reqwest::Method::GET, &format!("/rest/api/2/issue/{key}"))
                    .query(&[("fields", "summary")]),
            )
            .await?;
        Ok(str_at(&v, &["id"]).to_string())
    }

    /// Jira issue ids of `keys` (Xray Cloud names issues by id).
    async fn issue_ids(
        &self,
        keys: &[String],
    ) -> Result<std::collections::HashMap<String, String>> {
        let mut out = std::collections::HashMap::new();
        for chunk in keys.chunks(100) {
            let jql = format!("key in ({})", chunk.join(","));
            let path = if self.s.jira_deployment == JiraDeployment::Cloud {
                "/rest/api/2/search/jql"
            } else {
                "/rest/api/2/search"
            };
            let v = self
                .send(self.req(reqwest::Method::GET, path).query(&[
                    ("jql", jql.as_str()),
                    ("fields", "summary"),
                    ("maxResults", "100"),
                ]))
                .await?;
            for i in v["issues"].as_array().into_iter().flatten() {
                out.insert(
                    str_at(i, &["key"]).to_string(),
                    str_at(i, &["id"]).to_string(),
                );
            }
        }
        if let Some(k) = keys.iter().find(|k| !out.contains_key(*k)) {
            bail!("{k} was not found in Jira");
        }
        Ok(out)
    }

    /// Xray Cloud, when it is to be used for test sets (not with "links").
    fn xray_cloud_sets(&self) -> Option<&crate::xray_cloud::XrayCloud> {
        self.xray
            .as_ref()
            .filter(|_| self.s.test_set_mode != "links")
    }

    /// Whether test sets are read and changed through Xray (Server / Data Center) rather than as
    /// issue links. An error when it could not be asked: links would then be made by mistake.
    async fn uses_xray_sets(&self) -> Result<bool> {
        match self.s.test_set_mode.as_str() {
            "xray" => return Ok(true),
            "links" => return Ok(false),
            _ => {}
        }
        // Xray's REST API for test sets exists on Server / Data Center only
        if self.s.jira_deployment == JiraDeployment::Cloud {
            return Ok(false);
        }
        self.xray_here().await
    }

    /// The configured NCR detail fields as (label, id), leaving out those not found.
    async fn detail_fields(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for name in self
            .s
            .ncr_fields
            .iter()
            .chain(&self.s.ncr_verification_fields)
        {
            for id in self.field_ids(name).await? {
                if !out.iter().any(|(_, i)| i == &id) {
                    out.push((name.trim().to_string(), id));
                }
            }
        }
        Ok(out)
    }

    /// Ids of the planned end date fields this Jira has (see [`END_DATE_FIELDS`]).
    async fn end_date_fields(&self) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for name in END_DATE_FIELDS {
            for id in self.field_ids(name).await? {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        Ok(out)
    }

    fn req(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let r = self
            .http
            .request(method, format!("{}{}", self.s.jira_base_url, path))
            .header("Accept", "application/json");
        match self.s.jira_deployment {
            // Cloud: account email + API token
            JiraDeployment::Cloud => r.basic_auth(&self.s.jira_email, Some(&self.s.jira_api_token)),
            // Server / Data Center: Personal Access Token
            JiraDeployment::Server => r.bearer_auth(&self.s.jira_api_token),
        }
    }

    /// The run of `test` in `execution` (Xray Server / Data Center).
    async fn server_run(&self, execution: &str, test: &str) -> Result<RunDetail> {
        let v = self
            .send(
                self.req(reqwest::Method::GET, "/rest/raven/1.0/api/testrun")
                    .query(&[("testExecIssueKey", execution), ("testIssueKey", test)]),
            )
            .await
            .context("finding the test run in Xray")?;
        let run = parse_run(&v);
        if run.id.is_empty() {
            bail!("Xray returned no test run for {test} in {execution}");
        }
        Ok(run)
    }

    /// A test's steps in Xray, at their address.
    async fn xray_steps(&self, path: &str) -> Result<Vec<TestStep>> {
        let v = self.send(self.req(reqwest::Method::GET, path)).await?;
        Ok(parse_steps(&v))
    }

    /// Take all steps of a new test out again.
    async fn remove_steps(&self, path: &str) -> Result<()> {
        let v = self.send(self.req(reqwest::Method::GET, path)).await?;
        let list = v["stepBeanCollection"].as_array().or(v.as_array());
        for s in list.into_iter().flatten() {
            let id = match &s["id"] {
                Value::String(t) => t.clone(),
                n => n.to_string(),
            };
            let one = format!("{path}/{id}");
            self.send(self.req(reqwest::Method::DELETE, &one)).await?;
        }
        Ok(())
    }

    /// Writing a new test's steps failed after `done` of `all`: take those out again (`path`: the
    /// test's steps), so that the test does not look complete with half of them. The error to
    /// report, which says so when they could not be taken out.
    async fn without_half_steps(
        &self,
        path: &str,
        done: usize,
        all: usize,
        e: anyhow::Error,
    ) -> anyhow::Error {
        // the failed step may have been written as well
        match self.remove_steps(path).await {
            Ok(()) => e.context("the test steps could not be written"),
            Err(why) => {
                tracing::warn!("{path}: removing the steps already written failed: {why:#}");
                e.context(format!(
                    "only {done} of {all} test steps were written: complete them in Jira"
                ))
            }
        }
    }

    /// A board's open and coming sprints and its last three closed ones.
    async fn board_sprints(&self, id: &str, name: &str) -> Result<Vec<Sprint>> {
        let mut out: Vec<Sprint> = vec![];
        for state in ["active,future", "closed"] {
            let mut found: Vec<Sprint> = vec![];
            let mut start = 0;
            // closed sprints come oldest first: page to the end (at most 20 pages)
            for _ in 0..20 {
                let page = self
                    .send(
                        self.req(
                            reqwest::Method::GET,
                            &format!("/rest/agile/1.0/board/{id}/sprint"),
                        )
                        .query(&[
                            ("state", state),
                            ("maxResults", "50"),
                            ("startAt", &start.to_string()),
                        ]),
                    )
                    .await;
                let page = match page {
                    Ok(p) => p,
                    // a board without sprints, or one this account may not see
                    Err(e) if trouble::of(&e).is_some_and(|r| !r.general()) => break,
                    Err(e) => return Err(e),
                };
                let vals = page["values"].as_array().cloned().unwrap_or_default();
                found.extend(vals.iter().map(|v| parse_sprint(v, name)));
                start += vals.len();
                if vals.is_empty() || page["isLast"].as_bool().unwrap_or(true) {
                    break;
                }
            }
            let skip = match state {
                "closed" => found.len().saturating_sub(3),
                _ => 0,
            };
            out.extend(found.into_iter().skip(skip));
        }
        Ok(out)
    }

    async fn send(&self, rb: RequestBuilder) -> Result<Value> {
        json_of("Jira", rb.send_via(&self.gate).await.reached("Jira")?).await
    }
}

/// Jira may have created the issue, but its answer did not arrive. Creating it again could make
/// a second one: look for it first (see [`crate::audit`]).
#[derive(Debug)]
pub struct AnswerLost {
    pub summary: String,
    pub why: String,
    /// The server said that it is busy: another try soon may work.
    pub busy: bool,
}
impl std::fmt::Display for AnswerLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Jira did not confirm that it created \"{}\": {}",
            self.summary, self.why
        )
    }
}
impl std::error::Error for AnswerLost {}

/// Why Jira refused a request, in its own words: for one field, or all of it.
fn refusal(v: &Value, field: Option<&str>) -> String {
    let of = |f: &str| v["errors"][f].as_str().map(String::from);
    if let Some(t) = field.and_then(of) {
        return t;
    }
    let all = trouble::reasons(v);
    if all.is_empty() {
        return "it did not say why".into();
    }
    trouble::together(&all)
}

/// The key of the issue Jira created, or why it refused.
fn new_key(status: StatusCode, v: &Value) -> Result<String> {
    if !status.is_success() {
        bail!("Jira did not create the issue: {}", refusal(v, None));
    }
    Ok(str_at(v, &["key"]).to_string())
}

/// How long sending one file may take.
const UPLOAD_TIME: std::time::Duration = std::time::Duration::from_secs(300);

/// Items asked per page of an Xray list, and the most pages read.
const XRAY_PAGE: usize = 200;
const XRAY_PAGES: usize = 50;

/// Pages of 50 boards read for a project's sprints.
const BOARD_PAGES: usize = 10;

/// Issues asked for by key that are looked for under a new key, per search.
const MOVED_AT_MOST: usize = 50;

/// The ids of a test set's links that make `tests` members of it: those of `link_type`. Other links
/// between the two stay, unless there is no other.
fn links_out(links: &Value, tests: &[String], link_type: &str) -> Vec<String> {
    let links: Vec<&Value> = links.as_array().into_iter().flatten().collect();
    let mut out = vec![];
    for t in tests {
        let to: Vec<&&Value> = links
            .iter()
            .filter(|l| {
                let sides = ["inwardIssue", "outwardIssue"];
                sides.iter().any(|s| str_at(l, &[s, "key"]) == t)
            })
            .collect();
        let typed = |l: &Value| str_at(l, &["type", "name"]).eq_ignore_ascii_case(link_type);
        let any = to.iter().any(|l| typed(l));
        let gone = to.iter().filter(|l| !any || typed(l));
        out.extend(gone.map(|l| str_at(l, &["id"]).to_string()));
    }
    out
}

/// The issues of a `key in (A-1, A-2)` search, and what follows the list (ORDER BY …).
fn keys_of(jql: &str) -> Option<(Vec<String>, String)> {
    let (list, rest) = jql.strip_prefix("key in (")?.split_once(')')?;
    let more = rest.trim_start().to_uppercase();
    if !(more.is_empty() || more.starts_with("ORDER BY")) {
        return None;
    }
    let keys = list.split(',').map(|k| k.trim().to_string());
    Some((keys.filter(|k| !k.is_empty()).collect(), rest.to_string()))
}

/// Which of `keys` Jira says it does not know: its messages (in the user's language) name one
/// issue each. A message with several of them says something else.
fn missing_keys(e: &anyhow::Error, keys: &[String]) -> Vec<String> {
    let Some(r) = trouble::of(e).filter(|r| r.status == Some(StatusCode::BAD_REQUEST)) else {
        return vec![];
    };
    let v: Value = serde_json::from_str(&r.text).unwrap_or_default();
    let mut gone: Vec<String> = vec![];
    for m in v["errorMessages"].as_array().into_iter().flatten() {
        let words: Vec<String> = m
            .as_str()
            .unwrap_or_default()
            .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
            .map(str::to_uppercase)
            .collect();
        let mut named = keys.iter().filter(|k| words.contains(&k.to_uppercase()));
        if let (Some(k), None) = (named.next(), named.next()) {
            gone.push(k.clone());
        }
    }
    gone
}

/// The day of a run's time, from ISO 8601 or Xray Server's "21/Sep/20 10:40 AM".
pub fn run_day(when: &str) -> Option<String> {
    let w = when.trim();
    if let Some(d) = crate::dates::day(w) {
        return Some(d.to_string());
    }
    let first = w.split_whitespace().next()?;
    ["%d/%b/%y", "%d/%b/%Y", "%d.%m.%Y", "%d/%m/%Y"]
        .iter()
        .find_map(|f| crate::dates::Day::strptime(f, first).ok())
        .map(|d| d.to_string())
}

/// The day a test run of Xray was finished.
pub(crate) fn finished(run: &Value) -> Option<String> {
    let when = ["finishedOnIso", "finishedOn", "executedOn"]
        .iter()
        .map(|f| str_at(run, &[f]))
        .find(|s| !s.is_empty())?;
    run_day(when)
}

#[async_trait]
impl JiraApi for JiraClient {
    fn forget(&self) {
        self.all_fields.forget();
        self.priority_list.forget();
        self.screens.locked().clear();
        *self.steps_form.locked() = Default::default();
        self.moved.locked().clear();
        self.xray_here.forget();
        self.steps_api.forget();
    }

    async fn list_projects(&self) -> Result<Vec<Project>> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/project"))
            .await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|p| Project {
                key: str_at(p, &["key"]).into(),
                name: str_at(p, &["name"]).into(),
            })
            .collect())
    }

    async fn news(&self, jql: &str, limit: usize) -> Result<Vec<IssueNews>> {
        let found = self.search_raw(jql, limit, true).await?;
        // the history names custom fields by their names (some versions also by id)
        let mut named = vec![];
        for (set, name) in [
            (&self.s.severity_field, "severity"),
            (&self.s.acceptance_criteria_field, "acceptance criteria"),
        ] {
            let all = self.field_list().await.unwrap_or_default();
            for id in self.field_ids(set).await? {
                if let Some([_, n, ..]) = all.iter().find(|[i, ..]| *i == id) {
                    named.push((n.clone(), name));
                }
                named.push((id, name));
            }
        }
        Ok(found
            .into_iter()
            .map(|(i, raw)| parse_news(&raw, i, &named))
            .collect())
    }
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        let mut found = self.search_once(jql, limit).await;
        // Jira refuses a whole list of issues when one of them was deleted or may not be seen:
        // leave out those it names and read the others
        let Some((mut keys, order)) = keys_of(jql) else {
            return found;
        };
        let asked = keys.clone();
        while let Err(e) = &found {
            let gone = missing_keys(e, &keys);
            if gone.is_empty() || keys.len() == 1 {
                break;
            }
            tracing::info!("not in Jira: {}", gone.join(", "));
            keys.retain(|k| !gone.contains(k));
            if keys.is_empty() {
                found = Ok(vec![]);
                break;
            }
            let jql = format!("key in ({}){order}", keys.join(", "));
            found = self.search_once(&jql, limit).await;
        }
        self.with_moved(&asked, found?).await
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
        let new = NewIssue {
            project: project.into(),
            issue_type: issue_type.into(),
            summary: summary.into(),
            description: description.into(),
            labels: labels.to_vec(),
            priority: priority.map(String::from),
            ..Default::default()
        };
        Ok(self.make(&new, vec![]).await?.key)
    }

    async fn create(&self, new: &NewIssue) -> Result<Made> {
        self.make(new, vec![]).await
    }

    async fn create_screen(&self, project: &str, issue_type: &str) -> Result<Vec<CreateField>> {
        match self.screen(project, issue_type).await {
            Some(s) => Ok(s.to_vec()),
            // again, for the reason
            None => self.create_fields(project, issue_type).await,
        }
    }

    async fn server_info(&self) -> Result<ServerInfo> {
        let path = "/rest/api/2/serverInfo";
        let v = self.send(self.req(reqwest::Method::GET, path)).await?;
        Ok(ServerInfo {
            version: str_at(&v, &["version"]).to_string(),
            cloud: v["deploymentType"]
                .as_str()
                .map(|t| t.eq_ignore_ascii_case("cloud")),
        })
    }

    async fn permissions(&self, project: &str) -> Result<Vec<(String, bool)>> {
        // Jira Cloud wants to know which ones; Data Center sends them all
        let which = "BROWSE_PROJECTS,CREATE_ISSUES,EDIT_ISSUES,LINK_ISSUES,ADD_COMMENTS,\
                     CREATE_ATTACHMENTS,ASSIGN_ISSUES,TRANSITION_ISSUES";
        let ask = self
            .req(reqwest::Method::GET, "/rest/api/2/mypermissions")
            .query(&[("projectKey", project), ("permissions", which)]);
        let v = self.send(ask).await?;
        let all = v["permissions"].as_object().into_iter().flatten();
        Ok(all
            .map(|(k, p)| (k.clone(), p["havePermission"] == true))
            .collect())
    }

    async fn steps_go_to(
        &self,
        project: &str,
        test_type: &str,
    ) -> Result<Option<(&'static str, bool)>> {
        let wanted = self.s.test_steps_mode.as_str();
        if wanted == "description" {
            return Ok(None);
        }
        if self.xray.is_some() && wanted != "zephyr" {
            return Ok(Some(("Xray", false)));
        }
        if wanted == "zephyr" {
            return Ok(Some(("Zephyr", false)));
        }
        if self.s.jira_deployment == JiraDeployment::Cloud || !self.xray_here().await? {
            // Zephyr is found with the first test
            return Ok(None);
        }
        let one = NewIssue {
            steps: vec![TestStep {
                action: String::new(),
                data: String::new(),
                expected: String::new(),
            }],
            ..Default::default()
        };
        let screen = self.screen(project, test_type).await;
        let field = self.steps_field(&one, screen.as_ref().map(|s| s.as_slice()));
        Ok(Some(("Xray", field.is_some())))
    }

    fn use_values(&self, project: &str, issue_type: &str, values: Vec<FieldValue>) {
        let id = (project.to_string(), issue_type.to_lowercase());
        self.values.locked().insert(id, values);
    }

    async fn severity_field(
        &self,
        project: &str,
        issue_type: &str,
    ) -> Result<Option<SeverityField>> {
        let ids = self.severity_ids().await?;
        if ids.is_empty() {
            return Ok(None);
        }
        let screen = self.create_fields(project, issue_type).await?;
        let mut here = ids
            .iter()
            .filter_map(|id| screen.iter().find(|f| f.id == *id));
        Ok(here.next().map(|f| SeverityField {
            free: f.values.is_empty(),
            values: f.values.clone(),
            required: f.required,
        }))
    }

    async fn add_test_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        if let (Some(x), true) = (
            &self.xray,
            matches!(self.s.test_steps_mode.as_str(), "auto" | "xray"),
        ) {
            let id = self.issue_id(key).await?;
            x.add_test_steps(&id, steps)
                .await
                .context("adding Xray Cloud test steps")?;
            return Ok(Some("xray"));
        }
        let api = match self.s.test_steps_mode.as_str() {
            "description" => None,
            "xray" => Some("xray"),
            "zephyr" => Some("zephyr"),
            // auto: the step APIs exist on Server / Data Center only
            _ if self.s.jira_deployment == JiraDeployment::Cloud => None,
            _ => self.find_steps_api(key).await?,
        };
        match api {
            Some("xray") => {
                let path = format!("/rest/raven/1.0/api/test/{key}/step");
                for (n, st) in steps.iter().enumerate() {
                    let put = self
                        .req(reqwest::Method::PUT, &path)
                        .json(&json!({"step": st.action, "data": st.data, "result": st.expected}));
                    if let Err(e) = self.send(put).await {
                        return Err(self.without_half_steps(&path, n, steps.len(), e).await);
                    }
                }
            }
            Some("zephyr") => {
                let id = self.issue_id(key).await?;
                let path = format!("/rest/zapi/latest/teststep/{id}");
                for (n, st) in steps.iter().enumerate() {
                    let post = self
                        .req(reqwest::Method::POST, &path)
                        .json(&json!({"step": st.action, "data": st.data, "result": st.expected}));
                    if let Err(e) = self.send(post).await {
                        return Err(self.without_half_steps(&path, n, steps.len(), e).await);
                    }
                }
            }
            _ => return Ok(None),
        }
        Ok(api)
    }

    async fn set_description(&self, key: &str, description: &str) -> Result<()> {
        self.send(
            self.req(reqwest::Method::PUT, &format!("/rest/api/2/issue/{key}"))
                .json(&json!({"fields": {"description": description}})),
        )
        .await?;
        Ok(())
    }

    async fn set_cucumber(&self, key: &str, steps: &str) -> Result<bool> {
        // Xray Server / Data Center keeps Cucumber tests in its own fields; Xray Cloud does not
        if self.s.jira_deployment != JiraDeployment::Server || self.xray.is_some() {
            return Ok(false);
        }
        let (kind, scenario) = (
            self.field_id("Test Type").await?,
            self.field_id("Cucumber Scenario").await?,
        );
        if kind.is_empty() || scenario.is_empty() {
            return Ok(false);
        }
        let mut fields = json!({});
        fields[&kind] = json!({"value": "Cucumber"});
        fields[&scenario] = json!(steps);
        let cucumber_kind = self.field_id("Cucumber Test Type").await?;
        if !cucumber_kind.is_empty() {
            fields[&cucumber_kind] = json!({"value": "Scenario"});
        }
        self.send(
            self.req(reqwest::Method::PUT, &format!("/rest/api/2/issue/{key}"))
                .json(&json!({ "fields": fields })),
        )
        .await?;
        Ok(true)
    }

    async fn precondition_field(&self) -> Result<Option<(String, String)>> {
        let want = self.s.test_precondition_field.trim();
        let all = self.field_list().await?;
        if !want.is_empty() {
            return Ok(all
                .iter()
                .find(|[id, n, ..]| id == want || n.eq_ignore_ascii_case(want))
                .map(|[id, n, ..]| (id.clone(), n.clone()))
                .or_else(|| {
                    want.starts_with("customfield_")
                        .then(|| (want.to_string(), want.to_string()))
                }));
        }
        // a text field of its own (Xray's fields, e.g. its Pre-Condition association, are not)
        Ok(all
            .iter()
            .find(|[_, n, kind, custom]| {
                kind == "string" && !custom.starts_with("com.xpandit") && is_precondition_name(n)
            })
            .map(|[id, n, ..]| (id.clone(), n.clone())))
    }

    async fn create_precondition(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        conditions: &str,
    ) -> Result<Option<String>> {
        // Xray Server / Data Center keeps the conditions in its own field
        if self.s.jira_deployment != JiraDeployment::Server || self.xray.is_some() {
            return Ok(None);
        }
        let (cond, kind) = (
            self.field_id("Conditions").await?,
            self.field_id("Pre-Condition Type").await?,
        );
        let mut more = vec![];
        if !cond.is_empty() {
            more.push(Extra::new(&cond, "conditions", vec![json!(conditions)]));
        }
        if !kind.is_empty() {
            let manual = vec![json!({"value": "Manual"})];
            more.push(Extra::new(&kind, "type", manual));
        }
        let text = if cond.is_empty() { conditions } else { "" };
        let new = NewIssue {
            project: project.into(),
            issue_type: issue_type.into(),
            summary: summary.into(),
            description: text.into(),
            ..Default::default()
        };
        Ok(Some(self.make(&new, more).await?.key))
    }

    async fn add_precondition(&self, precondition: &str, test: &str) -> Result<()> {
        let api = self
            .send(
                self.req(
                    reqwest::Method::POST,
                    &format!("/rest/raven/1.0/api/precondition/{precondition}/test"),
                )
                .json(&json!({ "add": [test], "remove": [] })),
            )
            .await;
        let Err(first) = api else {
            return Ok(());
        };
        // else through the test's association field
        let id = self
            .field_id("Pre-Conditions association with a Test")
            .await?;
        if id.is_empty() {
            return Err(first);
        }
        tracing::warn!("Xray's Pre-Condition API failed ({first:#}); using the field");
        self.send(
            self.req(reqwest::Method::PUT, &format!("/rest/api/2/issue/{test}"))
                .json(&json!({ "fields": { id: [precondition] } })),
        )
        .await
        .map_err(|_| first)?;
        Ok(())
    }

    async fn link(&self, test_key: &str, requirement_key: &str, link_type: &str) -> Result<()> {
        // inwardIssue <outward description> outwardIssue, e.g. TEST-1 "tests" STORY-1
        let body = json!({
            "type": {"name": link_type},
            "inwardIssue": {"key": test_key},
            "outwardIssue": {"key": requirement_key},
        });
        self.send(
            self.req(reqwest::Method::POST, "/rest/api/2/issueLink")
                .json(&body),
        )
        .await?;
        Ok(())
    }

    async fn components(&self, project: &str) -> Result<Vec<String>> {
        let v = self
            .send(self.req(
                reqwest::Method::GET,
                &format!("/rest/api/2/project/{project}/components"),
            ))
            .await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|c| str_at(c, &["name"]).to_string())
            .filter(|n| !n.is_empty())
            .collect())
    }

    async fn priorities(&self) -> Result<Vec<String>> {
        self.priority_names().await
    }

    async fn test_set_tests(&self, set_key: &str) -> Result<Option<Vec<String>>> {
        if let Some(x) = self.xray_cloud_sets() {
            let id = self.issue_id(set_key).await?;
            return Ok(Some(x.test_set_tests(&id).await?));
        }
        if !self.uses_xray_sets().await? {
            return Ok(None);
        }
        let path = format!("/rest/raven/1.0/api/testset/{set_key}/test");
        let Some(tests) = self.xray_pages(&path, "key").await? else {
            bail!("Xray has no test set {set_key} (404)");
        };
        Ok(Some(
            tests
                .iter()
                .map(|t| str_at(t, &["key"]).to_string())
                .filter(|k| !k.is_empty())
                .collect(),
        ))
    }

    async fn change_test_set(
        &self,
        set_key: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        if let Some(x) = self.xray_cloud_sets() {
            let all: Vec<String> = [set_key.to_string()]
                .into_iter()
                .chain(add.iter().cloned())
                .chain(remove.iter().cloned())
                .collect();
            let ids = self.issue_ids(&all).await?;
            let id = |ks: &[String]| ks.iter().map(|k| ids[k].clone()).collect::<Vec<_>>();
            return x
                .change_test_set(&ids[set_key], &id(add), &id(remove))
                .await;
        }
        if self.uses_xray_sets().await? {
            self.send(
                self.req(
                    reqwest::Method::POST,
                    &format!("/rest/raven/1.0/api/testset/{set_key}/test"),
                )
                .json(&json!({ "add": add, "remove": remove })),
            )
            .await?;
            return Ok(());
        }
        for t in add {
            self.link(t, set_key, &self.s.test_link_type).await?;
        }
        if !remove.is_empty() {
            // a link is removed by its id, found on the set
            let v = self
                .send(
                    self.req(
                        reqwest::Method::GET,
                        &format!("/rest/api/2/issue/{set_key}"),
                    )
                    .query(&[("fields", "issuelinks")]),
                )
                .await?;
            for id in links_out(&v["fields"]["issuelinks"], remove, &self.s.test_link_type) {
                self.send(self.req(
                    reqwest::Method::DELETE,
                    &format!("/rest/api/2/issueLink/{id}"),
                ))
                .await?;
            }
        }
        Ok(())
    }

    async fn issue_types(&self, project: &str) -> Result<Vec<String>> {
        // the project resource lists its issue types on Cloud and Server alike
        let v = self
            .send(self.req(
                reqwest::Method::GET,
                &format!("/rest/api/2/project/{project}"),
            ))
            .await?;
        Ok(v["issueTypes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| str_at(t, &["name"]).to_string())
            .filter(|n| !n.is_empty())
            .collect())
    }

    async fn all_issue_types(&self) -> Result<Vec<String>> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/issuetype"))
            .await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|t| str_at(t, &["name"]).to_string())
            .filter(|n| !n.is_empty())
            .collect())
    }

    async fn link_kinds(&self) -> Result<Vec<LinkKind>> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/issueLinkType"))
            .await?;
        let text = |t: &Value, k: &str| str_at(t, &[k]).trim().to_string();
        Ok(v["issueLinkTypes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| LinkKind {
                name: text(t, "name"),
                inward: text(t, "inward"),
                outward: text(t, "outward"),
            })
            .filter(|k| !k.name.is_empty())
            .collect())
    }

    async fn fields(&self) -> Result<Vec<(String, String)>> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/field"))
            .await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|f| {
                (
                    str_at(f, &["id"]).to_string(),
                    str_at(f, &["name"]).to_string(),
                )
            })
            .filter(|(id, n)| !id.is_empty() && !n.is_empty())
            .collect())
    }

    async fn versions(&self, project: &str) -> Result<Vec<Version>> {
        let v = self
            .send(self.req(
                reqwest::Method::GET,
                &format!("/rest/api/2/project/{project}/versions"),
            ))
            .await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .filter(|x| x["archived"].as_bool() != Some(true))
            .map(|x| Version {
                name: str_at(x, &["name"]).to_string(),
                released: x["released"].as_bool().unwrap_or(false),
                release_date: str_at(x, &["releaseDate"]).to_string(),
                ..Default::default()
            })
            .filter(|x| !x.name.is_empty())
            .collect())
    }

    async fn add_tests_to_execution(
        &self,
        execution_key: &str,
        tests: &[String],
        link_type: &str,
    ) -> Result<&'static str> {
        if tests.is_empty() {
            return Ok(if self.xray.is_some() { "xray" } else { "links" });
        }
        if let Some(x) = &self.xray {
            let all: Vec<String> = [execution_key.to_string()]
                .into_iter()
                .chain(tests.iter().cloned())
                .collect();
            let ids = self.issue_ids(&all).await?;
            let test_ids: Vec<String> = tests.iter().map(|k| ids[k].clone()).collect();
            x.add_tests_to_execution(&ids[execution_key], &test_ids)
                .await
                .context("adding tests to the Xray Cloud test execution")?;
            return Ok("xray");
        }
        if self.s.jira_deployment == JiraDeployment::Server {
            let r = self
                .req(
                    reqwest::Method::POST,
                    &format!("/rest/raven/1.0/api/testexec/{execution_key}/test"),
                )
                .json(&json!({ "add": tests }))
                .send_via(&self.gate)
                .await
                .reached("Jira")?;
            if r.status().is_success() {
                return Ok("xray");
            }
            if r.status() != reqwest::StatusCode::NOT_FOUND {
                json_of("Jira", r)
                    .await
                    .context("the tests were not added to the execution")?;
            }
            // links stand in for a missing Xray only
            if self.xray_here().await? {
                bail!("Xray has no test execution {execution_key} (404)");
            }
        }
        // no Xray: link the tests to the execution
        for t in tests {
            self.link(t, execution_key, link_type).await?;
        }
        Ok("links")
    }

    async fn execution_runs(&self, execution_key: &str) -> Result<Option<Vec<TestRun>>> {
        if let Some(x) = &self.xray {
            let id = self.issue_id(execution_key).await?;
            return Ok(Some(x.execution_runs(&id).await?));
        }
        // Xray Server / Data Center; Xray Cloud has a separate API
        if self.s.jira_deployment != JiraDeployment::Server {
            return Ok(None);
        }
        let path = format!("/rest/raven/1.0/api/testexec/{execution_key}/test");
        let Some(runs) = self.xray_pages(&path, "key").await? else {
            // no Xray in this Jira, or no such execution (the others may be fine)
            if self.xray_here().await? {
                bail!("Xray has no test execution {execution_key} (404)");
            }
            return Ok(None);
        };
        // asked once, for what the team's own results mean; Xray is there either way
        if self.xray_here().await.is_err() {
            self.xray_here.set(true);
        }
        Ok(Some(
            runs.iter()
                .map(|r| TestRun {
                    test: r["key"].as_str().unwrap_or_default().to_string(),
                    status: r["status"].as_str().unwrap_or("TODO").to_uppercase(),
                })
                .collect(),
        ))
    }

    async fn run_dates(&self, execution_key: &str) -> Result<Option<Vec<(String, String)>>> {
        if let Some(x) = &self.xray {
            let id = self.issue_id(execution_key).await?;
            return Ok(x.run_dates(&id).await.ok());
        }
        if self.s.jira_deployment != JiraDeployment::Server {
            return Ok(None);
        }
        // Xray Server / Data Center: the test runs with their start and finish times
        let path = format!("/rest/raven/1.0/testruns?testExecKey={execution_key}");
        let Some(runs) = self.xray_pages(&path, "testKey").await? else {
            return Ok(None);
        };
        let dated = |r: &Value| {
            let test = str_at(r, &["testKey"]);
            Some((test.to_string(), finished(r)?)).filter(|(t, _)| !t.is_empty())
        };
        Ok(Some(runs.iter().filter_map(dated).collect()))
    }

    async fn test_statuses(&self, tests: &[String]) -> Result<Option<HashMap<String, String>>> {
        self.read_test_statuses(tests).await
    }
    async fn runs_of_test(&self, test: &str) -> Result<Option<Vec<LastRun>>> {
        self.read_runs_of_test(test).await
    }
    async fn plan_executions(&self, plan: &str) -> Result<Option<Vec<String>>> {
        self.read_plan_executions(plan).await
    }

    async fn test_steps(&self, key: &str) -> Result<Vec<TestStep>> {
        if self.xray.is_some()
            || self.s.jira_deployment != JiraDeployment::Server
            || self.s.test_steps_mode == "description"
        {
            return Ok(vec![]);
        }
        let api = match self.s.test_steps_mode.as_str() {
            "xray" => Some("xray"),
            "zephyr" => Some("zephyr"),
            _ => self.find_steps_api(key).await?,
        };
        let v = match api {
            Some("xray") => {
                self.send(self.req(
                    reqwest::Method::GET,
                    &format!("/rest/raven/1.0/api/test/{key}/step"),
                ))
                .await?
            }
            Some("zephyr") => {
                let id = self.issue_id(key).await?;
                self.send(self.req(
                    reqwest::Method::GET,
                    &format!("/rest/zapi/latest/teststep/{id}"),
                ))
                .await?
            }
            _ => return Ok(vec![]),
        };
        Ok(parse_steps(&v))
    }

    async fn run_detail(&self, execution: &str, test: &str) -> Result<Option<RunDetail>> {
        if let Some(x) = &self.xray {
            let (e, t) = tokio::try_join!(self.issue_id(execution), self.issue_id(test))?;
            return Ok(Some(x.run_detail(&e, &t).await?));
        }
        if self.s.jira_deployment != JiraDeployment::Server || !self.xray_here().await? {
            return Ok(None);
        }
        Ok(Some(self.server_run(execution, test).await?))
    }

    async fn run_statuses(&self) -> Result<RunStatuses> {
        if let Some(x) = &self.xray {
            return x.run_statuses().await;
        }
        let list = |what: &'static str| async move {
            let path = format!("/rest/raven/1.0/api/settings/{what}");
            match self.send(self.req(reqwest::Method::GET, &path)).await {
                Ok(v) => result_names(&v),
                Err(e) => {
                    // an account without the right to read them: Xray's own two always exist
                    tracing::warn!("{what} not read: {e:#}");
                    None
                }
            }
        };
        let (run, step) = tokio::join!(list("teststatuses"), list("teststepstatuses"));
        let own = || vec!["PASS".to_string(), "FAIL".to_string()];
        Ok(RunStatuses {
            run: run.unwrap_or_else(own),
            step: step.unwrap_or_else(own),
            todo: "TODO".into(),
        })
    }

    async fn save_run(
        &self,
        execution: &str,
        test: &str,
        run: &RunDetail,
        result: &RunUpdate,
    ) -> Result<()> {
        if let Some(x) = &self.xray {
            return x.save_run(run, result).await;
        }
        self.send(
            self.req(
                reqwest::Method::PUT,
                &format!("/rest/raven/1.0/api/testrun/{}", run.id),
            )
            .json(&run_body(result)),
        )
        .await
        .with_context(|| format!("writing the result of {test} in {execution}"))?;
        Ok(())
    }

    async fn add_evidence(
        &self,
        _execution: &str,
        _test: &str,
        run: &RunDetail,
        file: &NewFile,
    ) -> Result<()> {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(&file.data);
        if let Some(x) = &self.xray {
            return x.add_evidence(&run.id, &file.name, &file.mime, &data).await;
        }
        self.send(
            self.req(
                reqwest::Method::PUT,
                &format!("/rest/raven/1.0/api/testrun/{}", run.id),
            )
            .timeout(UPLOAD_TIME)
            .json(&json!({"evidences": {"add": [
                {"filename": file.name, "contentType": file.mime, "data": data}
            ]}})),
        )
        .await?;
        Ok(())
    }

    async fn precondition_text(&self, test: &str) -> Result<Option<String>> {
        let Some((id, _)) = self.precondition_field().await? else {
            return Ok(None);
        };
        let v = self
            .send(
                self.req(reqwest::Method::GET, &format!("/rest/api/2/issue/{test}"))
                    .query(&[("fields", id.as_str())]),
            )
            .await?;
        Ok(Some(adf_to_text(&v["fields"][id.as_str()])))
    }

    async fn test_preconditions(&self, test: &str) -> Result<Vec<String>> {
        // a text field of the test, then Xray's Pre-Condition issues
        let mut out: Vec<String> = self.precondition_text(test).await?.into_iter().collect();
        if self.s.jira_deployment == JiraDeployment::Server && self.xray_here().await? {
            let path = format!("/rest/raven/1.0/api/test/{test}/preconditions");
            let resp = self
                .req(reqwest::Method::GET, &path)
                .send_via(&self.gate)
                .await
                .reached("Jira")?;
            // older Xray versions do not have this list
            if resp.status() != StatusCode::NOT_FOUND {
                let v = json_of("Jira", resp).await?;
                out.extend(v.as_array().into_iter().flatten().map(|p| {
                    let (key, text) = (str_at(p, &["key"]), str_at(p, &["condition"]).trim());
                    if text.is_empty() {
                        key.to_string()
                    } else {
                        format!("{key}: {text}")
                    }
                }));
            }
        }
        out.retain(|t| !t.trim().is_empty());
        Ok(out)
    }

    async fn attach(&self, key: &str, file: &NewFile) -> Result<()> {
        let part = reqwest::multipart::Part::bytes(file.data.clone())
            .file_name(file.name.clone())
            .mime_str(&file.mime)
            .or_else(|_| {
                reqwest::multipart::Part::bytes(file.data.clone())
                    .file_name(file.name.clone())
                    .mime_str("application/octet-stream")
            })?;
        let sent = self
            .req(
                reqwest::Method::POST,
                &format!("/rest/api/2/issue/{key}/attachments"),
            )
            // Jira refuses uploads without it (its protection against other web sites)
            .header("X-Atlassian-Token", "no-check")
            .timeout(UPLOAD_TIME)
            .multipart(reqwest::multipart::Form::new().part("file", part))
            .send_via(&self.gate)
            .await;
        match sent {
            Ok(r) if r.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                bail!("the file is larger than Jira allows")
            }
            Ok(r) if matches!(r.status(), StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => {
                bail!(
                    "Jira refused the file ({}): attachments are turned off, or your account may not add them to {key}",
                    r.status()
                )
            }
            Ok(r) => json_of("Jira", r).await.map(|_| ()),
            // the answer got lost: it may be there all the same
            Err(e) => {
                let there = self
                    .send(
                        self.req(reqwest::Method::GET, &format!("/rest/api/2/issue/{key}"))
                            .query(&[("fields", "attachment")]),
                    )
                    .await
                    .is_ok_and(|v| {
                        v["fields"]["attachment"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|a| {
                                a["filename"] == file.name.as_str()
                                    && a["size"].as_u64() == Some(file.data.len() as u64)
                            })
                    });
                if there {
                    return Ok(());
                }
                Err(e).context("the file did not reach Jira")
            }
        }
    }

    async fn attachment_limit(&self) -> Result<Option<u64>> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/attachment/meta"))
            .await?;
        Ok(if v["enabled"] == false {
            Some(0)
        } else {
            v["uploadLimit"].as_u64()
        })
    }

    async fn add_run_defect(&self, execution: &str, test: &str, defect: &str) -> Result<bool> {
        if self.xray.is_some() || self.s.jira_deployment != JiraDeployment::Server {
            return Ok(false);
        }
        let id = self.server_run(execution, test).await?.id;
        let path = format!("/rest/raven/1.0/api/testrun/{id}");
        let first = self
            .send(
                self.req(reqwest::Method::POST, &format!("{path}/defect"))
                    .json(&json!([defect])),
            )
            .await;
        if let Err(first) = first {
            self.send(
                self.req(reqwest::Method::PUT, &path)
                    .json(&json!({"defects": {"add": [defect]}})),
            )
            .await
            .map_err(|_| first)
            .context("adding the defect to the test run")?;
        }
        Ok(true)
    }

    async fn unlink(&self, a: &str, b: &str, link_type: &str) -> Result<()> {
        let v = self
            .send(
                self.req(reqwest::Method::GET, &format!("/rest/api/2/issue/{a}"))
                    .query(&[("fields", "issuelinks")]),
            )
            .await?;
        let id = v["fields"]["issuelinks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| {
                str_at(l, &["type", "name"]).eq_ignore_ascii_case(link_type)
                    && (str_at(l, &["inwardIssue", "key"]) == b
                        || str_at(l, &["outwardIssue", "key"]) == b)
            })
            .map(|l| str_at(l, &["id"]).to_string())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow::anyhow!("{a} has no \"{link_type}\" link to {b} any more"))?;
        self.send(self.req(
            reqwest::Method::DELETE,
            &format!("/rest/api/2/issueLink/{id}"),
        ))
        .await
        .with_context(|| format!("removing the link between {a} and {b} failed"))?;
        Ok(())
    }

    async fn sprints(&self, project: &str) -> Result<Vec<Sprint>> {
        let mut boards: Vec<(String, String)> = vec![];
        let mut start = 0;
        for _ in 0..BOARD_PAGES {
            let page = self
                .send(
                    self.req(reqwest::Method::GET, "/rest/agile/1.0/board")
                        .query(&[
                            ("projectKeyOrId", project),
                            ("maxResults", "50"),
                            ("startAt", &start.to_string()),
                        ]),
                )
                .await
                .context("reading the project's boards (Jira Software)")?;
            let got = page["values"].as_array().cloned().unwrap_or_default();
            start += got.len();
            // kanban boards have no sprints
            let scrum = got.iter().filter(|b| b["type"].as_str() != Some("kanban"));
            boards.extend(scrum.map(|b| (b["id"].to_string(), str_at(b, &["name"]).to_string())));
            if got.is_empty() || page["isLast"].as_bool().unwrap_or(true) {
                break;
            }
        }
        let many = boards.len();
        let read: Vec<Result<Vec<Sprint>>> = stream::iter(boards)
            .map(|(id, name)| async move { self.board_sprints(&id, &name).await })
            .buffered(crate::polite::MAX_PARALLEL)
            .collect()
            .await;
        let mut out: Vec<Sprint> = vec![];
        let mut failed = None;
        for r in read {
            match r {
                Ok(found) => {
                    for sp in found {
                        // a sprint may be on several boards
                        if !out.iter().any(|x| x.id == sp.id) {
                            out.push(sp);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("sprints of one of {many} boards not read: {e:#}");
                    failed = Some(e);
                }
            }
        }
        match failed {
            // without any sprint it would look as if there were none
            Some(e) if out.is_empty() => Err(e.context("reading the boards' sprints")),
            _ => Ok(out),
        }
    }

    async fn me(&self) -> Result<String> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/myself"))
            .await?;
        Ok(v["displayName"].as_str().unwrap_or_default().to_string())
    }

    async fn myself(&self) -> Result<Option<JiraUser>> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/myself"))
            .await?;
        let id = if self.s.jira_deployment == JiraDeployment::Cloud {
            str_at(&v, &["accountId"])
        } else {
            str_at(&v, &["name"])
        };
        Ok((!id.is_empty()).then(|| JiraUser {
            id: id.to_string(),
            name: str_at(&v, &["displayName"]).to_string(),
            email: str_at(&v, &["emailAddress"]).to_string(),
        }))
    }

    async fn transitions(&self, key: &str) -> Result<Vec<Transition>> {
        self.read_transitions(key).await
    }
    async fn edit_fields(&self, key: &str) -> Result<Vec<CreateField>> {
        let path = format!("/rest/api/2/issue/{key}/editmeta");
        let v = self.send(self.req(reqwest::Method::GET, &path)).await?;
        Ok(parse_create_fields(&v))
    }
    async fn enter_fields(&self, key: &str, fields: &serde_json::Map<String, Value>) -> Result<()> {
        let path = format!("/rest/api/2/issue/{key}");
        let put = self.req(reqwest::Method::PUT, &path);
        self.send(put.json(&json!({ "fields": fields }))).await?;
        Ok(())
    }
    async fn change_status(
        &self,
        key: &str,
        change: &Transition,
        fields: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        self.make_transition(key, &change.id, fields).await
    }
    async fn replace_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        self.rewrite_steps(key, steps).await
    }
    async fn comments(&self, keys: &[String]) -> Result<HashMap<String, Vec<IssueComment>>> {
        self.read_comments(keys).await
    }
    async fn steps_of(&self, keys: &[String]) -> Result<HashMap<String, Vec<TestStep>>> {
        self.read_many_steps(keys).await
    }
    async fn add_to_plan(&self, execution: &str, plan: &str) -> Result<()> {
        self.join_plan(execution, plan).await
    }
    async fn plan_tests(&self, plan: &str) -> Result<Option<Vec<String>>> {
        self.read_plan(plan).await
    }
    async fn add_tests_to_plan(&self, plan: &str, tests: &[String]) -> Result<()> {
        self.fill_plan(plan, tests).await
    }
    async fn token_ends(&self) -> Result<Option<String>> {
        self.read_token_end().await
    }
    async fn add_comment(&self, key: &str, body: &str) -> Result<()> {
        // REST v2 takes plain text (wiki markup) on Cloud and Server alike
        self.send(
            self.req(
                reqwest::Method::POST,
                &format!("/rest/api/2/issue/{key}/comment"),
            )
            .json(&json!({ "body": body })),
        )
        .await?;
        Ok(())
    }

    async fn set_field(&self, key: &str, change: &FieldChange) -> Result<()> {
        let put = |fields: Value| {
            self.req(reqwest::Method::PUT, &format!("/rest/api/2/issue/{key}"))
                .json(&json!({ "fields": fields }))
        };
        let names = |v: &[String]| v.iter().map(|n| json!({"name": n})).collect::<Vec<_>>();
        match change {
            FieldChange::Title(t) => self.send(put(json!({"summary": t}))).await?,
            FieldChange::Components(c) => self.send(put(json!({"components": names(c)}))).await?,
            FieldChange::Priority(p) => {
                let p = self.priority_name(None, p).await;
                self.send(put(json!({"priority": {"name": p}}))).await?
            }
            FieldChange::Labels(l) => self.send(put(json!({"labels": l}))).await?,
            FieldChange::AffectsVersions(v) => {
                self.send(put(json!({"versions": names(v)}))).await?
            }
            FieldChange::Severity(s) => {
                let id = self.id_on(key, self.severity_ids().await?).await?;
                if id.is_empty() {
                    anyhow::bail!("no severity field is set in Settings → NCRs and severity");
                }
                let forms = severity_forms(s, &self.field_type(&id).await);
                return self.edit_any(key, &id, &forms).await;
            }
        };
        Ok(())
    }

    async fn find_users(&self, query: &str) -> Result<Vec<JiraUser>> {
        let cloud = self.s.jira_deployment == JiraDeployment::Cloud;
        let param = if cloud { "query" } else { "username" };
        let v = self
            .send(
                self.req(reqwest::Method::GET, "/rest/api/2/user/search")
                    .query(&[(param, query), ("maxResults", "20")]),
            )
            .await
            .context("Jira user search failed")?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            // people only (no apps), and active accounts
            .filter(|u| {
                u["active"] != false && u["accountType"].as_str().is_none_or(|t| t == "atlassian")
            })
            .filter_map(|u| {
                let id = if cloud {
                    str_at(u, &["accountId"])
                } else {
                    str_at(u, &["name"])
                };
                (!id.is_empty()).then(|| JiraUser {
                    id: id.to_string(),
                    name: str_at(u, &["displayName"]).to_string(),
                    email: str_at(u, &["emailAddress"]).to_string(),
                })
            })
            .collect())
    }

    async fn create_epic(
        &self,
        project: &str,
        issue_type: &str,
        name: &str,
        description: &str,
    ) -> Result<String> {
        let mut more = vec![];
        // Data Center / Server: an epic must have an "Epic Name"
        if self.s.jira_deployment == JiraDeployment::Server {
            let id = self.field_id("Epic Name").await?;
            if !id.is_empty() {
                let short: String = name.chars().take(250).collect();
                more.push(Extra::new(&id, "epic name", vec![json!(short)]));
            }
        }
        let new = NewIssue {
            project: project.into(),
            issue_type: issue_type.into(),
            summary: name.into(),
            description: description.into(),
            ..Default::default()
        };
        let made = self.make(&new, more).await;
        let made = made.with_context(|| format!("creating the epic \"{name}\" failed"))?;
        Ok(made.key)
    }

    async fn set_epic(&self, key: &str, epic: &str) -> Result<()> {
        let epic_v = if epic.is_empty() {
            Value::Null
        } else {
            json!(epic)
        };
        let fields = match self.s.jira_deployment {
            JiraDeployment::Cloud if epic.is_empty() => json!({ "parent": null }),
            JiraDeployment::Cloud => json!({ "parent": { "key": epic } }),
            JiraDeployment::Server => {
                let id = self.field_id("Epic Link").await?;
                if id.is_empty() {
                    anyhow::bail!("this Jira has no \"Epic Link\" field");
                }
                json!({ id: epic_v })
            }
        };
        self.send(
            self.req(reqwest::Method::PUT, &format!("/rest/api/2/issue/{key}"))
                .json(&json!({ "fields": fields })),
        )
        .await
        .with_context(|| format!("putting {key} under epic {epic} failed"))?;
        Ok(())
    }

    async fn set_text(&self, key: &str, field: &str, text: &str) -> Result<()> {
        let id = self.id_on(key, self.field_ids(field).await?).await?;
        if id.is_empty() {
            anyhow::bail!("no field named \"{field}\"");
        }
        self.send(
            self.req(reqwest::Method::PUT, &format!("/rest/api/2/issue/{key}"))
                .json(&json!({ "fields": { id: text } })),
        )
        .await
        .with_context(|| format!("writing {field} of {key} failed"))?;
        Ok(())
    }

    async fn assign(&self, key: &str, user_id: &str, _name: &str) -> Result<()> {
        let id = (!user_id.is_empty()).then_some(user_id);
        let body = match self.s.jira_deployment {
            JiraDeployment::Cloud => json!({ "accountId": id }),
            JiraDeployment::Server => json!({ "name": id }),
        };
        self.send(
            self.req(
                reqwest::Method::PUT,
                &format!("/rest/api/2/issue/{key}/assignee"),
            )
            .json(&body),
        )
        .await
        .with_context(|| format!("assigning {key} failed"))?;
        Ok(())
    }
}

/// Issues per page of a Data Center / Server search: Jira sends at most its own maximum.
const SERVER_PAGE: usize = 250;

/// Where the pages after the first start, when the first held `size` issues of `total` and at
/// most `limit` are wanted.
fn later_pages(size: usize, total: usize, limit: usize) -> Vec<usize> {
    if size == 0 {
        return vec![];
    }
    (size..total.min(limit)).step_by(size).collect()
}

#[cfg(test)]
mod paging_tests {
    use super::{later_pages, run_day};

    #[test]
    fn the_day_of_a_run() {
        for (when, day) in [
            ("2026-09-21T22:40:00+03:00", Some("2026-09-21")),
            ("2026-09-21T22:40:00.000+0000", Some("2026-09-21")),
            ("21/Sep/26 10:40 AM", Some("2026-09-21")),
            ("21/Sep/2026", Some("2026-09-21")),
            ("21.09.2026 10:40", Some("2026-09-21")),
            ("21/09/2026", Some("2026-09-21")),
            ("5/Jan/26 9:05 AM", Some("2026-01-05")),
            ("yesterday", None),
            ("", None),
        ] {
            assert_eq!(run_day(when).as_deref(), day, "{when}");
        }
    }

    #[test]
    fn later_pages_follow_the_size_jira_sends() {
        assert_eq!(later_pages(250, 1000, 5000), vec![250, 500, 750]);
        // Jira's own maximum is smaller than asked
        assert_eq!(later_pages(100, 320, 5000), vec![100, 200, 300]);
        // no more than wanted
        assert_eq!(later_pages(250, 9000, 600), vec![250, 500]);
        assert!(later_pages(250, 250, 5000).is_empty());
        assert!(later_pages(0, 10, 5000).is_empty());
    }
}

#[cfg(test)]
mod key_search_tests {
    use super::*;

    #[test]
    fn issues_jira_does_not_know_are_found_in_its_message() {
        let (keys, order) = keys_of("key in (P-1, P-12, p-3) ORDER BY key").unwrap();
        assert_eq!(keys, ["P-1", "P-12", "p-3"]);
        assert_eq!(order, " ORDER BY key");
        assert!(keys_of("key in (P-1) AND status = Open").is_none());
        assert!(keys_of("project = P").is_none());
        let says = |status: StatusCode, m: &[&str]| {
            let text = json!({"errorMessages": m, "errors": {}}).to_string();
            let url = "https://jira.example.com/rest/api/2/search"
                .parse()
                .unwrap();
            let r = Refused::answer("Jira", &url, status, false, text);
            missing_keys(&anyhow::Error::from(r), &keys)
        };
        let bad = StatusCode::BAD_REQUEST;
        assert_eq!(
            says(
                bad,
                &["An issue with key 'P-1' does not exist for field 'key'."]
            ),
            ["P-1"]
        );
        assert_eq!(
            says(
                bad,
                &["'P-12' anahtarlı kayıt yok.", "'P-3' anahtarlı kayıt yok."]
            ),
            ["P-12", "p-3"]
        );
        // not about one issue, or not a refusal
        assert!(says(bad, &["Error in the JQL query 'key in (P-1, P-12)'."]).is_empty());
        assert!(says(StatusCode::UNAUTHORIZED, &["'P-1'"]).is_empty());
    }
}
