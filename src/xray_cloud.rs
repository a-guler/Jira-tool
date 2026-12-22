//! Xray Cloud: test steps, test set members, run results and test executions on Jira Cloud.
//!
//! Xray Cloud keeps these outside Jira, behind its own GraphQL API, which takes an API key
//! (client id and secret, created in Xray's global settings → API Keys). Issues are named by
//! their Jira issue id, not their key.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use reqwest::Client;
use serde_json::{json, Value};

use crate::models::{RunDetail, RunStatuses, RunStep, RunUpdate, TestRun, TestStep};

pub struct XrayCloud {
    http: Client,
    base: String,
    id: String,
    secret: String,
    /// The bearer token and when it was fetched (Xray's tokens last 24 hours).
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
    /// Few requests at a time; waits and retries when Xray says it is busy (429 / 503).
    gate: crate::polite::Gate,
}

const PAGE: usize = 100;

impl XrayCloud {
    pub fn new(http: Client, base: &str, id: &str, secret: &str) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            id: id.to_string(),
            secret: secret.to_string(),
            token: Default::default(),
            gate: Default::default(),
        }
    }

    async fn token(&self) -> Result<String> {
        let mut t = self.token.lock().await;
        if let Some((tok, at)) = t.as_ref() {
            if at.elapsed() < Duration::from_secs(20 * 3600) {
                return Ok(tok.clone());
            }
        }
        let ask = self
            .http
            .post(format!("{}/api/v2/authenticate", self.base))
            .json(&json!({"client_id": self.id, "client_secret": self.secret}));
        let r = self
            .gate
            .read(ask)
            .await
            .context("could not reach Xray Cloud")?;
        if !r.status().is_success() {
            bail!(
                "Xray Cloud refused the API key ({}): check the client id and secret in Settings → Jira",
                r.status()
            );
        }
        // the token comes back as a JSON string
        let tok: Value = r.json().await.context("Xray Cloud's answer was not JSON")?;
        let tok = tok.as_str().unwrap_or_default().to_string();
        if tok.is_empty() {
            bail!("Xray Cloud sent no token");
        }
        *t = Some((tok.clone(), Instant::now()));
        Ok(tok)
    }

    /// Run a GraphQL query or mutation; errors in the answer become an error.
    pub async fn gql(&self, query: &str, variables: Value) -> Result<Value> {
        let tok = self.token().await?;
        let ask = self
            .http
            .post(format!("{}/api/v2/graphql", self.base))
            .bearer_auth(tok)
            .json(&json!({"query": query, "variables": variables}));
        // a mutation is not sent again when it may have been done
        let sent = match query.trim_start().starts_with("mutation") {
            true => self.gate.send(ask).await,
            false => self.gate.read(ask).await,
        };
        let r = sent.context("could not reach Xray Cloud")?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or_default();
        if !status.is_success() {
            bail!("Xray Cloud answered {status}: {}", first_error(&v));
        }
        if v["errors"].as_array().is_some_and(|e| !e.is_empty()) {
            bail!("Xray Cloud: {}", first_error(&v));
        }
        Ok(v["data"].clone())
    }

    /// Each test's status in a test execution.
    pub async fn execution_runs(&self, execution_id: &str) -> Result<Vec<TestRun>> {
        let q = "query($id: String, $start: Int) { getTestExecution(issueId: $id) { \
                 testRuns(limit: 100, start: $start) { total results { status { name } test { jira(fields: [\"key\"]) } } } } }";
        let mut runs = vec![];
        for page in 0..50 {
            let d = self
                .gql(q, json!({"id": execution_id, "start": page * PAGE}))
                .await?;
            let tr = &d["getTestExecution"]["testRuns"];
            let got: Vec<TestRun> = tr["results"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| TestRun {
                    test: r["test"]["jira"]["key"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    status: r["status"]["name"]
                        .as_str()
                        .unwrap_or("TODO")
                        .to_uppercase(),
                })
                .filter(|r| !r.test.is_empty())
                .collect();
            let n = got.len();
            runs.extend(got);
            if n < PAGE || runs.len() as u64 >= tr["total"].as_u64().unwrap_or(0) {
                break;
            }
        }
        Ok(runs)
    }

    /// The steps of tests by their keys; a Gherkin scenario or another definition is one step.
    pub async fn steps_of(&self, keys: &[String]) -> Result<HashMap<String, Vec<TestStep>>> {
        let q = "query($jql: String) { getTests(jql: $jql, limit: 100) { results { \
                 jira(fields: [\"key\"]) gherkin unstructured steps { action data result } } } }";
        let mut out = HashMap::new();
        for chunk in keys.chunks(PAGE) {
            let jql = format!("key in ({})", chunk.join(", "));
            let d = self.gql(q, json!({ "jql": jql })).await?;
            for t in d["getTests"]["results"].as_array().into_iter().flatten() {
                let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_string();
                let step = |s: &Value| TestStep {
                    action: text(&s["action"]),
                    data: text(&s["data"]),
                    expected: text(&s["result"]),
                };
                let mut steps: Vec<TestStep> = t["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(step)
                    .collect();
                if steps.is_empty() {
                    let whole = [&t["gherkin"], &t["unstructured"]].map(text);
                    let whole = whole.into_iter().find(|w| !w.is_empty());
                    steps.extend(whole.map(|action| TestStep {
                        action,
                        data: String::new(),
                        expected: String::new(),
                    }));
                }
                out.insert(text(&t["jira"]["key"]), steps);
            }
        }
        Ok(out)
    }

    /// A test's run in an execution, with its steps.
    pub async fn run_detail(&self, execution_id: &str, test_id: &str) -> Result<RunDetail> {
        let q = "query($exec: String, $test: String) { getTestRun(testExecIssueId: $exec, testIssueId: $test) { \
                 id comment gherkin status { name } steps { id action data result comment status { name } } } }";
        let d = self
            .gql(q, json!({"exec": execution_id, "test": test_id}))
            .await?;
        let r = &d["getTestRun"];
        let s = |v: &Value| v.as_str().unwrap_or_default().trim().to_string();
        let status = |v: &Value| v["name"].as_str().unwrap_or("TODO").to_uppercase();
        let id = s(&r["id"]);
        if id.is_empty() {
            bail!("Xray Cloud has no run of this test in the execution");
        }
        Ok(RunDetail {
            id,
            status: status(&r["status"]),
            comment: s(&r["comment"]),
            steps: r["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| RunStep {
                    id: s(&x["id"]),
                    action: s(&x["action"]),
                    data: s(&x["data"]),
                    expected: s(&x["result"]),
                    status: status(&x["status"]),
                    comment: s(&x["comment"]),
                })
                .collect(),
            iterations: 0,
            scenario: s(&r["gherkin"]),
        })
    }

    /// The results a run and a step can get.
    pub async fn run_statuses(&self) -> Result<RunStatuses> {
        let d = self
            .gql(
                "query { getStatuses { name } getStepStatuses { name } }",
                json!({}),
            )
            .await?;
        let own = || vec!["PASSED".to_string(), "FAILED".to_string()];
        let names = |k: &str| crate::jira::result_names(&d[k]).unwrap_or_else(own);
        let todo = d["getStepStatuses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["name"].as_str())
            .find(|n| crate::lead::run_kind(&n.to_uppercase()) == "todo")
            .unwrap_or("TODO");
        Ok(RunStatuses {
            run: names("getStatuses"),
            step: names("getStepStatuses"),
            todo: todo.to_string(),
        })
    }

    /// Write a result: the steps first, as Xray works out the run's own result from them.
    pub async fn save_run(&self, run: &RunDetail, r: &RunUpdate) -> Result<()> {
        for st in &r.steps {
            let mut data = json!({"status": st.status});
            if let Some(c) = &st.comment {
                data["comment"] = json!(c);
            }
            self.gql(
                "mutation($run: String!, $step: String!, $data: UpdateTestRunStepInput!) { updateTestRunStep(testRunId: $run, stepId: $step, updateData: $data) { warnings } }",
                json!({"run": run.id, "step": st.id, "data": data}),
            )
            .await?;
        }
        if let Some(c) = &r.comment {
            self.gql(
                "mutation($run: String!, $text: String!) { updateTestRunComment(id: $run, comment: $text) }",
                json!({"run": run.id, "text": c}),
            )
            .await?;
        }
        self.gql(
            "mutation($run: String!, $status: String!) { updateTestRunStatus(id: $run, status: $status) }",
            json!({"run": run.id, "status": r.status}),
        )
        .await?;
        Ok(())
    }

    /// Add a file (`data`: base64) to a run as evidence.
    pub async fn add_evidence(
        &self,
        run_id: &str,
        name: &str,
        mime: &str,
        data: &str,
    ) -> Result<()> {
        self.gql(
            "mutation($run: String!, $files: [AttachmentDataInput]!) { addEvidenceToTestRun(id: $run, evidence: $files) { addedEvidence warnings } }",
            json!({"run": run_id, "files": [{"filename": name, "mimeType": mime, "data": data}]}),
        )
        .await?;
        Ok(())
    }

    /// When each test of the execution was run: (test key, day) for runs with a finish time.
    pub async fn run_dates(&self, execution_id: &str) -> Result<Vec<(String, String)>> {
        let q = "query($id: String, $start: Int) { getTestExecution(issueId: $id) { \
                 testRuns(limit: 100, start: $start) { total results { finishedOn test { jira(fields: [\"key\"]) } } } } }";
        let mut out = vec![];
        let mut seen = 0u64;
        for page in 0..50 {
            let d = self
                .gql(q, json!({"id": execution_id, "start": page * PAGE}))
                .await?;
            let tr = &d["getTestExecution"]["testRuns"];
            let results = tr["results"].as_array().cloned().unwrap_or_default();
            seen += results.len() as u64;
            for r in &results {
                let key = r["test"]["jira"]["key"].as_str().unwrap_or_default();
                let when = r["finishedOn"].as_str().unwrap_or_default();
                if let (false, Some(day)) = (key.is_empty(), crate::jira::run_day(when)) {
                    out.push((key.to_string(), day));
                }
            }
            if results.len() < PAGE || seen >= tr["total"].as_u64().unwrap_or(0) {
                break;
            }
        }
        Ok(out)
    }

    pub async fn add_tests_to_execution(
        &self,
        execution_id: &str,
        test_ids: &[String],
    ) -> Result<()> {
        for chunk in test_ids.chunks(PAGE) {
            self.gql(
                "mutation($id: String!, $tests: [String]!) { addTestsToTestExecution(issueId: $id, testIssueIds: $tests) { addedTests warning } }",
                json!({"id": execution_id, "tests": chunk}),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn add_execution_to_plan(&self, plan_id: &str, execution_id: &str) -> Result<()> {
        self.gql(
            "mutation($id: String!, $executions: [String]!) { addTestExecutionsToTestPlan(issueId: $id, testExecIssueIds: $executions) { addedTestExecutions warning } }",
            json!({"id": plan_id, "executions": [execution_id]}),
        )
        .await?;
        Ok(())
    }

    /// The keys of the tests in a test set.
    pub async fn test_set_tests(&self, set_id: &str) -> Result<Vec<String>> {
        let q = "query($id: String, $start: Int) { getTestSet(issueId: $id) { \
                 tests(limit: 100, start: $start) { total results { jira(fields: [\"key\"]) } } } }";
        let mut keys = vec![];
        for page in 0..50 {
            let d = self
                .gql(q, json!({"id": set_id, "start": page * PAGE}))
                .await?;
            let t = &d["getTestSet"]["tests"];
            let got: Vec<String> = t["results"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["jira"]["key"].as_str().map(String::from))
                .collect();
            let n = got.len();
            keys.extend(got);
            if n < PAGE || keys.len() as u64 >= t["total"].as_u64().unwrap_or(0) {
                break;
            }
        }
        Ok(keys)
    }

    pub async fn change_test_set(
        &self,
        set_id: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        if !add.is_empty() {
            self.gql(
                "mutation($id: String!, $tests: [String]!) { addTestsToTestSet(issueId: $id, testIssueIds: $tests) { addedTests warning } }",
                json!({"id": set_id, "tests": add}),
            )
            .await?;
        }
        if !remove.is_empty() {
            self.gql(
                "mutation($id: String!, $tests: [String]!) { removeTestsFromTestSet(issueId: $id, testIssueIds: $tests) }",
                json!({"id": set_id, "tests": remove}),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn add_test_steps(&self, test_id: &str, steps: &[TestStep]) -> Result<()> {
        for st in steps {
            self.gql(
                "mutation($id: String!, $step: CreateStepInput!) { addTestStep(issueId: $id, step: $step) { id } }",
                json!({"id": test_id, "step": {"action": st.action, "data": st.data, "result": st.expected}}),
            )
            .await?;
        }
        Ok(())
    }
}

fn first_error(v: &Value) -> String {
    v["errors"][0]["message"]
        .as_str()
        .or(v["error"].as_str())
        .unwrap_or("unknown error")
        .to_string()
}
