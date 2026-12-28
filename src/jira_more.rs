//! What the app does with issues that exist already: change their status, rewrite a test's steps,
//! put a test execution into a test plan; and what it reads on the side: comments, and the day on
//! which the access token ends.
use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{
    adf_to_text, json_of, parse_create_fields, parse_steps, person, str_at, CreateField, JiraClient,
};
use crate::config::JiraDeployment;
use crate::models::{IssueComment, TestStep};
use crate::polite::SendVia;
use crate::release::LastRun;
use crate::trouble::Reached;

/// The field of a test execution that names its test plans.
pub const TEST_PLAN: &str = "Test Plan";

/// A change of status that an issue can make now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub id: String,
    /// The button in Jira: "Close Issue".
    pub name: String,
    /// The status after it.
    pub to: String,
    /// That status counts as done.
    pub done: bool,
    /// The fields Jira requires for it (a resolution, say).
    #[serde(skip)]
    pub required: Vec<CreateField>,
    /// The other fields on its screen. A rule of the workflow may ask for them all the same: Jira
    /// says so only when the change is made without them.
    #[serde(skip)]
    pub optional: Vec<CreateField>,
}

/// On the screen of a change of status, but nothing to fill in here.
const NOT_ENTERED: &[&str] = &[
    "attachment",
    "issuelinks",
    "worklog",
    "timetracking",
    "project",
    "issuetype",
    "summary",
    "description",
];

/// The changes of status in Jira's answer.
pub fn parse_transitions(v: &Value) -> Vec<Transition> {
    let of = |t: &Value| {
        let (required, optional) = parse_create_fields(t).into_iter().partition(|f| f.required);
        let mut optional: Vec<CreateField> = optional;
        optional.retain(|f| !NOT_ENTERED.contains(&f.id.as_str()) && !f.name.is_empty());
        Transition {
            id: str_at(t, &["id"]).to_string(),
            name: str_at(t, &["name"]).to_string(),
            to: str_at(t, &["to", "name"]).to_string(),
            done: str_at(t, &["to", "statusCategory", "key"]) == "done",
            required,
            optional,
        }
    };
    let all = v["transitions"].as_array().into_iter().flatten().map(of);
    all.filter(|t| !t.id.is_empty()).collect()
}

/// One write of [`step_changes`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StepChange {
    /// The step at the first place gets the text of the new step at the second.
    Change(usize, usize),
    /// The new step at this place is added at the end.
    Add(usize),
    /// The step at this place is taken out.
    Remove(usize),
}

/// The fewest writes that turn `old` into `new`. Steps keep their place and what hangs on them
/// (attachments): only steps too many are taken out, only missing ones added at the end.
pub fn step_changes(old: &[TestStep], new: &[TestStep]) -> Vec<StepChange> {
    let (n, m) = (old.len(), new.len());
    let mut out = vec![];
    if m >= n {
        let changed = (0..n).filter(|&i| old[i] != new[i]);
        out.extend(changed.map(|i| StepChange::Change(i, i)));
        out.extend((n..m).map(StepChange::Add));
        return out;
    }
    // which ones to take out, so that the fewest others change: cost[i][j] for the first i old
    // steps becoming the first j new ones
    let mut cost = vec![vec![usize::MAX / 2; m + 1]; n + 1];
    for (i, row) in cost.iter_mut().enumerate() {
        row[0] = i;
    }
    let differs = |i: usize, j: usize| usize::from(old[i - 1] != new[j - 1]);
    for i in 1..=n {
        for j in 1..=m.min(i) {
            cost[i][j] = (cost[i - 1][j] + 1).min(cost[i - 1][j - 1] + differs(i, j));
        }
    }
    let (mut i, mut j) = (n, m);
    let mut removed = vec![];
    while i > 0 {
        if j > 0 && cost[i][j] == cost[i - 1][j - 1] + differs(i, j) {
            if differs(i, j) == 1 {
                out.push(StepChange::Change(i - 1, j - 1));
            }
            j -= 1;
        } else {
            removed.push(StepChange::Remove(i - 1));
        }
        i -= 1;
    }
    out.reverse();
    out.extend(removed);
    out
}

