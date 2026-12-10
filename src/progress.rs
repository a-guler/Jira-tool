//! Progress of a running analysis, polled by the UI.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Running,
    Done,
    Failed,
    Cancelled,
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
            Stage::Finished => "Finished",
        }
    }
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
    pub elapsed_s: u64,
    /// Estimated seconds left in the analysis step, once there is something to go by.
    pub eta_s: Option<u64>,
    pub error: Option<String>,
    pub started_at: String,
}

/// Shared between the analysis task and the API.
pub struct Tracker {
    snap: Mutex<Snapshot>,
    cancel: AtomicBool,
    started: Instant,
    /// When the analysis step started and how many stories were then already done (re-used).
    analyse_start: Mutex<Option<(Instant, usize)>>,
}

impl Tracker {
    pub fn new(project: &str) -> Self {
        Self {
            snap: Mutex::new(Snapshot {
                project: project.into(),
                stage_label: Stage::Fetch.label(),
                started_at: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                ..Default::default()
            }),
            cancel: AtomicBool::new(false),
            started: Instant::now(),
            analyse_start: Mutex::new(None),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut s = self.snap.lock().unwrap().clone();
        if s.state == State::Running {
            s.elapsed_s = self.started.elapsed().as_secs();
            s.eta_s = self.eta(&s);
        }
        s
    }

    fn eta(&self, s: &Snapshot) -> Option<u64> {
        let (t0, base) = (*self.analyse_start.lock().unwrap())?;
        let analysed = s.done.saturating_sub(base);
        if s.stage != Stage::Analyse || analysed == 0 {
            return None;
        }
        let per_story = t0.elapsed().as_secs_f64() / analysed as f64;
        Some((per_story * s.total.saturating_sub(s.done) as f64).ceil() as u64)
    }

    pub fn stage(&self, stage: Stage) {
        let mut s = self.snap.lock().unwrap();
        s.stage = stage;
        s.stage_label = stage.label();
        if stage == Stage::Analyse {
            *self.analyse_start.lock().unwrap() = Some((Instant::now(), s.done));
        }
    }

    pub fn uses_embeddings(&self, yes: bool) {
        self.snap.lock().unwrap().embeddings = yes;
    }

    pub fn set_total(&self, total: usize) {
        self.snap.lock().unwrap().total = total;
    }

    /// Stories re-used from an earlier run (counted as done).
    pub fn reused(&self, n: usize) {
        let mut s = self.snap.lock().unwrap();
        s.reused += n;
        s.done += n;
    }

    /// A batch came back: `ok` stories analysed, `failed` not.
    pub fn batch_done(&self, ok: usize, failed: usize) {
        let mut s = self.snap.lock().unwrap();
        s.done += ok + failed;
        s.failed += failed;
    }

    pub fn finish(&self, state: State, error: Option<String>) {
        let mut s = self.snap.lock().unwrap();
        s.state = state;
        s.error = error;
        s.elapsed_s = self.started.elapsed().as_secs();
        s.eta_s = None;
        if state == State::Done {
            s.stage = Stage::Finished;
            s.stage_label = Stage::Finished.label();
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn running(&self) -> bool {
        self.snap.lock().unwrap().state == State::Running
    }
}
