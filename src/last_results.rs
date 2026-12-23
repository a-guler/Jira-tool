//! The last result of each test, wherever it was run.
//!
//! The project's recent test executions show most results at once, but not all: a test can be run
//! in an older execution, or in one of another Jira project. So Xray is asked for its own status
//! of the tests a page is about. Where that says something else, it counts; for a failed test the
//! runs are read as well, as the pages show in which execution it failed.
use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, StreamExt};

use crate::analyzer::Analyzer;
use crate::jira::JiraApi;
use crate::release::{is_result, LastRun};
use crate::run_status::kind;

/// Tests asked for their status in one request (Xray sends their steps along).
pub const STATUS_CHUNK: usize = 50;
/// Failed tests whose runs are read one by one; Xray's own status stands for any beyond.
const MAX_RUN_READS: usize = 60;
/// Other Jira projects whose test executions are read where Xray does not tell a test's status.
const MOST_OTHERS: usize = 3;

type Last = BTreeMap<String, LastRun>;

/// The project a key belongs to.
pub fn project_of(key: &str) -> &str {
    key.rsplit_once('-').map_or(key, |(p, _)| p)
}

/// The last of a test's runs that has a result: by its day; without days, the first one listed of
/// the newest execution.
fn last_of(runs: Vec<LastRun>) -> Option<LastRun> {
    let number = |k: &str| k.rsplit('-').next().and_then(|n| n.parse::<u64>().ok());
    let with = runs.into_iter().filter(|r| is_result(&r.status));
    with.max_by(|a, b| {
        a.day
            .cmp(&b.day)
            .then_with(|| number(&a.execution).cmp(&number(&b.execution)))
    })
}

/// Xray's own status of each of these tests. None: it does not tell.
pub async fn xray_statuses(
    jira: &dyn JiraApi,
    tests: &[String],
) -> Option<BTreeMap<String, String>> {
    let read = tests.chunks(STATUS_CHUNK).map(|c| jira.test_statuses(c));
    // a few at a time
    let read: Vec<_> = read.collect();
    let mut answers = stream::iter(read).buffer_unordered(3);
    let mut out = None;
    while let Some(r) = answers.next().await {
        match r {
            Ok(Some(l)) => out.get_or_insert_with(BTreeMap::new).extend(l),
            Ok(None) => {}
            Err(e) => tracing::warn!("status of tests not read: {e:#}"),
        }
    }
    out.filter(|m| !m.is_empty())
}

impl Analyzer {
    /// The last result of the tests of a project: of all its recent executions, and of the tests
    /// in `wanted` wherever they were run. With a note about what could not be read.
    pub async fn last_results(&self, project: &str, wanted: &[String]) -> (Last, Option<String>) {
        let recent = self.recent_execution_runs(project, "").await;
        let mut last = recent.last();
        let wanted: BTreeSet<&String> = wanted.iter().collect();
        let wanted: Vec<String> = wanted.into_iter().cloned().collect();
        match xray_statuses(self.jira.as_ref(), &wanted).await {
            Some(theirs) => self.agree(project, &mut last, theirs).await,
            None => self.look_elsewhere(project, &mut last, &wanted).await,
        }
        (last, recent.note)
    }

    /// Where Xray's status of a test says something else than the executions read, it counts.
    async fn agree(&self, project: &str, last: &mut Last, theirs: BTreeMap<String, String>) {
        let open = |(t, status): &(String, String)| match last.get(t) {
            _ if !is_result(status) => false,
            None => true,
            // a test of another project was run for this one here: that is its result here
            Some(_) if project_of(t) != project => false,
            Some(l) => kind(&l.status) != kind(status),
        };
        let open = theirs.into_iter().filter(open);
        let (mut bad, mut rest): (Vec<_>, Vec<_>) = open.partition(|(_, s)| kind(s) == "fail");
        rest.extend(bad.split_off(bad.len().min(MAX_RUN_READS)));
        let read = bad.into_iter().map(|(t, status)| async move {
            let runs = self.jira.runs_of_test(&t).await.unwrap_or_else(|e| {
                tracing::warn!("runs of {t} not read: {e:#}");
                None
            });
            (t, status, runs.and_then(last_of))
        });
        let read: Vec<_> = read.collect();
        let read: Vec<_> = stream::iter(read).buffer_unordered(6).collect().await;
        for (t, status, run) in read {
            let run = run.unwrap_or(LastRun {
                status,
                ..Default::default()
            });
            last.insert(t, run);
        }
        for (t, status) in rest {
            let run = LastRun {
                status,
                ..Default::default()
            };
            last.insert(t, run);
        }
    }

    /// Without Xray's own status: tests of other Jira projects are often run there.
    async fn look_elsewhere(&self, project: &str, last: &mut Last, wanted: &[String]) {
        let mut others: BTreeMap<&str, usize> = BTreeMap::new();
        for t in wanted.iter().filter(|t| !last.contains_key(*t)) {
            if project_of(t) != project {
                *others.entry(project_of(t)).or_default() += 1;
            }
        }
        let mut others: Vec<(&str, usize)> = others.into_iter().collect();
        others.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        others.truncate(MOST_OTHERS);
        let there = others
            .iter()
            .map(|(p, _)| self.recent_execution_runs(p, ""));
        for r in futures::future::join_all(there).await {
            for (t, run) in r.last() {
                last.entry(t).or_insert(run);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_run_is_the_one_of_the_last_day() {
        let run = |status: &str, execution: &str, day: &str| LastRun {
            status: status.into(),
            execution: execution.into(),
            day: day.into(),
        };
        let l = last_of(vec![
            run("FAIL", "A-20", "2026-03-01"),
            run("PASS", "A-9", "2026-04-01"),
            run("TODO", "A-30", ""),
        ]);
        assert_eq!(l.unwrap().execution, "A-9");
        // without days, or on the same one: the newer execution
        let l = last_of(vec![run("FAIL", "A-9", ""), run("PASS", "A-20", "")]);
        assert_eq!(l.unwrap().status, "PASS");
        assert!(last_of(vec![run("TODO", "A-1", "")]).is_none());
    }
}
