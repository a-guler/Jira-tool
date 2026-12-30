//! Reading Jira once for several pages: what the app read from Jira is kept for a short time.
//!
//! Jira answers each request in a few hundred milliseconds, and a page asks for the same things
//! again and again: the project's issue types three or four times per request, its versions,
//! components and priorities, and the last test executions' runs on the sprint, tracking,
//! regression and sign-off pages alike. [`Cached`] keeps those answers:
//! - what rarely changes (issue types, versions, components, priorities, severities, link types,
//!   fields, sprints, you) for [`META_TTL`];
//! - lists of issues and test results for [`READ_TTL`], and none of them after the app changes
//!   anything in Jira.
//!
//! Two pages that ask for the same thing at the same time share one read.
//!
//! Reading one issue by key is never kept: it is cheap, and a change must start from what Jira
//! has now (the Jira changes log records the value before it for Undo). "Read Jira again" in the
//! app forgets everything ([`JiraApi::forget`]).
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;

use crate::config::Settings;
use crate::jira::{
    CreateField, FieldChange, FieldValue, JiraApi, Made, NewIssue, SeverityField, Transition,
};
use crate::linkrules::LinkRule;
use crate::models::{
    Issue, IssueComment, IssueNews, JiraUser, LinkKind, NewFile, Project, RunDetail, RunStatuses,
    RunUpdate, Sprint, TestRun, TestStep, Version,
};
use crate::reading::Reading;
use crate::release::LastRun;
use crate::sync::Locked;

/// How long what rarely changes is kept.
pub const META_TTL: Duration = Duration::from_secs(10 * 60);
/// How long lists of issues and test results are kept.
pub const READ_TTL: Duration = Duration::from_secs(90);
/// How long the results of a closed test execution are kept.
const CLOSED_TTL: Duration = Duration::from_secs(1800);
/// Entries kept at most; past it the expired ones go, then every list.
const MAX_ENTRIES: usize = 400;

type Entry = (Instant, Duration, Arc<dyn Any + Send + Sync>);

pub struct Cached {
    inner: Arc<dyn JiraApi>,
    rules: Vec<LinkRule>,
    reading: Reading,
    ncr_types: Vec<String>,
    entries: Mutex<HashMap<String, Entry>>,
    /// What is being read now: who asks for the same waits for that answer.
    reading_now: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Counts the changes in Jira: an answer from before the last one is not kept.
    changes: AtomicU64,
    /// Issues that were closed when they were last read.
    closed: Mutex<HashSet<String>>,
}

impl Cached {
    pub fn wrap(inner: Arc<dyn JiraApi>) -> Arc<dyn JiraApi> {
        Arc::new(Self::new(inner))
    }

    /// Like [`Self::wrap`], with the rules of the team for everything that is read: links that do
    /// not count are put aside, and statuses and versions mean what the team says.
    pub fn with_rules(inner: Arc<dyn JiraApi>, s: &Settings) -> Arc<dyn JiraApi> {
        Arc::new(Self {
            rules: s.link_rules.clone(),
            reading: s.reading.clone(),
            ncr_types: s.ncr_types.clone(),
            ..Self::new(inner)
        })
    }

    /// The results of a closed execution hardly change: they are not read again with every page.
    fn ttl_of_runs(&self, execution: &str) -> Duration {
        match self.closed.locked().contains(execution) {
            true => CLOSED_TTL,
            false => READ_TTL,
        }
    }

    async fn read(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        let mut found = self.inner.search(jql, limit).await?;
        for i in &mut found {
            if !self.rules.is_empty() {
                crate::linkrules::sort(&self.rules, i);
            }
            if self.reading.minds_issues() {
                self.reading.issue(i, &self.ncr_types);
            }
        }
        let mut closed = self.closed.locked();
        for i in &found {
            match i.done {
                true => closed.insert(i.key.clone()),
                false => closed.remove(&i.key),
            };
        }
        drop(closed);
        Ok(found)
    }