/// The day a token ends, in one entry of Jira's list of tokens. Its name in the answer is not
/// documented the same everywhere.
fn ends(token: &Value) -> Option<String> {
    let names = [
        "expiringAt",
        "expiresAt",
        "expirationDate",
        "expiryDate",
        "expires",
    ];
    names.iter().find_map(|n| moment(&token[*n]))
}

/// A time as text, or in milliseconds.
fn moment(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => crate::dates::time(s).map(|t| t.to_string()),
        Value::Number(n) => {
            let at = jiff::Timestamp::from_millisecond(n.as_i64()?).ok()?;
            Some(at.to_string())
        }
        _ => None,
    }
}

/// When the token in use ends: that of the only one, else of the one used last. None: Jira does
/// not say, or not which one it is.
pub fn token_end(list: &Value) -> Option<String> {
    let all = list.as_array().or_else(|| list["tokens"].as_array())?;
    if let [one] = all.as_slice() {
        return ends(one);
    }
    let used = |t: &Value| {
        ["lastAccessed", "lastAccessedAt", "lastUsed", "lastUsedAt"]
            .iter()
            .find_map(|n| moment(&t[*n]))
    };
    let last = all.iter().filter_map(|t| Some((used(t)?, t)));
    ends(last.max_by(|a, b| a.0.cmp(&b.0))?.1)
}

impl JiraClient {
    pub(super) async fn read_transitions(&self, key: &str) -> Result<Vec<Transition>> {
        let get = self
            .req(Method::GET, &format!("/rest/api/2/issue/{key}/transitions"))
            .query(&[("expand", "transitions.fields")]);
        Ok(parse_transitions(&self.send(get).await?))
    }

    pub(super) async fn make_transition(
        &self,
        key: &str,
        id: &str,
        fields: &Map<String, Value>,
    ) -> Result<()> {
        let mut body = json!({"transition": {"id": id}});
        let mut fields = fields.clone();
        // a comment is added, not set
        if let Some(text) = fields.remove("comment") {
            body["update"] = json!({"comment": [{"add": {"body": text}}]});
        }
        if !fields.is_empty() {
            body["fields"] = json!(fields);
        }
        let path = format!("/rest/api/2/issue/{key}/transitions");
        self.send(self.req(Method::POST, &path).json(&body)).await?;
        Ok(())
    }

    /// The comments of issues, the oldest first.
    pub(super) async fn read_comments(
        &self,
        keys: &[String],
    ) -> Result<HashMap<String, Vec<IssueComment>>> {
        let path = match self.s.jira_deployment {
            JiraDeployment::Cloud => "/rest/api/2/search/jql",
            JiraDeployment::Server => "/rest/api/2/search",
        };
        let read = |some: Vec<String>| async move {
            let q = [
                ("jql", format!("key in ({})", some.join(", "))),
                ("fields", "comment".to_string()),
                ("maxResults", some.len().to_string()),
            ];
            let v = self.send(self.req(Method::GET, path).query(&q)).await?;
            anyhow::Ok(v["issues"].as_array().cloned().unwrap_or_default())
        };
        use futures::stream::{self, StreamExt};
        let chunks: Vec<Vec<String>> = keys.chunks(50).map(<[String]>::to_vec).collect();
        let pages: Vec<Result<Vec<Value>>> = stream::iter(chunks)
            .map(read)
            .buffered(crate::polite::MAX_PARALLEL)
            .collect()
            .await;
        let mut out = HashMap::new();
        for page in pages {
            for i in page.context("reading comments")? {
                let list = i["fields"]["comment"]["comments"].as_array();
                let all = list.into_iter().flatten().map(comment).collect();
                out.insert(str_at(&i, &["key"]).to_string(), all);
            }
        }
        Ok(out)
    }

