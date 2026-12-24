//! Progress of a running analysis, polled by the UI.
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::limits::{Meter, Totals};
use crate::sync::Locked;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Running,
    Done,
    Failed,
    Cancelled,
    /// Stopped at the token budget; finished stories are kept for the next run.
    LimitReached,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    #[default]
    Fetch,
    Brief,
    Embed,
    Analyse,
    Drafts,
    /// Field review: checking components, priority, severity, labels and links.
    Review,
    /// NCR verification: checking resolved non-conformance reports.
    Verify,
    /// Test sets: grouping tests into suggested sets.
    Group,
    /// Missing stories: naming groups of evidence and checking epics.
    Stories,
    Specs,
    /// Questions for the team after an analysis.
    Questions,
    PlanGroup,
    PlanStories,
    PlanTests,
    PlanJourneys,
    StandardRead,
    StandardRules,
    StandardFigures,
    StandardWhole,
    StandardAi,
    StandardAspects,
    /// Portfolio: the requirements of projects with the capabilities of products.
    Compare,
    /// Portfolio: the capability groups of products.
    Groups,
    /// Portfolio: tests for the deltas of a project.
    DeltaTests,
    Create,
    Finished,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Fetch => "Reading stories and tests from Jira",
            Stage::Brief => "Learning the project",
            Stage::Embed => "Matching tests with the embedding model",
            Stage::Analyse => "Analysing stories",
            Stage::Drafts => "Checking drafts for duplicates and saving them",
            Stage::Review => "Checking components, priority, severity, labels and test links",
            Stage::Verify => "Checking resolved non-conformance reports",
            Stage::Group => "Grouping tests into sets",
            Stage::Stories => "Identifying behaviour without a story",
            Stage::Specs => "Checking the requirements against the stories",
            Stage::Questions => "Writing down what to ask the team",
            Stage::PlanGroup => "Grouping the requirements into stories",
            Stage::PlanStories => "Writing the stories",
            Stage::PlanTests => "Designing tests for the stories",
            Stage::PlanJourneys => "Designing end-to-end tests",
            Stage::StandardRead => "Reading the standard",
            Stage::StandardRules => "Designing tests from tables and limits",
            Stage::StandardFigures => "Reading the figures",
            Stage::StandardWhole => "Reading what the standard is about",
            Stage::StandardAi => "Designing tests from the written rules",
            Stage::StandardAspects => "Designing tests for the standard as a whole",
            Stage::Compare => "Comparing requirements with capabilities",
            Stage::Groups => "Grouping capabilities",
            Stage::DeltaTests => "Designing tests for the requirements",
            Stage::Create => "Creating in Jira",
            Stage::Finished => "Finished",
        }
    }
}

/// How long one step of a run took, and what the AI did in it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StepTime {
    pub stage: Stage,
    pub label: &'static str,
    /// Seconds the step took (so far, while it runs).
    pub secs: f64,
    pub done: bool,
    /// AI answers received in the step, the time spent waiting for them (added up; parallel
    /// requests overlap) and the tokens the AI wrote.
    pub ai_requests: u64,
    pub ai_ms: u64,
    pub output_tokens: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    pub project: String,
    pub state: State,
    pub stage: Stage,
    pub stage_label: &'static str,
    /// Stories finished (analysed now or re-used), out of `total`.
    pub done: usize,
    pub total: usize,
    /// Stories whose result was re-used from an earlier run.
    pub reused: usize,
    /// Stories the AI could not analyse in this run.
    pub failed: usize,
    /// The run includes the embedding step (an embedding model is set).
    pub embeddings: bool,
    /// Stories this run sends to the light model.
    pub light_stories: usize,
    pub elapsed_s: u64,
    /// Estimated seconds left in the analysis step, once there is something to go by.
    pub eta_s: Option<u64>,
    pub error: Option<String>,
    /// Information for the user, e.g. why an automatic run paused.
    pub note: Option<String>,
    /// Started by the scheduler (not by a click).
    pub automatic: bool,
    /// What of the project it works on: the id of a specification document. Empty: all of it.
    pub about: String,
    pub started_at: String,
    /// AI tokens used by this run so far.
    pub tokens: Totals,
    /// Token budget of this run (0 = none).
    pub token_budget: u64,
    /// Rough estimate of the tokens the stories still to analyse will need.
    pub tokens_estimate: Option<u64>,
    /// The AI gateway is busy (rate limit / overloaded): seconds until requests continue.
    pub busy_wait_s: Option<u64>,
    /// After hitting the gateway's limit the app slowed down to this many requests per minute.
    pub slowed_rpm: Option<u32>,
    /// The steps so far and how long each took.
    pub steps: Vec<StepTime>,
    /// What was counted on the way
    pub facts: Vec<Fact>,
    /// What is unusual about the result, once it has ended
    pub findings: Vec<crate::diagnostics::Finding>,
}