    pub fn new(inner: Arc<dyn JiraApi>) -> Self {
        Self {
            inner,
            rules: vec![],
            reading: Reading::default(),
            ncr_types: vec![],
            entries: Mutex::new(HashMap::new()),
            reading_now: Mutex::new(HashMap::new()),
            changes: AtomicU64::new(0),
            closed: Mutex::new(HashSet::new()),
        }
    }

    fn kept<T: Clone + Send + Sync + 'static>(&self, key: &str) -> Option<T> {
        let m = self.entries.locked();
        let (at, ttl, v) = m.get(key)?;
        (at.elapsed() < *ttl).then(|| v.downcast_ref::<T>().cloned())?
    }

    /// The answer kept under `key` while it is fresh, else `read`'s (kept when it succeeds).
    async fn get<T, F>(&self, key: String, ttl: Duration, read: F) -> Result<T>
    where
        T: Clone + Send + Sync + 'static,
        F: Future<Output = Result<T>>,
    {
        if let Some(v) = self.kept(&key) {
            return Ok(v);
        }
        let turn = {
            let mut now = self.reading_now.locked();
            // those nobody waits for any more
            now.retain(|_, t| Arc::strong_count(t) > 1);
            now.entry(key.clone()).or_default().clone()
        };
        let _turn = turn.lock().await;
        if let Some(v) = self.kept(&key) {
            return Ok(v);
        }
        let before = self.changes.load(Ordering::SeqCst);
        let v = read.await?;
        if self.changes.load(Ordering::SeqCst) != before {
            return Ok(v);
        }
        let mut m = self.entries.locked();
        if m.len() >= MAX_ENTRIES {
            m.retain(|_, (at, ttl, _)| at.elapsed() < *ttl);
            if m.len() >= MAX_ENTRIES {
                m.retain(|k, _| k.starts_with("meta:"));
            }
        }
        m.insert(key, (Instant::now(), ttl, Arc::new(v.clone())));
        Ok(v)
    }

    fn meta<T, F>(&self, key: String, read: F) -> impl Future<Output = Result<T>> + '_
    where
        T: Clone + Send + Sync + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        self.get(format!("meta:{key}"), META_TTL, read)
    }

    /// After a change in Jira: lists and test results are read again.
    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::SeqCst);
        self.entries.locked().retain(|k, _| k.starts_with("meta:"));
    }

    /// Entries kept now (for tests).
    pub fn len(&self) -> usize {
        self.entries.locked().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A search for given issues by key, or for what was created in the last minutes
/// ([`created_lately`]): read each time.
fn by_key(jql: &str) -> bool {
    let j = jql.trim_start().to_lowercase();
    j.starts_with("key in")
        || j.starts_with("key =")
        || j.starts_with("issuekey")
        || j.starts_with("created >= \"-")
}

/// The issues of a type created in a project in the last `minutes` (by Jira's clock).
pub fn created_lately(project: &str, issue_type: &str, minutes: i64) -> String {
    format!(
        "created >= \"-{minutes}m\" AND project = \"{project}\" AND issuetype = \"{}\" ORDER BY created DESC",
        issue_type.replace('"', "")
    )
}

#[allow(clippy::too_many_arguments)]
#[async_trait]
impl JiraApi for Cached {
    fn forget(&self) {
        self.changes.fetch_add(1, Ordering::SeqCst);
        self.entries.locked().clear();
        self.inner.forget();
    }
    fn changes(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }
    async fn list_projects(&self) -> Result<Vec<Project>> {
        let inner = self.inner.clone();
        self.meta(
            "projects".into(),
            async move { inner.list_projects().await },
        )
        .await
    }
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        if by_key(jql) {
            return self.read(jql, limit).await;
        }
        self.get(
            format!("search:{limit}:{jql}"),
            READ_TTL,
            self.read(jql, limit),
        )
        .await
    }
    async fn news(&self, jql: &str, limit: usize) -> Result<Vec<IssueNews>> {
        let read = async {
            let mut found = self.inner.news(jql, limit).await?;
            if self.reading.minds_issues() {
                for n in &mut found {
                    self.reading.issue(&mut n.issue, &self.ncr_types);
                }
            }
            Ok(found)
        };
        self.get(format!("news:{limit}:{jql}"), READ_TTL, read)
            .await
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
        let r = self
            .inner
            .create_issue(project, issue_type, summary, description, labels, priority)
            .await;
        self.changed();
        r
    }
    async fn create(&self, new: &NewIssue) -> Result<Made> {
        let r = self.inner.create(new).await;
        self.changed();
        r
    }
    async fn create_screen(&self, project: &str, issue_type: &str) -> Result<Vec<CreateField>> {
        self.inner.create_screen(project, issue_type).await
    }
    async fn server_info(&self) -> Result<crate::jira_check::ServerInfo> {
        self.inner.server_info().await
    }
    async fn permissions(&self, project: &str) -> Result<Vec<(String, bool)>> {
        self.inner.permissions(project).await
    }
    async fn steps_go_to(
        &self,
        project: &str,
        test_type: &str,
    ) -> Result<Option<(&'static str, bool)>> {
        self.inner.steps_go_to(project, test_type).await
    }
    fn use_values(&self, project: &str, issue_type: &str, values: Vec<FieldValue>) {
        self.inner.use_values(project, issue_type, values)
    }
    async fn add_test_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        let r = self.inner.add_test_steps(key, steps).await;
        self.changed();
        r
    }
    async fn set_description(&self, key: &str, description: &str) -> Result<()> {
        let r = self.inner.set_description(key, description).await;
        self.changed();
        r
    }
    async fn set_cucumber(&self, key: &str, steps: &str) -> Result<bool> {
        let r = self.inner.set_cucumber(key, steps).await;
        self.changed();
        r
    }
    async fn link(&self, test_key: &str, requirement_key: &str, link_type: &str) -> Result<()> {
        let r = self.inner.link(test_key, requirement_key, link_type).await;
        self.changed();
        r
    }
    async fn unlink(&self, a: &str, b: &str, link_type: &str) -> Result<()> {
        let r = self.inner.unlink(a, b, link_type).await;
        self.changed();
        r
    }
    async fn execution_runs(&self, execution_key: &str) -> Result<Option<Vec<TestRun>>> {
        self.get(
            format!("runs:{execution_key}"),
            self.ttl_of_runs(execution_key),
            self.inner.execution_runs(execution_key),
        )
        .await
    }
    async fn test_steps(&self, key: &str) -> Result<Vec<TestStep>> {
        self.get(format!("steps:{key}"), READ_TTL, self.inner.test_steps(key))
            .await
    }
    async fn steps_of(&self, keys: &[String]) -> Result<HashMap<String, Vec<TestStep>>> {
        let all: Vec<&str> = keys.iter().map(String::as_str).collect();
        let name = format!("steps-of:{}", crate::analyzer::fingerprint(&all));
        self.get(name, READ_TTL, self.inner.steps_of(keys)).await
    }
    async fn run_dates(&self, execution_key: &str) -> Result<Option<Vec<(String, String)>>> {
        self.get(
            format!("dates:{execution_key}"),
            self.ttl_of_runs(execution_key),
            self.inner.run_dates(execution_key),
        )
        .await
    }
    async fn test_statuses(&self, tests: &[String]) -> Result<Option<HashMap<String, String>>> {
        let all: Vec<&str> = tests.iter().map(String::as_str).collect();
        let name = format!("test-statuses:{}", crate::analyzer::fingerprint(&all));
        self.get(name, READ_TTL, self.inner.test_statuses(tests))
            .await
    }
    async fn runs_of_test(&self, test: &str) -> Result<Option<Vec<LastRun>>> {
        let name = format!("test-runs:{test}");
        self.get(name, READ_TTL, self.inner.runs_of_test(test))
            .await
    }
    async fn plan_executions(&self, plan: &str) -> Result<Option<Vec<String>>> {
        let name = format!("plan-executions:{plan}");
        self.get(name, READ_TTL, self.inner.plan_executions(plan))
            .await
    }
    async fn add_run_defect(&self, execution: &str, test: &str, defect: &str) -> Result<bool> {
        let r = self.inner.add_run_defect(execution, test, defect).await;
        self.changed();
        r
    }
    async fn run_detail(&self, execution: &str, test: &str) -> Result<Option<RunDetail>> {
        // read each time: a result is about to be recorded in it
        self.inner.run_detail(execution, test).await
    }
    async fn run_statuses(&self) -> Result<RunStatuses> {
        let inner = self.inner.clone();
        self.meta(
            "run-statuses".into(),
            async move { inner.run_statuses().await },
        )
        .await
    }
    async fn save_run(
        &self,
        execution: &str,
        test: &str,
        run: &RunDetail,
        result: &RunUpdate,
    ) -> Result<()> {
        let r = self.inner.save_run(execution, test, run, result).await;
        self.changed();
        r
    }
    async fn add_evidence(
        &self,
        execution: &str,
        test: &str,
        run: &RunDetail,
        file: &NewFile,
    ) -> Result<()> {
        // files change no list or result
        self.inner.add_evidence(execution, test, run, file).await
    }
    async fn test_preconditions(&self, test: &str) -> Result<Vec<String>> {
        self.get(
            format!("preconditions:{test}"),
            READ_TTL,
            self.inner.test_preconditions(test),
        )
        .await
    }
    async fn attach(&self, key: &str, file: &NewFile) -> Result<()> {
        self.inner.attach(key, file).await
    }
    async fn attachment_limit(&self) -> Result<Option<u64>> {
        let inner = self.inner.clone();
        self.meta("attachment-limit".into(), async move {
            inner.attachment_limit().await
        })
        .await
    }
    async fn sprints(&self, project: &str) -> Result<Vec<Sprint>> {
        let (inner, p) = (self.inner.clone(), project.to_string());
        self.meta(format!("sprints:{project}"), async move {
            inner.sprints(&p).await
        })
        .await
    }
    async fn add_tests_to_execution(
        &self,
        execution_key: &str,
        tests: &[String],
        link_type: &str,
    ) -> Result<&'static str> {
        let r = self
            .inner
            .add_tests_to_execution(execution_key, tests, link_type)
            .await;
        self.changed();
        r
    }
    async fn components(&self, project: &str) -> Result<Vec<String>> {
        let (inner, p) = (self.inner.clone(), project.to_string());
        self.meta(format!("components:{project}"), async move {
            inner.components(&p).await
        })
        .await
    }
    async fn severity_field(
        &self,
        project: &str,
        issue_type: &str,
    ) -> Result<Option<SeverityField>> {
        let inner = self.inner.clone();
        let (p, t) = (project.to_string(), issue_type.to_string());
        self.meta(format!("severity:{project}:{issue_type}"), async move {
            inner.severity_field(&p, &t).await
        })
        .await
    }
    async fn severities(&self) -> Result<Vec<String>> {
        let inner = self.inner.clone();
        self.meta("severities".into(), async move { inner.severities().await })
            .await
    }
    async fn priorities(&self) -> Result<Vec<String>> {
        let inner = self.inner.clone();
        self.meta("priorities".into(), async move { inner.priorities().await })
            .await
    }
    async fn issue_types(&self, project: &str) -> Result<Vec<String>> {
        let (inner, p) = (self.inner.clone(), project.to_string());
        self.meta(format!("types:{project}"), async move {
            inner.issue_types(&p).await
        })
        .await
    }
    async fn all_issue_types(&self) -> Result<Vec<String>> {
        let inner = self.inner.clone();
        self.meta("types".into(), async move { inner.all_issue_types().await })
            .await
    }
    async fn versions(&self, project: &str) -> Result<Vec<Version>> {
        let (inner, p) = (self.inner.clone(), project.to_string());
        let read = async move { inner.versions(&p).await };
        let mut all = self.meta(format!("versions:{project}"), read).await?;
        let today = crate::dates::today().to_string();
        self.reading.versions(project, &mut all, &today);
        Ok(all)
    }
    async fn link_kinds(&self) -> Result<Vec<LinkKind>> {
        let inner = self.inner.clone();
        self.meta("link_kinds".into(), async move { inner.link_kinds().await })
            .await
    }
    async fn fields(&self) -> Result<Vec<(String, String)>> {
        let inner = self.inner.clone();
        self.meta("fields".into(), async move { inner.fields().await })
            .await
    }
    async fn precondition_text(&self, test: &str) -> Result<Option<String>> {
        self.inner.precondition_text(test).await
    }
    async fn precondition_field(&self) -> Result<Option<(String, String)>> {
        let inner = self.inner.clone();
        self.meta("precondition_field".into(), async move {
            inner.precondition_field().await
        })
        .await
    }
    async fn create_precondition(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        conditions: &str,
    ) -> Result<Option<String>> {
        let r = self
            .inner
            .create_precondition(project, issue_type, summary, conditions)
            .await;
        self.changed();
        r
    }
    async fn add_precondition(&self, precondition: &str, test: &str) -> Result<()> {
        let r = self.inner.add_precondition(precondition, test).await;
        self.changed();
        r
    }
    async fn me(&self) -> Result<String> {
        let inner = self.inner.clone();
        self.meta("me".into(), async move { inner.me().await })
            .await
    }
    async fn myself(&self) -> Result<Option<JiraUser>> {
        let inner = self.inner.clone();
        self.meta("myself".into(), async move { inner.myself().await })
            .await
    }
    async fn transitions(&self, key: &str) -> Result<Vec<Transition>> {
        self.inner.transitions(key).await
    }
    async fn edit_fields(&self, key: &str) -> Result<Vec<CreateField>> {
        self.inner.edit_fields(key).await
    }
    async fn enter_fields(
        &self,
        key: &str,
        fields: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        let r = self.inner.enter_fields(key, fields).await;
        self.changed();
        r
    }
    async fn change_status(
        &self,
        key: &str,
        change: &Transition,
        fields: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        let r = self.inner.change_status(key, change, fields).await;
        self.changed();
        r
    }
    async fn replace_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        let r = self.inner.replace_steps(key, steps).await;
        self.changed();
        r
    }
    async fn change_description(&self, key: &str, description: &str) -> Result<()> {
        let r = self.inner.change_description(key, description).await;
        self.changed();
        r
    }
    async fn comments(&self, keys: &[String]) -> Result<HashMap<String, Vec<IssueComment>>> {
        self.inner.comments(keys).await
    }
    async fn add_to_plan(&self, execution: &str, plan: &str) -> Result<()> {
        let r = self.inner.add_to_plan(execution, plan).await;
        self.changed();
        r
    }
    async fn plan_tests(&self, plan: &str) -> Result<Option<Vec<String>>> {
        let name = format!("plan-tests:{plan}");
        self.get(name, READ_TTL, self.inner.plan_tests(plan)).await
    }
    async fn add_tests_to_plan(&self, plan: &str, tests: &[String]) -> Result<()> {
        let r = self.inner.add_tests_to_plan(plan, tests).await;
        self.changed();
        r
    }
    async fn token_ends(&self) -> Result<Option<String>> {
        let inner = self.inner.clone();
        self.meta("token_ends".into(), async move { inner.token_ends().await })
            .await
    }
    async fn add_comment(&self, key: &str, body: &str) -> Result<()> {
        // a comment changes no list or result
        self.inner.add_comment(key, body).await
    }
    async fn test_set_tests(&self, set_key: &str) -> Result<Option<Vec<String>>> {
        self.get(
            format!("set:{set_key}"),
            READ_TTL,
            self.inner.test_set_tests(set_key),
        )
        .await
    }
    async fn change_test_set(
        &self,
        set_key: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        let r = self.inner.change_test_set(set_key, add, remove).await;
        self.changed();
        r
    }
    async fn set_field(&self, key: &str, change: &FieldChange) -> Result<()> {
        let r = self.inner.set_field(key, change).await;
        self.changed();
        r
    }
    async fn find_users(&self, query: &str) -> Result<Vec<JiraUser>> {
        self.inner.find_users(query).await
    }
    async fn assign(&self, key: &str, user_id: &str, name: &str) -> Result<()> {
        let r = self.inner.assign(key, user_id, name).await;
        self.changed();
        r
    }
    async fn create_epic(
        &self,
        project: &str,
        issue_type: &str,
        name: &str,
        description: &str,
    ) -> Result<String> {
        let r = self
            .inner
            .create_epic(project, issue_type, name, description)
            .await;
        self.changed();
        r
    }
    async fn set_epic(&self, key: &str, epic: &str) -> Result<()> {
        let r = self.inner.set_epic(key, epic).await;
        self.changed();
        r
    }
    async fn set_text(&self, key: &str, field: &str, text: &str) -> Result<()> {
        let r = self.inner.set_text(key, field, text).await;
        self.changed();
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts the reads that reach "Jira".
    #[derive(Default)]
    struct Counting {
        reads: AtomicUsize,
    }

    #[async_trait]
    impl JiraApi for Counting {
        async fn list_projects(&self) -> Result<Vec<Project>> {
            Ok(vec![])
        }
        async fn search(&self, _jql: &str, _limit: usize) -> Result<Vec<Issue>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![Issue {
                key: "P-1".into(),
                ..Default::default()
            }])
        }
        async fn create_issue(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &[String],
            _: Option<&str>,
        ) -> Result<String> {
            Ok("P-2".into())
        }
        async fn link(&self, _: &str, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn issue_types(&self, _project: &str) -> Result<Vec<String>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec!["Story".into()])
        }
        async fn execution_runs(&self, _: &str) -> Result<Option<Vec<TestRun>>> {
            let n = self.reads.fetch_add(1, Ordering::SeqCst);
            if n > 100 {
                anyhow::bail!("down")
            }
            Ok(Some(vec![]))
        }
    }

    #[tokio::test]
    async fn jira_is_read_once_until_something_changes() {
        let inner = Arc::new(Counting::default());
        let c = Cached::new(inner.clone());
        let n = || inner.reads.load(Ordering::SeqCst);
        for _ in 0..3 {
            c.issue_types("P").await.unwrap();
            c.search("project = P", 50).await.unwrap();
            c.execution_runs("P-9").await.unwrap();
        }
        assert_eq!(n(), 3);
        // another project, another limit: read
        c.issue_types("Q").await.unwrap();
        c.search("project = P", 51).await.unwrap();
        assert_eq!(n(), 5);
        // one issue by key: always read
        c.search("key in (P-1)", 1).await.unwrap();
        c.search("key in (P-1)", 1).await.unwrap();
        assert_eq!(n(), 7);
        // a change: lists and runs are read again, issue types are kept
        c.link("P-1", "P-3", "Tests").await.unwrap();
        c.issue_types("P").await.unwrap();
        c.search("project = P", 50).await.unwrap();
        c.execution_runs("P-9").await.unwrap();
        assert_eq!(n(), 9);
        // Read Jira again: everything is read again
        c.forget();
        assert!(c.is_empty());
        c.issue_types("P").await.unwrap();
        assert_eq!(n(), 10);
    }

    #[test]
    fn searches_by_key_are_recognised() {
        assert!(by_key("key in (A-1, A-2)"));
        assert!(by_key(" KEY = A-1"));
        assert!(!by_key("project = A AND key > A-1"));
    }
}
