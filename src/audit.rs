//! Records every change the app makes in Jira (the "Changes in Jira" history).
//!
//! [`Audited`] wraps a Jira connection: reads pass through, and each write that succeeds is
//! logged in the store with the issue, what was done and when.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::future::{BoxFuture, FutureExt};
use jiff::{SignedDuration, Timestamp};
use serde_json::{json, Value};

use crate::jira::{
    AnswerLost, CreateField, FieldChange, FieldValue, JiraApi, Made, NewIssue, SeverityField,
    Transition,
};
use crate::models::{
    Issue, IssueComment, IssueNews, NewFile, Project, RunDetail, RunStatuses, RunUpdate, Sprint,
    TestRun, TestStep, Version,
};
use crate::privacy::check_whole;
use crate::release::LastRun;
use crate::store::Store;

/// Issues the app created more than once (e.g. a double click before 0.38): the same type and
/// summary in the same project, linked to the same issues. `rows` are [`Store::jira_log`] rows;
/// groups whose id is in `dismissed` are left out. Newest first.
pub fn duplicates(rows: &[Value], dismissed: &HashSet<String>) -> Vec<Value> {
    // (project, type, summary, links) -> [(key, at, summary)]
    type GroupKey = (String, String, String, String);
    type Created = (String, String, String);
    let s = |r: &Value, k: &str| r[k].as_str().unwrap_or("").to_string();
    let mut links: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r["action"] == "linked") {
        let (a, detail) = (s(r, "issue"), s(r, "detail"));
        if let Some(b) = detail.split_whitespace().last() {
            links.entry(a.clone()).or_default().insert(b.to_string());
            links.entry(b.to_string()).or_default().insert(a);
        }
    }
    let norm = |t: &str| {
        t.to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches(['.', '!', ' '])
            .to_string()
    };
    let mut groups: BTreeMap<GroupKey, Vec<Created>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r["action"] == "created") {
        let detail = s(r, "detail");
        let Some((kind, rest)) = detail.split_once(": ") else {
            continue;
        };
        let summary = rest.rsplit_once(" · fix version ").map_or(rest, |(a, _)| a);
        let key = s(r, "issue");
        let linked = links
            .get(&key)
            .map(|l| l.iter().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_default();
        groups
            .entry((s(r, "project"), kind.to_lowercase(), norm(summary), linked))
            .or_default()
            .push((key, s(r, "at"), summary.to_string()));
    }
    let mut out: Vec<Value> = groups
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .filter_map(|((project, _, _, linked), mut v)| {
            v.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
            let keys: Vec<&str> = v.iter().map(|x| x.0.as_str()).collect();
            let id = format!("d{}", crate::analyzer::fingerprint(&keys));
            if dismissed.contains(&id) {
                return None;
            }
            let first = rows
                .iter()
                .find(|r| r["action"] == "created" && r["issue"] == v[0].0.as_str())
                .map(|r| s(r, "detail"))
                .unwrap_or_default();
            Some(json!({
                "id": id,
                "project": project,
                "type": first.split_once(": ").map_or("", |(k, _)| k),
                "summary": v[0].2,
                "links": if linked.is_empty() { vec![] } else { linked.split(',').collect::<Vec<_>>() },
                "issues": v.iter().map(|(k, at, _)| json!({"key": k, "at": at})).collect::<Vec<_>>(),
                "latest": v.last().map(|x| x.1.clone()),
            }))
        })
        .collect();
    out.sort_by(|a, b| b["latest"].as_str().cmp(&a["latest"].as_str()));
    out
}

/// Issues Jira did not confirm: what was wanted -> when.
const UNCONFIRMED: &str = "unconfirmed_issues";
/// Tries more to create an issue while Jira answers that it is busy, each after a look whether the
/// last one worked.
const BUSY_TRIES: u32 = 3;
/// How long an unconfirmed issue is looked for before it is created again.
const FORGET_AFTER: SignedDuration = SignedDuration::from_hours(7 * 24);

/// An issue the app wants to create, as it is recognised in Jira.
struct Wanted {
    project: String,
    issue_type: String,
    summary: String,
}

impl Wanted {
    fn new(project: &str, issue_type: &str, summary: &str) -> Self {
        Self {
            project: project.into(),
            issue_type: issue_type.into(),
            // Jira keeps 250 characters of it (see `JiraClient::create`)
            summary: words(&summary.chars().take(250).collect::<String>()),
        }
    }

    fn id(&self) -> String {
        format!("{}|{}|{}", self.project, self.issue_type, self.summary)
    }
}

