//! Jira REST client (Cloud and Server/Data Center, REST API v2).
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};

use crate::config::{JiraDeployment, Settings};
use crate::models::{Issue, JiraUser, Link, Project, Sprint, TestRun, TestStep, Version};
use crate::polite::{Gate, SendVia};

/// What the rest of the app needs from Jira. Implemented by [`JiraClient`] and the demo fake.
// create_test takes the issue's fields one by one, like create_issue
#[allow(clippy::too_many_arguments)]
#[async_trait]
pub trait JiraApi: Send + Sync {
    /// Forget what was read from Jira and kept for a while (see [`crate::jira_cache`]), so the
    /// next reads ask Jira again ("Read Jira again").
    fn forget(&self) {}
    async fn list_projects(&self) -> Result<Vec<Project>>;
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>>;
    async fn create_issue(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        description: &str,
        labels: &[String],
        priority: Option<&str>,
    ) -> Result<String>;
    /// Create a test case with fix versions. Returns its key and the fields Jira refused and that
    /// were left out (e.g. "fixVersions" when the version does not exist).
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
        let key = self
            .create_issue(project, issue_type, summary, description, labels, priority)
            .await?;
        let dropped = if fix_versions.is_empty() {
            vec![]
        } else {
            vec!["fixVersions".into()]
        };
        Ok((key, dropped))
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
    /// When each test of an execution was run: (test, day YYYY-MM-DD) for the runs that have a
    /// result. None: the test tool does not say.
    async fn run_dates(&self, _execution_key: &str) -> Result<Option<Vec<(String, String)>>> {
        Ok(None)
    }
    /// Add the bug `defect` to the run of `test` in `execution` (Xray Server / Data Center).
    /// false: the connection cannot.
    async fn add_run_defect(&self, _execution: &str, _test: &str, _defect: &str) -> Result<bool> {
        Ok(false)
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

    /// The project's versions (fix versions / releases), newest last as Jira lists them.
    async fn versions(&self, _project: &str) -> Result<Vec<Version>> {
        Ok(vec![])
    }

    /// The names of the issue link types (empty if unknown).
    async fn link_types(&self) -> Result<Vec<String>> {
        Ok(vec![])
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
    Components(Vec<String>),
    Priority(String),
    Severity(String),
    Labels(Vec<String>),
    /// Affects Version/s, by version name.
    AffectsVersions(Vec<String>),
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
        .find(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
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
        created: str_at(f, &["created"]).to_string(),
        updated: str_at(f, &["updated"]).to_string(),
        resolved: str_at(f, &["resolutiondate"]).to_string(),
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
    }
}

pub struct JiraClient {
    http: Client,
    s: Settings,
    /// All Jira fields as (id, name, type, custom type), fetched once to resolve field names.
    all_fields: tokio::sync::OnceCell<Vec<[String; 4]>>,
    /// Test sets are kept by Xray's REST API (true) or as issue links (false); decided once.
    xray_sets: tokio::sync::OnceCell<bool>,
    /// The test step API found in auto mode (None: none)
    steps_api: tokio::sync::OnceCell<Option<&'static str>>,
    /// Set once Xray's test execution API answered "not found": not asked again.
    no_xray_exec: std::sync::atomic::AtomicBool,
    /// Xray Cloud's API, on Jira Cloud with an Xray API key.
    xray: Option<crate::xray_cloud::XrayCloud>,
    /// Few requests at a time; waits and retries when Jira says it is busy (429 / 503).
    gate: Gate,
}

impl JiraClient {
    pub fn new(s: &Settings) -> Result<Self> {
        let http = Client::builder()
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
            xray_sets: Default::default(),
            steps_api: Default::default(),
            no_xray_exec: Default::default(),
            gate: Gate::default(),
        })
    }

    /// The severity field id: the setting itself (customfield_…), or the id of the field with
    /// that name. Empty when no severity field is set or found.
    async fn severity_id(&self) -> String {
        self.field_id(&self.s.severity_field).await
    }