/// Something a job counted, such as the stories it read. The words are the app's own: numbers can
/// be shared, texts of the project cannot.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Fact {
    /// The part of the work it belongs to
    pub of: &'static str,
    pub what: &'static str,
    pub n: usize,
}

/// How a result came about for one of the things a job looked at.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Trail {
    /// Which one: an issue, or a requirement of a document
    pub key: String,
    /// What happened, in words of the app
    pub path: String,
    /// The numbers behind it, in words of the app
    pub detail: String,
}

/// Trails that are kept of a job.
const MOST_TRAILS: usize = 5000;

/// What a job notes about its own work.
#[derive(Default)]
struct Notebook {
    job: u64,
    facts: Mutex<Vec<Fact>>,
    trails: Mutex<Vec<Trail>>,
}

/// The running step: which, since when, and the AI totals when it started.
type RunningStep = (Stage, Instant, Totals);

/// The job was cancelled by the user.
#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("analysis cancelled")
    }
}
impl std::error::Error for Cancelled {}

tokio::task_local! {
    /// Whether the user cancelled the job this work belongs to.
    static STOP: Arc<AtomicBool>;
    static NOTEBOOK: Arc<Notebook>;
}

/// The job this work belongs to: its number, 0 for none.
pub fn job_now() -> u64 {
    NOTEBOOK.try_with(|n| n.job).unwrap_or(0)
}

/// The job counted `n` of something. The same words again add up.
pub fn count(of: &'static str, what: &'static str, n: usize) {
    let _ = NOTEBOOK.try_with(|b| {
        let mut all = b.facts.locked();
        match all.iter_mut().find(|f| f.of == of && f.what == what) {
            Some(f) => f.n += n,
            None => all.push(Fact { of, what, n }),
        }
    });
}

/// How the job came to a result about one thing.
pub fn trail(t: Trail) {
    let _ = NOTEBOOK.try_with(|b| {
        let mut all = b.trails.locked();
        if all.len() < MOST_TRAILS {
            all.push(t);
        }
    });
}

/// The work of the job `t`: its requests to the AI end when the user cancels it.
pub async fn job<F: Future>(t: &Tracker, work: F) -> F::Output {
    let work = NOTEBOOK.scope(t.notebook.clone(), work);
    STOP.scope(t.cancel.clone(), work).await
}

/// `work`, which changes nothing, unless the user cancels the job in the meantime.
pub async fn or_cancelled<T>(work: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    let Ok(stop) = STOP.try_with(Arc::clone) else {
        return work.await;
    };
    let cancelled = async {
        while !stop.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::select! {
        r = work => r,
        _ = cancelled => Err(Cancelled.into()),
    }
}

/// Shared between the analysis task and the API.
pub struct Tracker {
    snap: Mutex<Snapshot>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// When the analysis step started and how many stories were then already done (re-used).
    analyse_start: Mutex<Option<(Instant, usize)>>,
    /// Usage counters of the AI backend and their values when the run started.
    meter: Mutex<Option<(std::sync::Arc<Meter>, Totals)>>,
    limit_hit: AtomicBool,
    /// The steps: finished ones with their time, the running one with when it started and the
    /// AI totals then.
    steps: Mutex<(Vec<StepTime>, Option<RunningStep>)>,
    /// Told once, when the job has ended.
    on_end: Mutex<Vec<OnEnd>>,
    notebook: Arc<Notebook>,
}

type OnEnd = Box<dyn FnOnce(&Snapshot) + Send>;

/// Numbers of jobs: the time they started in milliseconds, so they are not used twice.
fn next_job() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = jiff::Timestamp::now().as_millisecond().max(1) as u64;
    let last = LAST.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |l| {
        Some(now.max(l + 1))
    });
    now.max(last.unwrap_or(0) + 1)
}