/// `t` with single spaces: Jira trims summaries.
fn words(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub struct Audited {
    inner: Arc<dyn JiraApi>,
    store: Arc<Store>,
}

impl Audited {
    pub fn wrap(inner: Arc<dyn JiraApi>, store: Arc<Store>) -> Arc<dyn JiraApi> {
        Arc::new(Self { inner, store })
    }

    fn log(&self, action: &str, issue: &str, detail: impl AsRef<str>) {
        self.log_undo(action, issue, detail, None)
    }

    /// Log a change with how to undo it (see [`undo`]).
    fn log_undo(&self, action: &str, issue: &str, detail: impl AsRef<str>, undo: Option<Value>) {
        let project = issue.rsplit_once('-').map(|(p, _)| p).unwrap_or(issue);
        if let Err(e) =
            self.store
                .log_jira_change(project, action, issue, detail.as_ref(), undo.as_ref())
        {
            tracing::warn!("could not record the Jira change on {issue}: {e:#}");
        }
    }

    /// Create an issue with `make`, without making a second one when Jira's answer got lost: the
    /// app then looks for the issue in Jira, now and before the next try of the same issue.
    /// `found`: the result for an issue that turned out to be there.
    async fn create_once<'a, T>(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        found: impl Fn(String) -> T,
        make: impl Fn() -> BoxFuture<'a, Result<T>>,
    ) -> Result<T> {
        let want = Wanted::new(project, issue_type, summary);
        let values = crate::new_issue::values(&self.store, project, issue_type);
        self.inner.use_values(project, issue_type, values);
        let there = |key: String| {
            tracing::info!("{key} was created although Jira's answer was lost");
            self.log(
                "created",
                &key,
                format!("{issue_type}: {}", short(summary, 160)),
            );
            found(key)
        };
        if let Some(since) = self.unconfirmed(&want) {
            let hit = self.look_for(&want, since).await.context(
                "Jira did not confirm an earlier attempt, and checking whether the issue exists \
                 failed. Nothing was created now; try again",
            )?;
            self.set_unconfirmed(&want, None);
            if let Some(key) = hit {
                return Ok(there(key));
            }
        }
        let started = Timestamp::now();
        let mut tries = 0;
        let e = loop {
            let e = match make().await {
                Err(e) if e.is::<AnswerLost>() => e,
                r => {
                    if tries > 0 && r.is_ok() {
                        self.set_unconfirmed(&want, None);
                    }
                    return r;
                }
            };
            self.set_unconfirmed(&want, Some(started));
            for wait in [0, 2] {
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                if let Ok(Some(key)) = self.look_for(&want, started).await {
                    self.set_unconfirmed(&want, None);
                    return Ok(there(key));
                }
            }
            // Jira said that it is busy, and the issue is not there: once more
            let busy = e.downcast_ref::<AnswerLost>().is_some_and(|l| l.busy);
            tries += 1;
            if !busy || tries > BUSY_TRIES {
                break e;
            }
            tracing::warn!("Jira is busy: creating \"{}\" again", want.summary);
        };
        Err(e.context(
            "The issue was not found in Jira now. The next attempt looks for it first, so it is not created twice",
        ))
    }

    /// When an attempt to create this issue ended without an answer (none after [`FORGET_AFTER`]).
    fn unconfirmed(&self, want: &Wanted) -> Option<Timestamp> {
        let v = self.store.get_setting(UNCONFIRMED).ok().flatten()?;
        let at = crate::dates::time(v.get(want.id())?.as_str()?)?;
        (crate::dates::since(at) < FORGET_AFTER).then_some(at)
    }

    fn set_unconfirmed(&self, want: &Wanted, at: Option<Timestamp>) {
        let r = self.store.change_setting(UNCONFIRMED, |old| {
            let mut m = match old {
                Some(Value::Object(m)) => m,
                _ => Default::default(),
            };
            m.retain(|_, at| {
                at.as_str()
                    .and_then(crate::dates::time)
                    .is_some_and(|a| crate::dates::since(a) < FORGET_AFTER)
            });
            match at {
                Some(at) => m.insert(want.id(), json!(at.to_string())),
                None => m.remove(&want.id()),
            };
            Ok(Value::Object(m))
        });
        if let Err(e) = r {
            tracing::warn!("could not remember an unconfirmed issue: {e:#}");
        }
    }

    /// The issue as wanted, created in Jira since `since` and not known to the app yet.
    async fn look_for(&self, want: &Wanted, since: Timestamp) -> Result<Option<String>> {
        let minutes = crate::dates::since(since).as_mins() + 2;
        let jql = crate::jira_cache::created_lately(&want.project, &want.issue_type, minutes);
        for i in self.inner.search(&jql, 200).await? {
            if words(&i.summary) == want.summary && !self.store.created_by_app(&i.key)? {
                return Ok(Some(i.key));
            }
        }
        Ok(None)
    }

    /// The issue as it is now, to remember what a change replaces (None: could not read it).
    async fn before(&self, key: &str) -> Option<Issue> {
        self.inner
            .search(&format!("key in ({key})"), 1)
            .await
            .ok()?
            .into_iter()
            .find(|i| i.key.eq_ignore_ascii_case(key))
    }
}

/// How to put a field back as it was before `change` (None: nothing to put back, e.g. the
/// priority was empty).
pub fn field_undo(before: &Issue, change: &FieldChange) -> Option<Value> {
    let (field, old, new) = match change {
        FieldChange::Title(v) => ("title", json!(before.summary), json!(v)),
        FieldChange::Components(v) => ("components", json!(before.components), json!(v)),
        FieldChange::Labels(v) => ("labels", json!(before.labels), json!(v)),
        FieldChange::AffectsVersions(v) => {
            ("affects versions", json!(before.affects_versions), json!(v))
        }
        FieldChange::Priority(v) if !before.priority.is_empty() => {
            ("priority", json!(before.priority), json!(v))
        }
        FieldChange::Severity(v) if !before.severity.is_empty() => {
            ("severity", json!(before.severity), json!(v))
        }
        _ => return None,
    };
    (old != new).then(
        || json!({"kind": "field", "issue": before.key, "field": field, "old": old, "new": new}),
    )
}