    /// Turn the steps a test has in Xray or Zephyr into `new`. None: neither keeps its steps.
    pub(super) async fn rewrite_steps(
        &self,
        key: &str,
        new: &[TestStep],
    ) -> Result<Option<&'static str>> {
        if self.xray.is_some() || self.s.jira_deployment != JiraDeployment::Server {
            return Ok(None);
        }
        let (api, path, change) = match self.s.test_steps_mode.as_str() {
            "description" => return Ok(None),
            "xray" => (
                "xray",
                format!("/rest/raven/1.0/api/test/{key}/step"),
                Method::POST,
            ),
            mode => {
                let known = match mode {
                    "zephyr" => Some("zephyr"),
                    _ => self.find_steps_api(key).await?,
                };
                match known {
                    Some("xray") => (
                        "xray",
                        format!("/rest/raven/1.0/api/test/{key}/step"),
                        Method::POST,
                    ),
                    Some(_) => {
                        let id = self.issue_id(key).await?;
                        (
                            "zephyr",
                            format!("/rest/zapi/latest/teststep/{id}"),
                            Method::PUT,
                        )
                    }
                    None => return Ok(None),
                }
            }
        };
        let add = match api {
            "xray" => Method::PUT,
            _ => Method::POST,
        };
        let there = self.steps_with_ids(&path).await?;
        if there.is_empty() {
            return Ok(None);
        }
        // a step the app cannot read, such as one that runs another test, must not get lost
        let unread = |s: &TestStep| {
            [&s.action, &s.data, &s.expected]
                .iter()
                .all(|t| t.is_empty())
        };
        if there.iter().any(|(_, s)| unread(s)) {
            bail!("the steps of {key} cannot be written by the app. Change them in Jira");
        }
        let old: Vec<TestStep> = there.iter().map(|(_, s)| s.clone()).collect();
        let writes = step_changes(&old, new);
        let body = |s: &TestStep| json!({"step": s.action, "data": s.data, "result": s.expected});
        for (n, w) in writes.iter().enumerate() {
            let at = |i: usize| format!("{path}/{}", there[i].0);
            let write = match *w {
                StepChange::Change(i, j) => {
                    let mut b = body(&new[j]);
                    if api == "zephyr" {
                        b["id"] = json!(there[i].0);
                    }
                    self.req(change.clone(), &at(i)).json(&b)
                }
                StepChange::Add(j) => self.req(add.clone(), &path).json(&body(&new[j])),
                StepChange::Remove(i) => self.req(Method::DELETE, &at(i)),
            };
            if let Err(e) = self.send(write).await {
                return Err(match n {
                    0 => e.context(format!("the steps of {key} were not changed")),
                    _ => e.context(format!(
                        "only {n} of {} changes to the steps of {key} were written: check them in Jira",
                        writes.len()
                    )),
                });
            }
        }
        Ok(Some(api))
    }

    /// The steps at their address, with their ids.
    async fn steps_with_ids(&self, path: &str) -> Result<Vec<(String, TestStep)>> {
        let v = self.send(self.req(Method::GET, path)).await?;
        let list = v["stepBeanCollection"].as_array().or(v.as_array());
        let one = |s: &Value| {
            let id = match &s["id"] {
                Value::String(t) => t.clone(),
                n => n.to_string(),
            };
            let step = parse_steps(&json!([s])).pop().unwrap_or(TestStep {
                action: String::new(),
                data: String::new(),
                expected: String::new(),
            });
            (id, step)
        };
        Ok(list.into_iter().flatten().map(one).collect())
    }

    /// Put a test execution into a test plan.
    pub(super) async fn join_plan(&self, execution: &str, plan: &str) -> Result<()> {
        if let Some(x) = &self.xray {
            let ids = self
                .issue_ids(&[execution.to_string(), plan.to_string()])
                .await?;
            return x.add_execution_to_plan(&ids[plan], &ids[execution]).await;
        }
        let id = self.field_id(TEST_PLAN).await?;
        if id.is_empty() {
            bail!("Jira has no field \"{TEST_PLAN}\"");
        }
        let path = format!("/rest/api/2/issue/{execution}");
        let whole = format!("\"{plan}\"");
        let has = async || {
            let get = self.req(Method::GET, &path).query(&[("fields", &id)]);
            let v = self.send(get).await?;
            anyhow::Ok(v["fields"][&id].to_string().contains(&whole))
        };
        self.edit_any(execution, &id, &[json!([plan]), json!(plan)])
            .await?;
        if !has().await? {
            bail!("Jira does not show {plan} on {execution} after the change");
        }
        Ok(())
    }

    /// The tests of a test plan. None: this Jira has no Xray to ask.
    pub(super) async fn read_plan(&self, plan: &str) -> Result<Option<Vec<String>>> {
        if self.xray.is_some() || self.s.jira_deployment != JiraDeployment::Server {
            return Ok(None);
        }
        let mut keys: Vec<String> = vec![];
        for page in 1..=100 {
            let page = page.to_string();
            let r = self
                .req(
                    Method::GET,
                    &format!("/rest/raven/1.0/api/testplan/{plan}/test"),
                )
                .query(&[("limit", "200"), ("page", page.as_str())])
                .send_via(&self.gate)
                .await
                .reached("Jira")?;
            if r.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let v = json_of("Jira", r).await?;
            let found = v.as_array().into_iter().flatten();
            let before = keys.len();
            for k in found.map(|t| str_at(t, &["key"]).to_string()) {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
            // a page without anything new: the last one, or a server that ignores pages
            if keys.len() < before + 200 {
                break;
            }
        }
        Ok(Some(keys))
    }

    /// This Jira has an Xray of its own.
    async fn own_xray(&self) -> Result<bool> {
        let server = self.xray.is_none() && self.s.jira_deployment == JiraDeployment::Server;
        Ok(server && self.xray_here().await?)
    }

    /// Xray's list at `path`. None: this Jira has no Xray of its own, or not this list.
    async fn xray_list(&self, path: &str) -> Result<Option<Vec<Value>>> {
        if !self.own_xray().await? {
            return Ok(None);
        }
        let r = self
            .req(Method::GET, path)
            .send_via(&self.gate)
            .await
            .reached("Jira")?;
        if r.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let v = json_of("Jira", r).await.context("reading from Xray")?;
        Ok(v.as_array().cloned())
    }

    /// See [`crate::jira::JiraApi::test_statuses`].
    pub(super) async fn read_test_statuses(
        &self,
        tests: &[String],
    ) -> Result<Option<HashMap<String, String>>> {
        let path = format!("/rest/raven/1.0/api/test?keys={}", tests.join(";"));
        let list = self.xray_list(&path).await?;
        let of = |t: &Value| {
            let status = str_at(t, &["status"]).to_uppercase();
            Some((str_at(t, &["key"]).to_string(), status))
                .filter(|(k, s)| !(k.is_empty() || s.is_empty()))
        };
        Ok(list.map(|l| l.iter().filter_map(of).collect()))
    }

    /// See [`crate::jira::JiraApi::runs_of_test`].
    pub(super) async fn read_runs_of_test(&self, test: &str) -> Result<Option<Vec<LastRun>>> {
        let path = format!("/rest/raven/1.0/api/test/{test}/testruns");
        let list = self.xray_list(&path).await?;
        let of = |r: &Value| {
            let names = ["testExecKey", "testExecIssueKey", "testExecutionKey"];
            LastRun {
                status: str_at(r, &["status"]).to_uppercase(),
                execution: names
                    .iter()
                    .map(|f| str_at(r, &[f]))
                    .find(|k| !k.is_empty())
                    .unwrap_or_default()
                    .to_string(),
                day: crate::jira::finished(r).unwrap_or_default(),
            }
        };
        Ok(list.map(|l| l.iter().map(of).collect()))
    }

    /// See [`crate::jira::JiraApi::plan_executions`].
    pub(super) async fn read_plan_executions(&self, plan: &str) -> Result<Option<Vec<String>>> {
        if !self.own_xray().await? {
            return Ok(None);
        }
        let path = format!("/rest/raven/1.0/api/testplan/{plan}/testexecution");
        let list = self.xray_pages(&path, "key").await?;
        let key = |e: &Value| str_at(e, &["key"]).to_string();
        Ok(list.map(|l| l.iter().map(key).filter(|k| !k.is_empty()).collect()))
    }

    pub(super) async fn fill_plan(&self, plan: &str, tests: &[String]) -> Result<()> {
        let path = format!("/rest/raven/1.0/api/testplan/{plan}/test");
        let post = self.req(Method::POST, &path).json(&json!({ "add": tests }));
        self.send(post).await?;
        Ok(())
    }

    /// When the access token in use ends, where Jira says so (Data Center 8.14 and later).
    pub(super) async fn read_token_end(&self) -> Result<Option<String>> {
        if self.s.jira_deployment != JiraDeployment::Server {
            return Ok(None);
        }
        let r = self
            .req(Method::GET, "/rest/pat/latest/tokens")
            .send_via(&self.gate)
            .await
            .reached("Jira")?;
        if !r.status().is_success() {
            return Ok(None);
        }
        let v: Value = r.json().await.unwrap_or_default();
        Ok(token_end(&v))
    }
}