impl Tracker {
    pub fn new(project: &str) -> Self {
        Self {
            snap: Mutex::new(Snapshot {
                project: project.into(),
                stage_label: Stage::Fetch.label(),
                started_at: crate::dates::stamp(),
                ..Default::default()
            }),
            cancel: Default::default(),
            started: Instant::now(),
            analyse_start: Mutex::new(None),
            meter: Mutex::new(None),
            limit_hit: AtomicBool::new(false),
            steps: Mutex::new((Vec::new(), None)),
            on_end: Mutex::new(Vec::new()),
            notebook: Arc::new(Notebook {
                job: next_job(),
                ..Default::default()
            }),
        }
    }

    /// Call `f` when the job has ended.
    pub fn when_ended(&self, f: impl FnOnce(&Snapshot) + Send + 'static) {
        self.on_end.locked().push(Box::new(f));
    }

    /// The number of the job, see [`job_now`].
    pub fn job(&self) -> u64 {
        self.notebook.job
    }

    /// How the results came about, see [`trail`]. They are handed out once.
    pub fn take_trails(&self) -> Vec<Trail> {
        std::mem::take(&mut self.notebook.trails.locked())
    }

    fn step_time(
        stage: Stage,
        since: Instant,
        base: &Totals,
        now: &Totals,
        done: bool,
    ) -> StepTime {
        let d = now.since(base);
        StepTime {
            stage,
            label: stage.label(),
            secs: (since.elapsed().as_secs_f64() * 10.0).round() / 10.0,
            done,
            ai_requests: d.requests,
            ai_ms: d.ai_ms,
            output_tokens: d.output_tokens,
        }
    }

    /// Ends the running step (if any) and starts `next` (none: Finished).
    fn next_step(&self, next: Option<Stage>) {
        let now = self.tokens();
        let mut st = self.steps.locked();
        if let Some((stage, since, base)) = st.1.take() {
            if next == Some(stage) {
                st.1 = Some((stage, since, base));
                return;
            }
            st.0.push(Self::step_time(stage, since, &base, &now, true));
        }
        st.1 = next.map(|s| (s, Instant::now(), now));
    }