    /// A field's id: `want` itself when it already is one (customfield_…, priority, …), else
    /// the id of the field with that name. Empty when nothing is set or found.
    async fn field_id(&self, want: &str) -> String {
        let want = want.trim();
        if want.is_empty()
            || want.starts_with("customfield_")
            || BASE_FIELDS.contains(&want)
            || want == "environment"
        {
            return want.to_string();
        }
        match self
            .field_list()
            .await
            .iter()
            .find(|[_, n, ..]| n.eq_ignore_ascii_case(want))
        {
            Some([id, ..]) => id.clone(),
            None => {
                tracing::warn!("field \"{want}\" not found in Jira");
                String::new()
            }
        }
    }

    /// Every field as [id, name, type, custom type], read once.
    async fn field_list(&self) -> &Vec<[String; 4]> {
        self.all_fields
            .get_or_init(|| async {
                let fields = self
                    .send(self.req(reqwest::Method::GET, "/rest/api/2/field"))
                    .await
                    .unwrap_or_default();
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
                    .collect()
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        description: &str,
        labels: &[String],
        priority: Option<&str>,
        fix_versions: &[String],
    ) -> Result<(String, Vec<String>)> {
        let summary: String = summary.chars().take(250).collect();
        let mut fields = json!({
            "project": {"key": project},
            "issuetype": {"name": issue_type},
            "summary": summary,
            "description": description,
            "labels": labels,
        });
        if let Some(p) = priority {
            fields["priority"] = json!({"name": p});
        }
        if !fix_versions.is_empty() {
            fields["fixVersions"] = json!(fix_versions
                .iter()
                .map(|v| json!({"name": v}))
                .collect::<Vec<_>>());
        }
        let post = |f: &Value| {
            self.req(reqwest::Method::POST, "/rest/api/2/issue")
                .json(&json!({"fields": f}))
        };
        let mut dropped = vec![];
        let mut resp = post(&fields).send_via(&self.gate).await?;
        if resp.status() == StatusCode::BAD_REQUEST {
            // Leave out the optional fields Jira refused (a priority the scheme lacks, a version
            // that does not exist or a field not on the create screen) and try once more.
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            let refused: Vec<String> = v["errors"]
                .as_object()
                .map(|e| e.keys().cloned().collect())
                .unwrap_or_default();
            let obj = fields.as_object_mut().unwrap();
            for f in ["priority", "fixVersions"] {
                let named = refused.iter().any(|r| r == f);
                // older behaviour: an unnamed refusal is blamed on the priority
                let guess = refused.is_empty() && f == "priority";
                if obj.contains_key(f) && (named || guess) {
                    obj.remove(f);
                    dropped.push(f.to_string());
                }
            }
            if dropped.is_empty() {
                anyhow::bail!("Creating issue failed (400 Bad Request): {v}");
            }
            tracing::warn!("creating issue: left out {} ({v})", dropped.join(", "));
            resp = post(&fields).send_via(&self.gate).await?;
        }
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            anyhow::bail!("Creating issue failed ({status}): {v}");
        }
        Ok((str_at(&v, &["key"]).to_string(), dropped))
    }

    /// Which test step API the server has: Xray (Server/DC) or Zephyr Squad, tried on `key`.
    async fn probe_steps_api(&self, key: &str) -> Option<&'static str> {
        let ok = |r: reqwest::Result<reqwest::Response>| matches!(r, Ok(resp) if resp.status().is_success());
        let found = if ok(self
            .req(
                reqwest::Method::GET,
                &format!("/rest/raven/1.0/api/test/{key}/step"),
            )
            .send_via(&self.gate)
            .await)
        {
            Some("xray")
        } else {
            match self.issue_id(key).await {
                Ok(id)
                    if ok(self
                        .req(
                            reqwest::Method::GET,
                            &format!("/rest/zapi/latest/teststep/{id}"),
                        )
                        .send_via(&self.gate)
                        .await) =>
                {
                    Some("zephyr")
                }
                _ => None,
            }
        };
        tracing::info!(
            "test steps: {}",
            found.unwrap_or("in the description (no Xray or Zephyr step API)")
        );
        found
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
    /// issue links. `probe`: a test set key to try the Xray API on, in auto mode.
    async fn uses_xray_sets(&self, probe: &str) -> bool {
        match self.s.test_set_mode.as_str() {
            "xray" => return true,
            "links" => return false,
            _ => {}
        }
        // Xray's REST API for test sets exists on Server / Data Center only
        if self.s.jira_deployment == JiraDeployment::Cloud {
            return false;
        }
        *self
            .xray_sets
            .get_or_init(|| async {
                let r = self
                    .req(
                        reqwest::Method::GET,
                        &format!("/rest/raven/1.0/api/testset/{probe}/test"),
                    )
                    .query(&[("limit", "1")])
                    .send_via(&self.gate)
                    .await;
                let ok = matches!(&r, Ok(resp) if resp.status().is_success());
                tracing::info!(
                    "test sets: {}",
                    if ok { "Xray REST API" } else { "issue links" }
                );
                ok
            })
            .await
    }

    /// The configured NCR detail fields as (label, id), leaving out those not found.
    async fn detail_fields(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for name in self
            .s
            .ncr_fields
            .iter()
            .chain(&self.s.ncr_verification_fields)
        {
            let id = self.field_id(name).await;
            if !id.is_empty() && !out.iter().any(|(_, i)| i == &id) {
                out.push((name.trim().to_string(), id));
            }
        }
        out
    }

    /// Ids of the planned end date fields this Jira has (see [`END_DATE_FIELDS`]).
    async fn end_date_fields(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for name in END_DATE_FIELDS {
            let id = self.field_id(name).await;
            if !id.is_empty() && !out.contains(&id) {
                out.push(id);
            }
        }
        out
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

    async fn send(&self, rb: RequestBuilder) -> Result<Value> {
        let resp = rb.send_via(&self.gate).await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!(
                "Jira returned {status}: {}",
                text.chars().take(500).collect::<String>()
            );
        }
        Ok(if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)?
        })
    }
}