fn field_value(i: &Issue, field: &str) -> Value {
    match field {
        "title" => json!(i.summary),
        "components" => json!(i.components),
        "labels" => json!(i.labels),
        "affects versions" => json!(i.affects_versions),
        "priority" => json!(i.priority),
        _ => json!(i.severity),
    }
}

/// The same value, lists compared as sets.
fn same(a: &Value, b: &Value) -> bool {
    match (a.as_array(), b.as_array()) {
        (Some(x), Some(y)) => {
            let set = |v: &Vec<Value>| v.iter().map(|x| x.to_string()).collect::<BTreeSet<_>>();
            set(x) == set(y)
        }
        _ => a == b,
    }
}

/// The issue was changed again after the change that is to be undone.
#[derive(Debug)]
pub struct ChangedSince(pub String);
impl std::fmt::Display for ChangedSince {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ChangedSince {}

/// Undo a logged change (`u`: its undo data) through `jira`, which logs the undo as a change
/// of its own. Refuses when the issue was changed again since. Returns what was done.
pub async fn undo(jira: &dyn JiraApi, u: &Value) -> Result<String> {
    let s = |k: &str| u[k].as_str().unwrap_or("").to_string();
    let list = |k: &str| -> Vec<String> {
        u[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(String::from))
            .collect()
    };
    let current = |key: String| async move {
        jira.search(&format!("key in ({key})"), 1)
            .await?
            .into_iter()
            .find(|i| i.key == key)
            .ok_or_else(|| anyhow::anyhow!("{key} was not found in Jira"))
    };
    match s("kind").as_str() {
        "field" => {
            let (key, field) = (s("issue"), s("field"));
            let now = current(key.clone()).await?;
            if !same(&field_value(&now, &field), &u["new"]) {
                return Err(ChangedSince(format!(
                    "{key} was changed again since: its {field} is now {}. Change it in Jira.",
                    show(&field_value(&now, &field))
                ))
                .into());
            }
            let change = match field.as_str() {
                "title" => FieldChange::Title(s("old")),
                "components" => FieldChange::Components(list("old")),
                "labels" => FieldChange::Labels(list("old")),
                "affects versions" => FieldChange::AffectsVersions(list("old")),
                "priority" => FieldChange::Priority(s("old")),
                "severity" => FieldChange::Severity(s("old")),
                f => anyhow::bail!("cannot undo a change of {f}"),
            };
            jira.set_field(&key, &change).await?;
            Ok(format!("{key}: {field} back to {}", show(&u["old"])))
        }
        "link" => {
            let (a, b, t) = (s("a"), s("b"), s("type"));
            jira.link(&a, &b, &t).await?;
            Ok(format!("{a} is linked to {b} again"))
        }
        "unlink" => {
            let (a, b, t) = (s("a"), s("b"), s("type"));
            jira.unlink(&a, &b, &t).await?;
            Ok(format!("{a} is no longer linked to {b}"))
        }
        "epic" => {
            let (key, old, new) = (s("issue"), s("old"), s("new"));
            let now = current(key.clone()).await?;
            if now.parent != new {
                return Err(ChangedSince(format!(
                    "{key} was moved again since: it is now under {}. Change it in Jira.",
                    if now.parent.is_empty() {
                        "no epic"
                    } else {
                        now.parent.as_str()
                    }
                ))
                .into());
            }
            jira.set_epic(&key, &old).await?;
            Ok(if old.is_empty() {
                format!("{key} is out of {new} again")
            } else {
                format!("{key} is back under {old}")
            })
        }
        "status" => {
            let (key, old, new) = (s("issue"), s("old"), s("new"));
            let now = current(key.clone()).await?;
            if !now.status.eq_ignore_ascii_case(&new) {
                return Err(ChangedSince(format!(
                    "{key} was changed again since: its status is now {}. Change it in Jira.",
                    now.status
                ))
                .into());
            }
            let ways = jira.transitions(&key).await?;
            let back = |t: &&Transition| t.to.eq_ignore_ascii_case(&old) && t.required.is_empty();
            let Some(back) = ways.iter().find(back) else {
                anyhow::bail!(ChangedSince(format!(
                    "Jira does not offer a change from {new} back to {old} for {key}. Change it in Jira."
                )));
            };
            jira.change_status(&key, back, &Default::default()).await?;
            Ok(format!("{key}: status back to {old}"))
        }
        "steps" => {
            let key = s("issue");
            let steps =
                |k: &str| -> Result<Vec<TestStep>> { Ok(serde_json::from_value(u[k].clone())?) };
            if jira.test_steps(&key).await? != steps("new")? {
                return Err(ChangedSince(format!(
                    "The steps of {key} were changed again since. Change them in Jira."
                ))
                .into());
            }
            jira.replace_steps(&key, &steps("old")?).await?;
            Ok(format!("{key} has its earlier steps again"))
        }
        "description" => {
            let key = s("issue");
            let now = current(key.clone()).await?;
            // Jira may write the line ends in its own way
            if now
                .description
                .split_whitespace()
                .ne(s("new").split_whitespace())
            {
                return Err(ChangedSince(format!(
                    "The description of {key} was changed again since. Change it in Jira."
                ))
                .into());
            }
            jira.change_description(&key, &s("old")).await?;
            Ok(format!("{key} has its earlier description again"))
        }
        "test_set" => {
            let (set, add, remove) = (s("set"), list("add"), list("remove"));
            jira.change_test_set(&set, &add, &remove).await?;
            Ok(format!("{set}: test set change undone"))
        }
        "assign" => {
            let key = s("issue");
            let now = current(key.clone()).await?;
            if now.assignee_id != s("new") {
                return Err(ChangedSince(format!(
                    "{key} was assigned again since (now {}). Change it in Jira.",
                    if now.assignee.is_empty() {
                        "nobody"
                    } else {
                        now.assignee.as_str()
                    }
                ))
                .into());
            }
            jira.assign(&key, &s("old"), &s("old_name")).await?;
            Ok(format!(
                "{key} assigned back to {}",
                if s("old").is_empty() {
                    "nobody".to_string()
                } else {
                    s("old_name")
                }
            ))
        }
        k => anyhow::bail!("this change cannot be undone ({k})"),
    }
}

fn show(v: &Value) -> String {
    match v {
        Value::Array(a) if a.is_empty() => "(none)".into(),
        Value::Array(a) => a
            .iter()
            .map(|x| x.as_str().unwrap_or("").to_string())
            .collect::<Vec<_>>()
            .join(", "),
        Value::String(s) if s.is_empty() => "(none)".into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// "4 steps (Xray)"
fn steps_written(n: usize, api: &str) -> String {
    format!(
        "{n} steps ({})",
        if api == "xray" { "Xray" } else { "Zephyr" }
    )
}

fn short(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if t.len() < s.len() {
        t + "…"
    } else {
        t
    }
}

pub fn describe(change: &FieldChange) -> String {
    let list = |v: &[String]| {
        if v.is_empty() {
            "(none)".to_string()
        } else {
            v.join(", ")
        }
    };
    match change {
        FieldChange::Title(v) => format!("Title → {v}"),
        FieldChange::Components(v) => format!("Components → {}", list(v)),
        FieldChange::Priority(v) => format!("Priority → {v}"),
        FieldChange::Severity(v) => format!("Severity → {v}"),
        FieldChange::Labels(v) => format!("Labels → {}", list(v)),
        FieldChange::AffectsVersions(v) => format!("Affects versions → {}", list(v)),
    }
}

fn step_texts(steps: &[TestStep]) -> impl Iterator<Item = &str> {
    steps
        .iter()
        .flat_map(|s| [s.action.as_str(), &s.data, &s.expected])
}

#[async_trait]
impl JiraApi for Audited {
    fn forget(&self) {
        self.inner.forget()
    }
    fn changes(&self) -> u64 {
        self.inner.changes()
    }
    async fn list_projects(&self) -> Result<Vec<Project>> {
        self.inner.list_projects().await
    }
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        self.inner.search(jql, limit).await
    }
    async fn news(&self, jql: &str, limit: usize) -> Result<Vec<IssueNews>> {
        self.inner.news(jql, limit).await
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
        check_whole([summary, description])?;
        self.create_once(
            project,
            issue_type,
            summary,
            |key| key,
            move || {
                async move {
                    let key = self
                        .inner
                        .create_issue(project, issue_type, summary, description, labels, priority)
                        .await?;
                    self.log(
                        "created",
                        &key,
                        format!("{issue_type}: {}", short(summary, 160)),
                    );
                    Ok(key)
                }
                .boxed()
            },
        )
        .await
    }
    async fn create(&self, new: &NewIssue) -> Result<Made> {
        let texts = new.texts.iter().map(|t| t.1.as_str());
        check_whole(
            texts
                .chain([new.summary.as_str(), &new.description])
                .chain(step_texts(&new.steps)),
        )?;
        let found = |key: String| Made {
            found: true,
            ..Made::new(&key)
        };
        self.create_once(
            &new.project,
            &new.issue_type,
            &new.summary,
            found,
            move || {
                async move {
                    let made = self.inner.create(new).await?;
                    let mut d = format!("{}: {}", new.issue_type, short(&new.summary, 160));
                    if !new.fix_versions.is_empty() && !made.lacks("fixVersions") {
                        d.push_str(&format!(" · fix version {}", new.fix_versions.join(", ")));
                    }
                    self.log("created", &made.key, d);
                    // each field set with it can be undone like any other change
                    let empty = Issue::default();
                    for f in &new.fields {
                        if !made.not_set.iter().any(|n| n.name == f.name()) {
                            let undo = field_undo(&empty, f);
                            self.log_undo("field changed", &made.key, describe(f), undo);
                        }
                    }
                    if made.steps.is_some() {
                        self.log("test steps", &made.key, steps_written(new.steps.len(), "xray"));
                    }
                    if let Some(u) = new.assignee.as_ref().filter(|_| made.assigned) {
                        let name = if u.name.is_empty() { &u.id } else { &u.name };
                        let undo = json!({"kind": "assign", "issue": made.key, "old": "", "old_name": "", "new": u.id});
                        self.log_undo("assigned", &made.key, format!("to {name}"), Some(undo));
                    }
                    Ok(made)
                }
                .boxed()
            },
        )
        .await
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
    async fn severity_field(
        &self,
        project: &str,
        issue_type: &str,
    ) -> Result<Option<SeverityField>> {
        self.inner.severity_field(project, issue_type).await
    }
    async fn add_test_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        check_whole(step_texts(steps))?;
        let r = self.inner.add_test_steps(key, steps).await?;
        if let Some(api) = r {
            self.log("test steps", key, steps_written(steps.len(), api));
        }
        Ok(r)
    }
    async fn set_description(&self, key: &str, description: &str) -> Result<()> {
        check_whole([description])?;
        self.inner.set_description(key, description).await
    }
    async fn set_cucumber(&self, key: &str, steps: &str) -> Result<bool> {
        check_whole([steps])?;
        let done = self.inner.set_cucumber(key, steps).await?;
        if done {
            self.log(
                "test steps",
                key,
                format!("Cucumber scenario ({} lines)", steps.lines().count()),
            );
        }
        Ok(done)
    }
    async fn link(&self, test_key: &str, requirement_key: &str, link_type: &str) -> Result<()> {
        self.inner
            .link(test_key, requirement_key, link_type)
            .await?;
        self.log_undo(
            "linked",
            test_key,
            format!("{link_type} {requirement_key}"),
            Some(json!({"kind": "unlink", "a": test_key, "b": requirement_key, "type": link_type})),
        );
        Ok(())
    }
    async fn unlink(&self, a: &str, b: &str, link_type: &str) -> Result<()> {
        self.inner.unlink(a, b, link_type).await?;
        self.log_undo(
            "unlinked",
            a,
            format!("{link_type} {b}"),
            Some(json!({"kind": "link", "a": a, "b": b, "type": link_type})),
        );
        Ok(())
    }
    async fn execution_runs(&self, execution_key: &str) -> Result<Option<Vec<TestRun>>> {
        let runs = self.inner.execution_runs(execution_key).await?;
        // what the execution looked like today: the burndown when runs carry no dates
        if let (Some(r), Some((project, _))) = (&runs, execution_key.split_once('-')) {
            let kind = |k: &str| {
                r.iter()
                    .filter(|x| crate::lead::run_kind(&x.status) == k)
                    .count()
            };
            let todo = kind("todo") + kind("executing");
            let day = crate::dates::today().to_string();
            if let Err(e) = self.store.put_run_day(
                project,
                execution_key,
                &day,
                (r.len(), todo, kind("pass"), kind("fail")),
            ) {
                tracing::warn!("run counts of {execution_key} not kept: {e:#}");
            }
        }
        Ok(runs)
    }
    async fn run_dates(&self, execution_key: &str) -> Result<Option<Vec<(String, String)>>> {
        self.inner.run_dates(execution_key).await
    }
    async fn test_statuses(&self, tests: &[String]) -> Result<Option<HashMap<String, String>>> {
        self.inner.test_statuses(tests).await
    }
    async fn runs_of_test(&self, test: &str) -> Result<Option<Vec<LastRun>>> {
        self.inner.runs_of_test(test).await
    }
    async fn plan_executions(&self, plan: &str) -> Result<Option<Vec<String>>> {
        self.inner.plan_executions(plan).await
    }
    async fn test_steps(&self, key: &str) -> Result<Vec<TestStep>> {
        self.inner.test_steps(key).await
    }
    async fn steps_of(&self, keys: &[String]) -> Result<HashMap<String, Vec<TestStep>>> {
        self.inner.steps_of(keys).await
    }
    async fn sprints(&self, project: &str) -> Result<Vec<Sprint>> {
        self.inner.sprints(project).await
    }
    async fn run_detail(&self, execution: &str, test: &str) -> Result<Option<RunDetail>> {
        self.inner.run_detail(execution, test).await
    }
    async fn run_statuses(&self) -> Result<RunStatuses> {
        self.inner.run_statuses().await
    }
    async fn save_run(
        &self,
        execution: &str,
        test: &str,
        run: &RunDetail,
        result: &RunUpdate,
    ) -> Result<()> {
        self.inner.save_run(execution, test, run, result).await?;
        let was = if run.status == result.status {
            String::new()
        } else {
            format!(" (was {})", run.status)
        };
        self.log(
            "result saved",
            execution,
            format!("{test}: {}{was}", result.status),
        );
        Ok(())
    }
    async fn add_evidence(
        &self,
        execution: &str,
        test: &str,
        run: &RunDetail,
        file: &NewFile,
    ) -> Result<()> {
        self.inner.add_evidence(execution, test, run, file).await?;
        self.log(
            "file attached",
            execution,
            format!("{} to the run of {test}", short(&file.name, 160)),
        );
        Ok(())
    }
    async fn test_preconditions(&self, test: &str) -> Result<Vec<String>> {
        self.inner.test_preconditions(test).await
    }
    async fn attach(&self, key: &str, file: &NewFile) -> Result<()> {
        self.inner.attach(key, file).await?;
        self.log("file attached", key, short(&file.name, 160));
        Ok(())
    }
    async fn attachment_limit(&self) -> Result<Option<u64>> {
        self.inner.attachment_limit().await
    }
    async fn add_run_defect(&self, execution: &str, test: &str, defect: &str) -> Result<bool> {
        let done = self.inner.add_run_defect(execution, test, defect).await?;
        if done {
            self.log(
                "defect added",
                execution,
                format!("{defect} on the run of {test}"),
            );
        }
        Ok(done)
    }
    async fn add_tests_to_execution(
        &self,
        execution_key: &str,
        tests: &[String],
        link_type: &str,
    ) -> Result<&'static str> {
        let how = self
            .inner
            .add_tests_to_execution(execution_key, tests, link_type)
            .await?;
        self.log(
            "tests added",
            execution_key,
            format!(
                "{} test{}{}: {}",
                tests.len(),
                if tests.len() == 1 { "" } else { "s" },
                if how == "links" { " (as links)" } else { "" },
                short(&tests.join(", "), 300)
            ),
        );
        Ok(how)
    }
    async fn components(&self, project: &str) -> Result<Vec<String>> {
        self.inner.components(project).await
    }
    async fn severities(&self) -> Result<Vec<String>> {
        self.inner.severities().await
    }
    async fn priorities(&self) -> Result<Vec<String>> {
        self.inner.priorities().await
    }
    async fn issue_types(&self, project: &str) -> Result<Vec<String>> {
        self.inner.issue_types(project).await
    }
    async fn link_kinds(&self) -> Result<Vec<crate::models::LinkKind>> {
        self.inner.link_kinds().await
    }
    async fn fields(&self) -> Result<Vec<(String, String)>> {
        self.inner.fields().await
    }
    async fn versions(&self, project: &str) -> Result<Vec<Version>> {
        self.inner.versions(project).await
    }
    async fn me(&self) -> Result<String> {
        self.inner.me().await
    }
    async fn myself(&self) -> Result<Option<crate::models::JiraUser>> {
        self.inner.myself().await
    }
    async fn precondition_text(&self, test: &str) -> Result<Option<String>> {
        self.inner.precondition_text(test).await
    }
    async fn precondition_field(&self) -> Result<Option<(String, String)>> {
        self.inner.precondition_field().await
    }
    async fn create_precondition(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        conditions: &str,
    ) -> Result<Option<String>> {
        check_whole([summary, conditions])?;
        self.create_once(project, issue_type, summary, Some, move || {
            async move {
                let key = self
                    .inner
                    .create_precondition(project, issue_type, summary, conditions)
                    .await?;
                if let Some(k) = &key {
                    self.log(
                        "created",
                        k,
                        format!("{issue_type}: {}", short(summary, 160)),
                    );
                }
                Ok(key)
            }
            .boxed()
        })
        .await
    }
    async fn add_precondition(&self, precondition: &str, test: &str) -> Result<()> {
        self.inner.add_precondition(precondition, test).await?;
        self.log("precondition added", test, precondition);
        Ok(())
    }
    async fn transitions(&self, key: &str) -> Result<Vec<Transition>> {
        self.inner.transitions(key).await
    }
    async fn edit_fields(&self, key: &str) -> Result<Vec<CreateField>> {
        self.inner.edit_fields(key).await
    }
    async fn enter_fields(&self, key: &str, fields: &serde_json::Map<String, Value>) -> Result<()> {
        self.inner.enter_fields(key, fields).await?;
        let all = self.inner.fields().await.unwrap_or_default();
        let name = |id: &String| {
            let known = all.iter().find(|(i, _)| i == id);
            known.map_or(id.clone(), |(_, name)| name.clone())
        };
        let names: Vec<String> = fields.keys().map(name).collect();
        self.log("fields entered", key, names.join(", "));
        Ok(())
    }
    async fn change_status(
        &self,
        key: &str,
        change: &Transition,
        fields: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        let before = self.before(key).await;
        self.inner.change_status(key, change, fields).await?;
        let to = &change.to;
        let detail = match &before {
            Some(b) => format!("{} → {to}", b.status),
            None => to.clone(),
        };
        let undo = before
            .filter(|b| !b.status.is_empty() && !b.status.eq_ignore_ascii_case(to))
            .map(|b| json!({"kind": "status", "issue": key, "old": b.status, "new": to}));
        self.log_undo("status changed", key, detail, undo);
        Ok(())
    }
    async fn replace_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        check_whole(step_texts(steps))?;
        let old = self.inner.test_steps(key).await?;
        let r = self.inner.replace_steps(key, steps).await;
        // some steps may be written although the last one was refused: undo puts those back too
        let now = match &r {
            Ok(None) => return r,
            Ok(Some(_)) => steps.to_vec(),
            Err(_) => match self.inner.test_steps(key).await {
                Ok(now) if now != old => now,
                _ => return r,
            },
        };
        let detail = format!("{} → {} steps", old.len(), now.len());
        let undo = json!({"kind": "steps", "issue": key, "old": old, "new": now});
        self.log_undo("test steps changed", key, detail, Some(undo));
        r
    }
    async fn change_description(&self, key: &str, description: &str) -> Result<()> {
        check_whole([description])?;
        let before = self.before(key).await;
        self.inner.change_description(key, description).await?;
        let undo = before.map(
            |b| json!({"kind": "description", "issue": key, "old": b.description, "new": description}),
        );
        self.log_undo("field changed", key, "description", undo);
        Ok(())
    }
    async fn comments(&self, keys: &[String]) -> Result<HashMap<String, Vec<IssueComment>>> {
        self.inner.comments(keys).await
    }
    async fn add_to_plan(&self, execution: &str, plan: &str) -> Result<()> {
        self.inner.add_to_plan(execution, plan).await?;
        self.log("test plan set", execution, plan);
        Ok(())
    }
    async fn plan_tests(&self, plan: &str) -> Result<Option<Vec<String>>> {
        self.inner.plan_tests(plan).await
    }
    async fn add_tests_to_plan(&self, plan: &str, tests: &[String]) -> Result<()> {
        self.inner.add_tests_to_plan(plan, tests).await?;
        self.log("tests added to plan", plan, short(&tests.join(", "), 300));
        Ok(())
    }
    async fn token_ends(&self) -> Result<Option<String>> {
        self.inner.token_ends().await
    }
    async fn add_comment(&self, key: &str, body: &str) -> Result<()> {
        check_whole([body])?;
        self.inner.add_comment(key, body).await?;
        self.log("commented", key, short(body.trim(), 200));
        Ok(())
    }
    async fn test_set_tests(&self, set_key: &str) -> Result<Option<Vec<String>>> {
        self.inner.test_set_tests(set_key).await
    }
    async fn change_test_set(
        &self,
        set_key: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        // only what really changes is put back (no member list: the tests linked to the set)
        let before = match self.inner.test_set_tests(set_key).await {
            Ok(Some(t)) => Some(t),
            _ => self
                .before(set_key)
                .await
                .map(|s| s.links.into_iter().map(|l| l.key).collect()),
        };
        self.inner.change_test_set(set_key, add, remove).await?;
        let mut d = vec![];
        if !add.is_empty() {
            d.push(format!("added {}", short(&add.join(", "), 200)));
        }
        if !remove.is_empty() {
            d.push(format!("removed {}", short(&remove.join(", "), 200)));
        }
        let undo = before.map(|had| {
            let added: Vec<&String> = add.iter().filter(|t| !had.contains(t)).collect();
            let removed: Vec<&String> = remove.iter().filter(|t| had.contains(t)).collect();
            json!({"kind": "test_set", "set": set_key, "add": removed, "remove": added})
        });
        self.log_undo("test set changed", set_key, d.join(" · "), undo);
        Ok(())
    }
    async fn set_field(&self, key: &str, change: &FieldChange) -> Result<()> {
        if let FieldChange::Title(t) = change {
            check_whole([t.as_str()])?;
        }
        let before = self.before(key).await;
        self.inner.set_field(key, change).await?;
        let undo = before.and_then(|b| field_undo(&b, change));
        self.log_undo("field changed", key, describe(change), undo);
        Ok(())
    }
    async fn find_users(&self, query: &str) -> Result<Vec<crate::models::JiraUser>> {
        self.inner.find_users(query).await
    }
    async fn create_epic(
        &self,
        project: &str,
        issue_type: &str,
        name: &str,
        description: &str,
    ) -> Result<String> {
        check_whole([name, description])?;
        self.create_once(
            project,
            issue_type,
            name,
            |key| key,
            move || {
                async move {
                    let key = self
                        .inner
                        .create_epic(project, issue_type, name, description)
                        .await?;
                    self.log(
                        "created",
                        &key,
                        format!("{issue_type}: {}", short(name, 160)),
                    );
                    Ok(key)
                }
                .boxed()
            },
        )
        .await
    }
    async fn set_epic(&self, key: &str, epic: &str) -> Result<()> {
        let before = self.before(key).await;
        self.inner.set_epic(key, epic).await?;
        let undo = before
            .filter(|b| b.parent != epic)
            .map(|b| json!({"kind": "epic", "issue": key, "old": b.parent, "new": epic}));
        let d = if epic.is_empty() {
            "out of its epic".to_string()
        } else {
            format!("under {epic}")
        };
        self.log_undo("epic set", key, d, undo);
        Ok(())
    }
    async fn set_text(&self, key: &str, field: &str, text: &str) -> Result<()> {
        check_whole([text])?;
        self.inner.set_text(key, field, text).await?;
        self.log(
            "field changed",
            key,
            format!("{field}: {}", short(text, 120)),
        );
        Ok(())
    }
    async fn assign(&self, key: &str, user_id: &str, name: &str) -> Result<()> {
        let before = self.before(key).await;
        self.inner.assign(key, user_id, name).await?;
        let who = if user_id.is_empty() {
            "nobody".to_string()
        } else if name.is_empty() {
            user_id.to_string()
        } else {
            name.to_string()
        };
        let undo = before.filter(|b| b.assignee_id != user_id).map(|b| {
            json!({"kind": "assign", "issue": key, "old": b.assignee_id, "old_name": b.assignee, "new": user_id})
        });
        self.log_undo("assigned", key, format!("to {who}"), undo);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audited() -> (Arc<dyn JiraApi>, Arc<Store>) {
        let store = Arc::new(Store::open(":memory:").unwrap());
        let jira: Arc<dyn JiraApi> = Arc::new(crate::demo::DemoJira::default());
        (Audited::wrap(jira, store.clone()), store)
    }

    fn undo_of(store: &Store, n: usize) -> (i64, Value) {
        let rows = store.jira_log("SHOP", 100).unwrap();
        let id = rows[n]["id"].as_i64().unwrap();
        (id, store.jira_change(id).unwrap().unwrap().1.unwrap())
    }

    #[tokio::test]
    async fn changes_are_undone_and_redone() {
        let (jira, store) = audited();
        // SHOP-7 has priority Low in the demo
        jira.set_field("SHOP-7", &FieldChange::Priority("High".into()))
            .await
            .unwrap();
        let (_, u) = undo_of(&store, 0);
        assert_eq!(
            (u["old"].as_str(), u["new"].as_str()),
            (Some("Low"), Some("High"))
        );
        assert_eq!(
            undo(jira.as_ref(), &u).await.unwrap(),
            "SHOP-7: priority back to Low"
        );
        // the undo is a change of its own, which can be undone (redo)
        let (_, redo) = undo_of(&store, 0);
        assert_eq!(redo["old"], "High");
        // an unchanged value gives nothing to undo
        jira.set_field("SHOP-7", &FieldChange::Priority("Low".into()))
            .await
            .unwrap();
        let last = store.jira_log("SHOP", 1).unwrap()[0]["id"]
            .as_i64()
            .unwrap();
        assert!(store.jira_change(last).unwrap().unwrap().1.is_none());

        jira.link("SHOP-106", "SHOP-4", "Tests").await.unwrap();
        let (_, u) = undo_of(&store, 0);
        undo(jira.as_ref(), &u).await.unwrap();
        assert_eq!(store.jira_log("SHOP", 1).unwrap()[0]["action"], "unlinked");
        let again = undo(jira.as_ref(), &u).await.unwrap_err();
        assert!(again.to_string().contains("any more"), "{again}");
        let (_, relink) = undo_of(&store, 0);
        assert_eq!(
            undo(jira.as_ref(), &relink).await.unwrap(),
            "SHOP-106 is linked to SHOP-4 again"
        );

        jira.set_epic("SHOP-3", "SHOP-20").await.unwrap();
        let (_, u) = undo_of(&store, 0);
        assert_eq!(
            (u["old"].as_str(), u["new"].as_str()),
            (Some(""), Some("SHOP-20"))
        );
        assert_eq!(
            undo(jira.as_ref(), &u).await.unwrap(),
            "SHOP-3 is out of SHOP-20 again"
        );
    }

    #[tokio::test]
    async fn a_change_made_again_since_is_not_undone() {
        let (jira, store) = audited();
        jira.set_field("SHOP-7", &FieldChange::Priority("High".into()))
            .await
            .unwrap();
        let (_, first) = undo_of(&store, 0);
        jira.set_field("SHOP-7", &FieldChange::Priority("Highest".into()))
            .await
            .unwrap();
        let e = undo(jira.as_ref(), &first).await.unwrap_err();
        assert!(e.downcast_ref::<ChangedSince>().is_some(), "{e}");
        assert!(e.to_string().contains("now Highest"), "{e}");
        // components compare as sets
        jira.set_field(
            "SHOP-7",
            &FieldChange::Components(vec!["Cart".into(), "Checkout".into()]),
        )
        .await
        .unwrap();
        let (_, u) = undo_of(&store, 0);
        assert!(undo(jira.as_ref(), &u).await.is_ok());
    }

    #[tokio::test]
    async fn test_set_undo_only_puts_back_what_changed() {
        let (jira, store) = audited();
        // SHOP-300 holds SHOP-101, SHOP-102 and SHOP-104
        jira.change_test_set(
            "SHOP-300",
            &["SHOP-103".into(), "SHOP-101".into()],
            &["SHOP-104".into()],
        )
        .await
        .unwrap();
        let (_, u) = undo_of(&store, 0);
        assert_eq!(u["remove"], json!(["SHOP-103"]));
        assert_eq!(u["add"], json!(["SHOP-104"]));
    }

    fn row(action: &str, issue: &str, detail: &str, at: &str) -> Value {
        json!({"project": "SHOP", "action": action, "issue": issue, "detail": detail, "at": at})
    }

    #[test]
    fn issues_created_twice_are_found() {
        let rows = vec![
            row(
                "created",
                "SHOP-10",
                "Test: Login works · fix version 2.4",
                "2026-01-01T10:00:00Z",
            ),
            row("linked", "SHOP-10", "Tests SHOP-1", "2026-01-01T10:00:01Z"),
            row(
                "created",
                "SHOP-11",
                "Test: Login  works",
                "2026-01-01T10:00:02Z",
            ),
            row("linked", "SHOP-11", "Tests SHOP-1", "2026-01-01T10:00:03Z"),
            // the same title for another story is not a copy
            row(
                "created",
                "SHOP-12",
                "Test: Login works",
                "2026-01-01T10:00:04Z",
            ),
            row("linked", "SHOP-12", "Tests SHOP-2", "2026-01-01T10:00:05Z"),
            // a story linked from its evidence
            row(
                "created",
                "SHOP-20",
                "Story: Wishlist",
                "2026-01-02T10:00:00Z",
            ),
            row(
                "linked",
                "SHOP-7",
                "Relates SHOP-20",
                "2026-01-02T10:00:01Z",
            ),
            row(
                "created",
                "SHOP-21",
                "Story: Wishlist",
                "2026-01-02T10:00:02Z",
            ),
            row(
                "linked",
                "SHOP-7",
                "Relates SHOP-21",
                "2026-01-02T10:00:03Z",
            ),
            row(
                "created",
                "SHOP-30",
                "Epic: Shopping",
                "2026-01-03T10:00:00Z",
            ),
        ];
        let d = duplicates(&rows, &HashSet::new());
        assert_eq!(d.len(), 2, "{d:#?}");
        // newest first
        assert_eq!(d[0]["type"], "Story");
        assert_eq!(d[0]["links"], json!(["SHOP-7"]));
        assert_eq!(d[1]["summary"], "Login works");
        let keys: Vec<&str> = d[1]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["SHOP-10", "SHOP-11"]);
        // handled groups are hidden; a new copy makes a new group
        let gone: HashSet<String> = [d[0]["id"].as_str().unwrap().to_string()].into();
        assert_eq!(duplicates(&rows, &gone).len(), 1);
        let mut more = rows.clone();
        more.push(row(
            "created",
            "SHOP-22",
            "Story: Wishlist",
            "2026-01-04T10:00:00Z",
        ));
        more.push(row(
            "linked",
            "SHOP-7",
            "Relates SHOP-22",
            "2026-01-04T10:00:01Z",
        ));
        assert_eq!(duplicates(&more, &gone).len(), 2);
    }
}