    /// Seconds since the run started.
    pub fn elapsed_s(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// The steps so far, the running one included.
    pub fn steps(&self) -> Vec<StepTime> {
        let now = self.tokens();
        let st = self.steps.locked();
        let mut out = st.0.clone();
        if let Some((stage, since, base)) = &st.1 {
            out.push(Self::step_time(*stage, *since, base, &now, false));
        }
        out
    }

    /// Count this run's tokens from `meter`, against `budget` (0 = none).
    pub fn attach_meter(&self, meter: Option<std::sync::Arc<Meter>>, budget: u64) {
        *self.meter.locked() = meter.map(|m| {
            let base = m.totals();
            (m, base)
        });
        self.snap.locked().token_budget = budget;
    }

    /// Tokens used by this run so far.
    pub fn tokens(&self) -> Totals {
        match &*self.meter.locked() {
            Some((m, base)) => m.totals().since(base),
            None => Totals::default(),
        }
    }

    /// True once the token budget is used up (and remembers it).
    pub fn over_budget(&self) -> bool {
        let budget = self.snap.locked().token_budget;
        if budget > 0 && self.tokens().total() >= budget {
            self.limit_hit.store(true, Ordering::Relaxed);
        }
        self.limit_hit.load(Ordering::Relaxed)
    }

    pub fn set_estimate(&self, tokens: u64) {
        self.snap.locked().tokens_estimate = Some(tokens);
    }

    pub fn snapshot(&self) -> Snapshot {
        let tokens = self.tokens();
        let mut s = self.snap.locked().clone();
        s.facts = self.notebook.facts.locked().clone();
        if s.state == State::Running {
            s.tokens = tokens;
            if let Some((m, _)) = self.meter.locked().as_ref() {
                s.busy_wait_s = m.paused_for();
                s.slowed_rpm = m.slowed_rpm();
            }
        }
        if s.state == State::Running {
            s.elapsed_s = self.started.elapsed().as_secs();
            s.eta_s = self.eta(&s);
            s.steps = self.steps();
        }
        s
    }

    fn eta(&self, s: &Snapshot) -> Option<u64> {
        let (t0, base) = (*self.analyse_start.locked())?;
        let analysed = s.done.saturating_sub(base);
        if s.stage != Stage::Analyse || analysed == 0 {
            return None;
        }
        let per_story = t0.elapsed().as_secs_f64() / analysed as f64;
        Some((per_story * s.total.saturating_sub(s.done) as f64).ceil() as u64)
    }

    pub fn stage(&self, stage: Stage) {
        self.next_step((stage != Stage::Finished).then_some(stage));
        let mut s = self.snap.locked();
        s.stage = stage;
        s.stage_label = stage.label();
        if stage == Stage::Analyse {
            *self.analyse_start.locked() = Some((Instant::now(), s.done));
        }
    }

    pub fn uses_embeddings(&self, yes: bool) {
        self.snap.locked().embeddings = yes;
    }

    pub fn set_about(&self, what: &str) {
        self.snap.locked().about = what.to_string();
    }

    pub fn about(&self) -> String {
        self.snap.locked().about.clone()
    }

    pub fn set_total(&self, total: usize) {
        self.snap.locked().total = total;
    }

    pub fn set_done(&self, done: usize) {
        self.snap.locked().done = done;
    }

    /// Stories re-used from an earlier run (counted as done).
    pub fn light_stories(&self, n: usize) {
        self.snap.locked().light_stories = n;
    }

    pub fn reused(&self, n: usize) {
        let mut s = self.snap.locked();
        s.reused += n;
        s.done += n;
    }

    /// A batch came back: `ok` stories analysed, `failed` not.
    pub fn batch_done(&self, ok: usize, failed: usize) {
        // what a cancelled job did not get to has not failed
        let failed = if self.cancelled() { 0 } else { failed };
        let mut s = self.snap.locked();
        s.done += ok + failed;
        s.failed += failed;
    }

    pub fn finish(&self, state: State, error: Option<String>) {
        self.next_step(None);
        let steps = self.steps();
        let mut s = self.snap.locked().clone();
        s.facts = self.notebook.facts.locked().clone();
        s.steps = steps;
        s.state = state;
        s.error = error;
        s.elapsed_s = self.started.elapsed().as_secs();
        s.eta_s = None;
        s.tokens = self.tokens();
        if state == State::Done {
            s.stage = Stage::Finished;
            s.stage_label = Stage::Finished.label();
        }
        let told = std::mem::take(&mut *self.on_end.locked());
        for f in told {
            f(&s);
        }
        // who sees that it has ended sees also what came of it
        let mut now = self.snap.locked();
        s.findings = std::mem::take(&mut now.findings);
        *now = s;
    }

    pub fn set_findings(&self, all: Vec<crate::diagnostics::Finding>) {
        self.snap.locked().findings = all;
    }

    pub fn set_note(&self, note: &str) {
        self.snap.locked().note = Some(note.into());
    }

    pub fn set_automatic(&self) {
        self.snap.locked().automatic = true;
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn running(&self) -> bool {
        self.snap.locked().state == State::Running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_step_is_timed_once() {
        let t = Tracker::new("P");
        t.stage(Stage::Fetch);
        t.stage(Stage::Fetch); // the same step again goes on
        t.stage(Stage::Analyse);
        let running = t.snapshot().steps;
        assert_eq!(running.len(), 2);
        assert!(running[0].done && !running[1].done);
        t.finish(State::Done, None);
        let steps = t.snapshot().steps;
        assert_eq!(
            steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
            vec![Stage::Fetch, Stage::Analyse]
        );
        assert!(steps.iter().all(|s| s.done && s.secs >= 0.0));
        assert_eq!(steps[1].label, "Analysing stories");
    }

    #[tokio::test]
    async fn a_job_notes_what_it_counts() {
        let (a, b) = (Tracker::new("A"), Tracker::new("B"));
        assert!(a.job() > 0 && b.job() > a.job());
        count("Jira", "Stories", 5); // outside of a job: nobody asks for it
        assert_eq!(job_now(), 0);
        let of = job(&a, async {
            count("Jira", "Stories", 5);
            count("Jira", "Stories", 2);
            count("Jira", "Tests", 0);
            trail(Trail {
                key: "A-1".into(),
                ..Default::default()
            });
            job_now()
        });
        assert_eq!(of.await, a.job());
        let facts = a.snapshot().facts;
        let n: Vec<_> = facts.iter().map(|f| (f.what, f.n)).collect();
        assert_eq!(n, [("Stories", 7), ("Tests", 0)]);
        assert!(b.snapshot().facts.is_empty());
        assert_eq!(a.take_trails().len(), 1);
        assert!(a.take_trails().is_empty());
    }
}
