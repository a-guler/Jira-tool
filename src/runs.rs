//! Running the tests of a test execution in the app: the tester marks each step, notes what
//! happened and takes screenshots; it is kept on this computer until they send it. Sending writes
//! the results to the test runs in Xray, one after the other, and never over a result somebody
//! else recorded in the meantime.
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::{fingerprint, Analyzer};
use crate::lead::run_kind;
use crate::models::{NewFile, RunDetail, RunStep, RunUpdate, StepUpdate};
use crate::store::RecordedRow;

/// The largest file taken, whatever Jira allows.
pub const MAX_FILE: usize = 50 * 1024 * 1024;
/// Tests sent in one request (the page sends more in turns, and shows how far it is).
pub const MAX_SEND: usize = 50;

/// What the tester recorded for one test. A status is a name of the test tool; "" = not run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Recorded {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub steps: Vec<RecordedStep>,
    /// The result in the test tool when the tester opened the test
    #[serde(default)]
    pub base: String,
    /// The steps the tester saw ([`steps_id`])
    #[serde(default)]
    pub steps_id: String,
    /// Bugs and NCRs created from this run
    #[serde(default)]
    pub defects: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RecordedStep {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub note: String,
}

/// Tells whether a test's steps are still the ones the tester saw.
pub fn steps_id(steps: &[RunStep]) -> String {
    let parts: Vec<&str> = steps
        .iter()
        .flat_map(|s| [s.action.as_str(), &s.data, &s.expected])
        .collect();
    fingerprint(&parts)
}

/// "" for a result that says nothing was run yet.
fn ran(status: &str) -> &str {
    match run_kind(status) {
        "todo" | "executing" => "",
        _ => status,
    }
}

/// The results of steps as lines of the run's comment, for a run whose steps take no results.
fn step_lines(steps: &[RecordedStep]) -> Vec<String> {
    steps
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.status.is_empty())
        .map(|(n, s)| {
            let note = s.note.trim();
            let sep = if note.is_empty() { "" } else { ": " };
            format!("Step {}: {}{sep}{note}", n + 1, s.status)
        })
        .collect()
}

/// A comment without the lines [`step_lines`] added earlier.
fn without_step_lines(comment: &str) -> String {
    let line = regex::Regex::new(r"^Step \d+: [A-Z_]+(:|$)").unwrap();
    let kept: Vec<&str> = comment.lines().filter(|l| !line.is_match(l)).collect();
    kept.join("\n").trim().to_string()
}

/// Whether results can be written to the steps of this run.
fn steps_writable(run: &RunDetail) -> bool {
    !run.steps.is_empty() && run.iterations <= 1
}

/// What to write to `run` so that it is as recorded: only what differs. `todo`: the name of the
/// status of a step that was not run.
pub fn update_for(run: &RunDetail, r: &Recorded, todo: &str) -> RunUpdate {
    let mut out = RunUpdate {
        status: r.status.clone(),
        ..Default::default()
    };
    let mut comment = r.comment.trim().to_string();
    if steps_writable(run) {
        for (now, new) in run.steps.iter().zip(&r.steps) {
            let status = if !new.status.is_empty() {
                new.status.clone()
            } else if ran(&now.status).is_empty() {
                now.status.clone()
            } else {
                todo.to_string()
            };
            let note = new.note.trim();
            let comment = (note != now.comment.trim()).then(|| note.to_string());
            if status != now.status || comment.is_some() {
                out.steps.push(StepUpdate {
                    id: now.id.clone(),
                    status,
                    comment,
                });
            }
        }
    } else {
        let mut lines = step_lines(&r.steps);
        if !comment.is_empty() {
            lines.insert(0, comment);
        }
        comment = lines.join("\n");
    }
    if comment != run.comment.trim() {
        out.comment = Some(comment);
    }
    out
}