/// One comment as Jira sends it.
pub(super) fn comment(c: &Value) -> IssueComment {
    let (by, by_id) = person(&c["author"]);
    IssueComment {
        at: str_at(c, &["created"]).to_string(),
        by,
        by_id,
        text: adf_to_text(&c["body"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(all: &[&str]) -> Vec<TestStep> {
        let one = |a: &&str| TestStep {
            action: a.to_string(),
            data: String::new(),
            expected: "ok".into(),
        };
        all.iter().map(one).collect()
    }

    #[test]
    fn the_fewest_step_writes() {
        use StepChange::*;
        let of = |a: &[&str], b: &[&str]| step_changes(&steps(a), &steps(b));
        assert_eq!(of(&["a", "b"], &["a", "b"]), []);
        assert_eq!(of(&["a", "b"], &["a", "x", "c"]), [Change(1, 1), Add(2)]);
        // the step taken out is the one that is gone, not the last one
        assert_eq!(of(&["a", "b", "c", "d"], &["a", "c", "d"]), [Remove(1)]);
        assert_eq!(
            of(&["a", "b", "c", "d"], &["a", "d2"]),
            [Change(3, 1), Remove(2), Remove(1)]
        );
        assert_eq!(of(&["a", "b"], &[]), [Remove(1), Remove(0)]);
    }

    #[test]
    fn the_end_of_the_token_in_use() {
        let end = "2027-01-04T09:00:00Z";
        assert_eq!(
            token_end(
                &json!([{"id": 1, "name": "app", "expiringAt": "2027-01-04T12:00:00.000+0300"}])
            ),
            Some(end.into())
        );
        // several: the one used last
        let list = json!([
            {"name": "old", "expiringAt": "2026-12-24T09:00:00Z", "lastAccessed": "2026-11-01T08:00:00Z"},
            {"name": "app", "expiringAt": end, "lastAccessed": "2026-12-22T08:00:00Z"},
        ]);
        assert_eq!(token_end(&list), Some(end.into()));
        // not said which one, never ends, or no list at all
        assert_eq!(
            token_end(&json!([{"expiringAt": end}, {"expiringAt": end}])),
            None
        );
        assert_eq!(token_end(&json!([{"name": "app"}])), None);
        assert_eq!(token_end(&json!({"message": "no"})), None);
    }
}