/// The day of a run's time, from ISO 8601 or Xray Server's "21/Sep/20 10:40 AM".
pub fn run_day(when: &str) -> Option<String> {
    let w = when.trim();
    if let Some(d) = w
        .get(..10)
        .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
    {
        return Some(d.format("%Y-%m-%d").to_string());
    }
    let first = w.split_whitespace().next()?;
    ["%d/%b/%y", "%d/%b/%Y", "%d.%m.%Y", "%d/%m/%Y"]
        .iter()
        .find_map(|f| chrono::NaiveDate::parse_from_str(first, f).ok())
        .map(|d| d.format("%Y-%m-%d").to_string())
}

#[async_trait]
impl JiraApi for JiraClient {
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

    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        let severity = self.severity_id().await;
        let details = self.detail_fields().await;
        let mut fields: Vec<&str> = BASE_FIELDS.to_vec();
        if !self.s.acceptance_criteria_field.is_empty() {
            fields.push(&self.s.acceptance_criteria_field);
        }
        if !severity.is_empty() {
            fields.push(&severity);
        }
        fields.extend(details.iter().map(|(_, id)| id.as_str()));
        let ends = self.end_date_fields().await;
        fields.extend(ends.iter().map(String::as_str));
        // Server / DC keep the epic in the "Epic Link" field (Cloud: parent)
        let epic_link = match self.s.jira_deployment {
            JiraDeployment::Server => self.field_id("Epic Link").await,
            JiraDeployment::Cloud => String::new(),
        };
        if !epic_link.is_empty() {
            fields.push(&epic_link);
        }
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
                    let q = [
                        ("jql", jql.to_string()),
                        ("fields", fields.clone()),
                        ("startAt", start.to_string()),
                        ("maxResults", want.to_string()),
                    ];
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
            .iter()
            .map(|r| {
                let mut i =
                    parse_issue_full(r, &self.s.acceptance_criteria_field, &severity, &details);
                i.end_date = end_date_of(&r["fields"], &ends);
                if i.parent.is_empty() && !epic_link.is_empty() {
                    i.parent = str_at(&r["fields"], &[epic_link.as_str()]).to_string();
                }
                i
            })
            .collect())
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
        Ok(self
            .create(
                project,
                issue_type,
                summary,
                description,
                labels,
                priority,
                &[],
            )
            .await?
            .0)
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
        self.create(
            project,
            issue_type,
            summary,
            description,
            labels,
            priority,
            fix_versions,
        )
        .await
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
            _ => {
                *self
                    .steps_api
                    .get_or_init(|| self.probe_steps_api(key))
                    .await
            }
        };
        match api {
            Some("xray") => {
                for st in steps {
                    self.send(
                        self.req(
                            reqwest::Method::PUT,
                            &format!("/rest/raven/1.0/api/test/{key}/step"),
                        )
                        .json(&json!({"step": st.action, "data": st.data, "result": st.expected})),
                    )
                    .await
                    .context("adding Xray test steps")?;
                }
            }
            Some("zephyr") => {
                let id = self.issue_id(key).await?;
                for st in steps {
                    self.send(
                        self.req(
                            reqwest::Method::POST,
                            &format!("/rest/zapi/latest/teststep/{id}"),
                        )
                        .json(&json!({"step": st.action, "data": st.data, "result": st.expected})),
                    )
                    .await
                    .context("adding Zephyr test steps")?;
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
            self.field_id("Test Type").await,
            self.field_id("Cucumber Scenario").await,
        );
        if kind.is_empty() || scenario.is_empty() {
            return Ok(false);
        }
        let mut fields = json!({});
        fields[&kind] = json!({"value": "Cucumber"});
        fields[&scenario] = json!(steps);
        let cucumber_kind = self.field_id("Cucumber Test Type").await;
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
        let all = self.field_list().await;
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
            self.field_id("Conditions").await,
            self.field_id("Pre-Condition Type").await,
        );
        let summary: String = summary.chars().take(250).collect();
        let mut fields = json!({
            "project": {"key": project},
            "issuetype": {"name": issue_type},
            "summary": summary,
        });
        if cond.is_empty() {
            fields["description"] = json!(conditions);
        } else {
            fields[&cond] = json!(conditions);
        }
        let post = |f: &Value| {
            self.req(reqwest::Method::POST, "/rest/api/2/issue")
                .json(&json!({ "fields": f }))
        };
        let mut manual = fields.clone();
        if !kind.is_empty() {
            manual[&kind] = json!({"value": "Manual"});
        }
        let v = match self.send(post(&manual)).await {
            Ok(v) => v,
            // without the type, if Jira refused it
            Err(e) if !kind.is_empty() => {
                tracing::warn!("creating a Pre-Condition with its type failed: {e:#}");
                self.send(post(&fields)).await?
            }
            Err(e) => return Err(e),
        };
        let key = str_at(&v, &["key"]).to_string();
        if key.is_empty() {
            anyhow::bail!("Jira did not return the new Pre-Condition's key");
        }
        Ok(Some(key))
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
            .await;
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
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/priority"))
            .await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|c| str_at(c, &["name"]).to_string())
            .filter(|n| !n.is_empty())
            .collect())
    }

    async fn test_set_tests(&self, set_key: &str) -> Result<Option<Vec<String>>> {
        if let Some(x) = self.xray_cloud_sets() {
            let id = self.issue_id(set_key).await?;
            return Ok(Some(x.test_set_tests(&id).await?));
        }
        if !self.uses_xray_sets(set_key).await {
            return Ok(None);
        }
        let mut keys = Vec::new();
        for page in 1..=50 {
            let v = self
                .send(
                    self.req(
                        reqwest::Method::GET,
                        &format!("/rest/raven/1.0/api/testset/{set_key}/test"),
                    )
                    .query(&[("page", page.to_string()), ("limit", "200".to_string())]),
                )
                .await?;
            let got: Vec<String> = v
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| str_at(t, &["key"]).to_string())
                .filter(|k| !k.is_empty())
                .collect();
            let n = got.len();
            keys.extend(got);
            if n < 200 {
                break;
            }
        }
        Ok(Some(keys))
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
        if self.uses_xray_sets(set_key).await {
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
            for l in v["fields"]["issuelinks"].as_array().into_iter().flatten() {
                let other = l["inwardIssue"]["key"]
                    .as_str()
                    .or(l["outwardIssue"]["key"].as_str())
                    .unwrap_or_default();
                if remove.iter().any(|r| r == other) {
                    let id = str_at(l, &["id"]);
                    self.send(self.req(
                        reqwest::Method::DELETE,
                        &format!("/rest/api/2/issueLink/{id}"),
                    ))
                    .await?;
                }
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

    async fn link_types(&self) -> Result<Vec<String>> {
        let v = self
            .send(self.req(reqwest::Method::GET, "/rest/api/2/issueLinkType"))
            .await?;
        Ok(v["issueLinkTypes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| str_at(t, &["name"]).to_string())
            .filter(|n| !n.is_empty())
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
                .await?;
            if r.status().is_success() {
                return Ok("xray");
            }
            if r.status() != reqwest::StatusCode::NOT_FOUND {
                let status = r.status();
                let body = r.text().await.unwrap_or_default();
                bail!(
                    "Xray refused the tests ({status}): {}",
                    body.chars().take(300).collect::<String>()
                );
            }
        }
        // no Xray: link the tests to the execution
        for t in tests {
            self.link(t, execution_key, link_type).await?;
        }
        Ok("links")
    }

    async fn execution_runs(&self, execution_key: &str) -> Result<Option<Vec<TestRun>>> {
        use std::sync::atomic::Ordering;
        if let Some(x) = &self.xray {
            let id = self.issue_id(execution_key).await?;
            return Ok(Some(x.execution_runs(&id).await?));
        }
        // Xray Server / Data Center; Xray Cloud has a separate API
        if self.s.jira_deployment != JiraDeployment::Server
            || self.no_xray_exec.load(Ordering::Relaxed)
        {
            return Ok(None);
        }
        let resp = self
            .req(
                reqwest::Method::GET,
                &format!("/rest/raven/1.0/api/testexec/{execution_key}/test"),
            )
            .send_via(&self.gate)
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            self.no_xray_exec.store(true, Ordering::Relaxed);
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Ok(None);
        }
        let v: Value = resp.json().await.unwrap_or_default();
        Ok(v.as_array().map(|runs| {
            runs.iter()
                .map(|r| TestRun {
                    test: r["key"].as_str().unwrap_or_default().to_string(),
                    status: r["status"].as_str().unwrap_or("TODO").to_uppercase(),
                })
                .collect()
        }))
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
        let mut out = vec![];
        for page in 1..=25 {
            let resp = self
                .req(
                    reqwest::Method::GET,
                    &format!("/rest/raven/1.0/testruns?testExecKey={execution_key}&page={page}&limit=200"),
                )
                .send_via(&self.gate)
                .await?;
            if !resp.status().is_success() {
                return Ok(None);
            }
            let v: Value = resp.json().await.unwrap_or_default();
            let Some(runs) = v.as_array() else {
                return Ok(None);
            };
            for r in runs {
                let test = str_at(r, &["testKey"]);
                let when = ["finishedOnIso", "finishedOn", "executedOn"]
                    .iter()
                    .map(|f| str_at(r, &[f]))
                    .find(|s| !s.is_empty())
                    .unwrap_or_default();
                if let (false, Some(day)) = (test.is_empty(), run_day(when)) {
                    out.push((test.to_string(), day));
                }
            }
            if runs.len() < 200 {
                break;
            }
        }
        Ok(Some(out))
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
            _ => {
                *self
                    .steps_api
                    .get_or_init(|| self.probe_steps_api(key))
                    .await
            }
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

    async fn add_run_defect(&self, execution: &str, test: &str, defect: &str) -> Result<bool> {
        if self.xray.is_some() || self.s.jira_deployment != JiraDeployment::Server {
            return Ok(false);
        }
        let run = self
            .send(
                self.req(reqwest::Method::GET, "/rest/raven/1.0/api/testrun")
                    .query(&[("testExecIssueKey", execution), ("testIssueKey", test)]),
            )
            .await
            .context("finding the test run in Xray")?;
        let id = match &run["id"] {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => anyhow::bail!("Xray returned no test run for {test} in {execution}"),
        };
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
        let boards = self
            .send(
                self.req(reqwest::Method::GET, "/rest/agile/1.0/board")
                    .query(&[("projectKeyOrId", project), ("maxResults", "50")]),
            )
            .await
            .context("reading the project's boards (Jira Software)")?;
        let mut out: Vec<Sprint> = vec![];
        for b in boards["values"].as_array().into_iter().flatten() {
            // kanban boards have no sprints
            if b["type"].as_str() == Some("kanban") {
                continue;
            }
            let (id, name) = (b["id"].to_string(), str_at(b, &["name"]).to_string());
            let mut closed: Vec<Sprint> = vec![];
            for state in ["active,future", "closed"] {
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
                    let Ok(page) = page else { break };
                    let vals = page["values"].as_array().cloned().unwrap_or_default();
                    for v in &vals {
                        let sp = parse_sprint(v, &name);
                        if out.iter().chain(&closed).any(|x| x.id == sp.id) {
                            continue;
                        }
                        if sp.state == "closed" {
                            closed.push(sp);
                        } else {
                            out.push(sp);
                        }
                    }
                    start += vals.len();
                    if vals.is_empty() || page["isLast"].as_bool().unwrap_or(true) {
                        break;
                    }
                }
            }
            let skip = closed.len().saturating_sub(3);
            out.extend(closed.into_iter().skip(skip));
        }
        Ok(out)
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
            FieldChange::Components(c) => self.send(put(json!({"components": names(c)}))).await?,
            FieldChange::Priority(p) => self.send(put(json!({"priority": {"name": p}}))).await?,
            FieldChange::Labels(l) => self.send(put(json!({"labels": l}))).await?,
            FieldChange::AffectsVersions(v) => {
                self.send(put(json!({"versions": names(v)}))).await?
            }
            FieldChange::Severity(s) => {
                let id = self.severity_id().await;
                if id.is_empty() {
                    anyhow::bail!("no severity field is set in Settings → Jira");
                }
                // a select list takes {"value": …}; a text field takes the plain value
                match self.send(put(json!({ id.as_str(): {"value": s} }))).await {
                    Ok(v) => v,
                    Err(first) => self
                        .send(put(json!({ id.as_str(): s })))
                        .await
                        .map_err(|_| first)?,
                }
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
        let mut fields = json!({
            "project": {"key": project},
            "issuetype": {"name": issue_type},
            "summary": name.chars().take(250).collect::<String>(),
            "description": description,
        });
        // Data Center / Server: an epic must have an "Epic Name"
        if self.s.jira_deployment == JiraDeployment::Server {
            let id = self.field_id("Epic Name").await;
            if !id.is_empty() {
                fields[id] = json!(name.chars().take(250).collect::<String>());
            }
        }
        let v = self
            .send(
                self.req(reqwest::Method::POST, "/rest/api/2/issue")
                    .json(&json!({ "fields": fields })),
            )
            .await
            .with_context(|| format!("creating the epic \"{name}\" failed"))?;
        Ok(str_at(&v, &["key"]).to_string())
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
                let id = self.field_id("Epic Link").await;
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
        let id = self.field_id(field).await;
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
    use super::later_pages;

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