/// A file name as Jira takes it: without a path and characters that names cannot have.
pub fn file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        .map(|c| {
            if c.is_control() || r#":*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim().trim_start_matches('.').trim();
    // the end holds the extension
    let n = clean.chars().count();
    let short: String = clean.chars().skip(n.saturating_sub(150)).collect();
    if short.is_empty() {
        "file".into()
    } else {
        short
    }
}

/// The type of a file, by its name.
pub fn mime_of(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "txt" | "log" | "md" => "text/plain",
        "csv" => "text/csv",
        "json" | "har" => "application/json",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// A file as received, checked. `limit`: the most Jira takes, in bytes.
pub fn new_file(name: &str, data: Vec<u8>, limit: Option<u64>) -> Result<NewFile> {
    let name = file_name(name);
    if data.is_empty() {
        bail!("{name} is empty");
    }
    if limit == Some(0) {
        bail!("attachments are turned off in this Jira");
    }
    let most = limit.unwrap_or(MAX_FILE as u64).min(MAX_FILE as u64);
    if data.len() as u64 > most {
        bail!(
            "{name} is too large ({:.1} MB; at most {:.1} MB)",
            data.len() as f64 / 1048576.0,
            most as f64 / 1048576.0
        );
    }
    Ok(NewFile {
        mime: mime_of(&name).into(),
        name,
        data,
    })
}

impl Analyzer {
    /// The run of a test with the steps to go through: the run's own, else the test's.
    pub(crate) async fn run_with_steps(
        &self,
        exec: &str,
        test: &str,
    ) -> Result<(RunDetail, Vec<RunStep>)> {
        let Some(run) = self.jira.run_detail(exec, test).await? else {
            bail!("Results can only be recorded in Xray: it was not found in this Jira");
        };
        if !run.steps.is_empty() {
            let steps = run.steps.clone();
            return Ok((run, steps));
        }
        let steps = if run.scenario.is_empty() {
            self.steps_of(test).await?.1
        } else {
            vec![]
        };
        let steps = steps
            .into_iter()
            .map(|s| RunStep {
                action: s.action,
                data: s.data,
                expected: s.expected,
                ..Default::default()
            })
            .collect();
        Ok((run, steps))
    }

    /// What is recorded for an execution, and the results to choose from.
    pub async fn run_overview(&self, project: &str, exec: &str) -> Result<Value> {
        let (statuses, limit) = tokio::join!(self.jira.run_statuses(), self.file_limit());
        let statuses = statuses?;
        let named = |v: &[String]| -> Vec<Value> {
            v.iter()
                .map(|n| json!({"name": n, "kind": run_kind(n)}))
                .collect()
        };
        let files = self.store.run_files(project, exec, "")?;
        let recorded: Vec<Value> = self
            .store
            .run_results(project, exec)?
            .into_iter()
            .map(|(test, (data, at, sent))| {
                let r: Recorded = serde_json::from_value(data).unwrap_or_default();
                json!({
                    "test": test,
                    "status": r.status,
                    "kind": if r.status.is_empty() { "" } else { run_kind(&r.status) },
                    "base": r.base,
                    "base_kind": run_kind(&r.base),
                    "steps": r.steps.len(),
                    "steps_done": r.steps.iter().filter(|s| !s.status.is_empty()).count(),
                    "files": files.iter().filter(|f| f.test == test && f.sent_at.is_none()).count(),
                    "defects": r.defects,
                    "updated_at": at,
                    "sent_at": sent,
                })
            })
            .collect();
        let reports = self.store.run_reports(project, exec)?;
        let reports: Vec<Value> = reports
            .into_iter()
            .map(|(test, r)| {
                json!({"test": test, "summary": r["d"]["draft"]["summary"], "type": r["d"]["issue_type"]})
            })
            .collect();
        Ok(json!({
            "execution": exec,
            "recorded": recorded,
            // bugs and NCRs drafted and left for later
            "reports": reports,
            "statuses": {"run": named(&statuses.run), "step": named(&statuses.step)},
            "file_limit": limit,
        }))
    }

    /// The largest file Jira takes (its answer, at most [`MAX_FILE`]; 0: attachments are off).
    pub async fn file_limit(&self) -> u64 {
        match self.jira.attachment_limit().await {
            Ok(Some(n)) => n.min(MAX_FILE as u64),
            Ok(None) => MAX_FILE as u64,
            Err(e) => {
                tracing::warn!("the attachment limit was not read: {e:#}");
                MAX_FILE as u64
            }
        }
    }

    /// One test to run: what it checks, its steps with their results in Xray, and what is
    /// recorded for it here.
    pub async fn run_test(&self, project: &str, exec: &str, test: &str) -> Result<Value> {
        let found = async {
            let jql = format!("key in ({test})");
            let v = self.jira.search(&jql, 1).await?;
            anyhow::Ok(v.into_iter().find(|i| i.key.eq_ignore_ascii_case(test)))
        };
        let (issue, run, pre) = tokio::join!(
            found,
            self.run_with_steps(exec, test),
            self.jira.test_preconditions(test)
        );
        let (run, steps) = run?;
        let issue = issue.ok().flatten().unwrap_or_default();
        let row = self.store.run_results(project, exec)?.remove(test);
        // steps written in the description are shown as steps, not twice
        let from_description = run.steps.is_empty() && !steps.is_empty();
        let (recorded, updated_at, sent_at) = match row {
            Some((data, at, sent)) => (serde_json::from_value(data).ok(), Some(at), sent),
            None => (None, None, None),
        };
        // the start: what Xray has now
        let start = Recorded {
            status: ran(&run.status).to_string(),
            comment: if steps_writable(&run) {
                run.comment.clone()
            } else {
                without_step_lines(&run.comment)
            },
            steps: steps
                .iter()
                .map(|s| RecordedStep {
                    status: ran(&s.status).to_string(),
                    note: s.comment.clone(),
                })
                .collect(),
            base: run.status.clone(),
            steps_id: steps_id(&steps),
            defects: vec![],
        };
        let recorded: Option<Recorded> = recorded;
        let outdated = recorded
            .as_ref()
            .is_some_and(|r| r.steps_id != start.steps_id);
        Ok(json!({
            "test": test,
            "summary": issue.summary,
            "description": if from_description { "" } else { issue.description.trim() },
            "scenario": run.scenario,
            "preconditions": pre.as_ref().ok(),
            "preconditions_error": pre.as_ref().err().map(|e| format!("{e:#}")),
            "steps": steps.iter().map(|s| json!({
                "action": s.action, "data": s.data, "expected": s.expected,
            })).collect::<Vec<_>>(),
            "steps_writable": steps_writable(&run),
            "iterations": run.iterations,
            "status": run.status,
            "kind": run_kind(&run.status),
            "start": start,
            "recorded": recorded,
            // the test's steps are not those it was recorded with
            "outdated": outdated,
            "updated_at": updated_at,
            "sent_at": sent_at,
            "files": self.store.run_files(project, exec, test)?,
        }))
    }

    /// Send the recorded results of `tests` to Xray, one after the other. A test whose result
    /// was changed in Xray since it was opened is left alone, unless it is in `replace`.
    pub async fn send_results(
        &self,
        project: &str,
        exec: &str,
        tests: &[String],
        replace: &[String],
    ) -> Result<Value> {
        let recorded = self.store.run_results(project, exec)?;
        if self.s.dry_run {
            let ready = |t: &&String| {
                let status = recorded.get(*t).map(|r| r.0["status"].clone());
                status.is_some_and(|s| s.as_str().is_some_and(|s| !s.is_empty()))
            };
            return Ok(json!({"dry_run": true, "tests": tests.iter().filter(ready).count()}));
        }
        let _writing = self.store.begin_write(project, "sending test results")?;
        let todo = self.jira.run_statuses().await?.todo;
        let mut out = vec![];
        for test in tests {
            let sent = match recorded.get(test) {
                Some(row) => {
                    let replace = replace.contains(test);
                    self.send_result(project, exec, test, row, replace, &todo)
                        .await
                }
                None => Err(anyhow::anyhow!("nothing is recorded for this test")),
            };
            out.push(match sent {
                Ok(v) => v,
                Err(e) => json!({"test": test, "error": format!("{e:#}")}),
            });
        }
        Ok(json!({ "results": out }))
    }

    async fn send_result(
        &self,
        project: &str,
        exec: &str,
        test: &str,
        row: &RecordedRow,
        replace: bool,
        todo: &str,
    ) -> Result<Value> {
        let mut r: Recorded = serde_json::from_value(row.0.clone())?;
        if r.status.is_empty() {
            bail!("the test has no result yet");
        }
        let (run, steps) = self.run_with_steps(exec, test).await?;
        if steps_id(&steps) != r.steps_id {
            bail!("the steps of the test were changed since it was run. Open it and check the result against the new steps");
        }
        // somebody else's result (the same result: an earlier attempt that got through)
        if run.status != r.base && run.status != r.status && !replace {
            return Ok(json!({
                "test": test, "changed": run.status, "kind": run_kind(&run.status),
                "was": r.base, "status": r.status,
            }));
        }
        let update = update_for(&run, &r, todo);
        self.jira.save_run(exec, test, &run, &update).await?;
        // written: from here on problems are only warnings
        let mut warnings: Vec<String> = vec![];
        match self.jira.run_detail(exec, test).await {
            Ok(Some(now)) if now.status != r.status => warnings.push(format!(
                "Xray shows the result {} instead of {}",
                now.status, r.status
            )),
            _ => {}
        }
        r.base = r.status.clone();
        let kept = serde_json::to_value(&r)?;
        self.store
            .run_result_sent(project, exec, test, &row.0, &kept)?;
        let mut files = 0;
        for f in self.store.run_files(project, exec, test)? {
            if f.sent_at.is_some() {
                continue;
            }
            let Some(file) = self.store.run_file(project, f.id)? else {
                continue;
            };
            match self.jira.add_evidence(exec, test, &run, &file).await {
                Ok(()) => {
                    files += 1;
                    self.store.run_file_sent(f.id)?;
                }
                Err(e) => warnings.push(format!("{} was not added: {e:#}", f.name)),
            }
        }
        Ok(json!({
            "test": test, "ok": true, "status": r.status, "kind": run_kind(&r.status),
            "files": files, "warnings": warnings,
        }))
    }

    /// Attach a file to an issue in Jira.
    pub async fn attach_file(&self, project: &str, issue: &str, file: &NewFile) -> Result<Value> {
        if self.s.dry_run {
            return Ok(json!({"dry_run": true, "name": file.name}));
        }
        let _writing = self.store.begin_write(project, "attaching a file")?;
        self.jira.attach(issue, file).await?;
        Ok(json!({"attached": file.name, "issue": issue}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: &str, status: &str, comment: &str) -> RunStep {
        RunStep {
            id: id.into(),
            action: format!("do {id}"),
            status: status.into(),
            comment: comment.into(),
            ..Default::default()
        }
    }
    fn rec(status: &str, note: &str) -> RecordedStep {
        RecordedStep {
            status: status.into(),
            note: note.into(),
        }
    }

    #[test]
    fn only_what_differs_is_written() {
        let run = RunDetail {
            id: "9".into(),
            status: "FAIL".into(),
            comment: "first run".into(),
            steps: vec![
                step("1", "PASS", ""),
                step("2", "FAIL", "total is wrong"),
                step("3", "TODO", ""),
                step("4", "PASS", ""),
            ],
            ..Default::default()
        };
        let r = Recorded {
            status: "PASS".into(),
            comment: "first run".into(),
            steps: vec![rec("PASS", ""), rec("PASS", ""), rec("", ""), rec("", "")],
            ..Default::default()
        };
        let u = update_for(&run, &r, "TODO");
        assert_eq!(u.comment, None);
        // step 2 passes now and its old comment goes; step 4 was not run this time
        let ids: Vec<_> = u
            .steps
            .iter()
            .map(|s| (s.id.as_str(), s.status.as_str(), s.comment.as_deref()))
            .collect();
        assert_eq!(ids, [("2", "PASS", Some("")), ("4", "TODO", None)]);
    }

    #[test]
    fn a_run_without_steps_gets_them_in_its_comment() {
        let run = RunDetail {
            comment: "on staging\nStep 1: FAIL: no answer".into(),
            ..Default::default()
        };
        let r = Recorded {
            status: "FAIL".into(),
            comment: without_step_lines(&run.comment),
            steps: vec![rec("PASS", ""), rec("FAIL", " no mail "), rec("", "")],
            ..Default::default()
        };
        let u = update_for(&run, &r, "TODO");
        assert!(u.steps.is_empty());
        assert_eq!(
            u.comment.as_deref(),
            Some("on staging\nStep 1: PASS\nStep 2: FAIL: no mail")
        );
        // several iterations: Xray takes no results on the steps either
        let many = RunDetail {
            steps: vec![step("1", "TODO", ""); 3],
            iterations: 2,
            ..run
        };
        assert!(update_for(&many, &r, "TODO").steps.is_empty());
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(
            file_name("C:\\tmp\\ekran görüntüsü.png"),
            "ekran görüntüsü.png"
        );
        assert_eq!(file_name("../../etc/passwd"), "passwd");
        assert_eq!(file_name("a\"b\r\n.log"), "a_b__.log");
        assert_eq!(file_name(" .. "), "file");
        let long = file_name(&format!("{}.png", "x".repeat(400)));
        assert!(long.ends_with(".png") && long.len() == 150);
        assert_eq!(mime_of("Trace.HAR"), "application/json");
        assert!(new_file("a.txt", vec![], None).is_err());
        assert!(new_file("a.txt", vec![1], Some(0)).is_err());
        let e = new_file("a.txt", vec![1; 2_000_000], Some(1_000_000)).unwrap_err();
        assert_eq!(e.to_string(), "a.txt is too large (1.9 MB; at most 1.0 MB)");
    }
}
