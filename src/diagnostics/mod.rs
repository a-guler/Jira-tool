//! Whether the app works as it should: what each longer task did, step by step, what is unusual
//! about its result, and what went wrong. A report of it can be given to the developer; it holds
//! no texts of the user's projects ([`report`]).
pub mod log;
pub mod plain;
pub mod report;

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::limits::Totals;
use crate::progress::{Snapshot, State, Trail};
use crate::store::Store;

/// Where the last tasks are kept, and how the results of the last ones came about.
const RUNS_KEY: &str = "diagnostics:runs";
const TRAILS_KEY: &str = "diagnostics:trails";
/// Tasks that are kept.
const KEEP: usize = 40;
/// Different problems that are kept of a task.
const PROBLEMS: usize = 30;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Step {
    pub label: String,
    pub secs: f64,
    pub ai_requests: u64,
    pub ai_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counted {
    pub of: String,
    pub what: String,
    pub n: usize,
}

/// The same line of the log, `n` times. Numbers and keys in it may differ.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Problem {
    pub level: String,
    pub place: String,
    /// The request of the page it came from, if one
    pub during: String,
    /// The first of them
    pub text: String,
    pub n: usize,
    /// When the last one was
    pub at: String,
}

/// A task that has ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    pub id: u64,
    /// The version of the app
    pub version: String,
    /// What kind of task: "portfolio"
    pub job: String,
    /// Which one of that kind: "compare"
    pub about: String,
    pub project: String,
    pub automatic: bool,
    pub at: String,
    pub secs: u64,
    pub state: State,
    /// The step it was in at the end
    pub stage: String,
    pub error: Option<String>,
    pub note: Option<String>,
    pub total: usize,
    pub done: usize,
    pub reused: usize,
    pub failed: usize,
    pub tokens: Totals,
    pub steps: Vec<Step>,
    pub facts: Vec<Counted>,
    pub problems: Vec<Problem>,
}

/// What a kind of task is called.
fn name(job: &str, about: &str) -> &'static str {
    match (job, about) {
        ("portfolio", "read") => "Reading products and projects",
        ("portfolio", "groups") => "Capability groups",
        ("portfolio", "tests") => "Test drafts for requirements",
        _ => crate::notices::job_name(job).map_or("Task", |n| n.0),
    }
}

/// How serious a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// It is as it should be, and good to know
    Info,
    /// It worked, with less than expected
    Note,
    Bad,
}

/// Something about a task that a person should know.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    pub level: Level,
    pub text: String,
    /// What to do about it
    pub hint: &'static str,
}

impl Run {
    pub fn of(s: &Snapshot, id: u64, lines: &[log::Line]) -> Self {
        let (job, project) = match s.project.split_once(':') {
            Some((job, project)) => (job, project),
            None => ("analysis", s.project.as_str()),
        };
        let step = |x: &crate::progress::StepTime| Step {
            label: x.label.into(),
            secs: x.secs,
            ai_requests: x.ai_requests,
            ai_ms: x.ai_ms,
        };
        let fact = |f: &crate::progress::Fact| Counted {
            of: f.of.into(),
            what: f.what.into(),
            n: f.n,
        };
        Self {
            id,
            version: env!("CARGO_PKG_VERSION").into(),
            job: job.into(),
            about: s.about.clone(),
            project: project.into(),
            automatic: s.automatic,
            at: s.started_at.clone(),
            secs: s.elapsed_s,
            state: s.state,
            stage: s.stage_label.into(),
            error: s.error.clone(),
            note: s.note.clone().filter(|n| !n.is_empty()),
            total: s.total,
            done: s.done,
            reused: s.reused,
            failed: s.failed,
            tokens: s.tokens,
            steps: s.steps.iter().map(step).collect(),
            facts: s.facts.iter().map(fact).collect(),
            problems: problems(lines.iter().filter(|l| l.job == id && l.is_problem())),
        }
    }

    pub fn name(&self) -> &'static str {
        name(&self.job, &self.about)
    }

    /// The numbers by the part of the work they belong to.
    pub fn counted(&self) -> Vec<(&str, Vec<&Counted>)> {
        let mut out: Vec<(&str, Vec<&Counted>)> = Vec::new();
        for f in &self.facts {
            match out.iter_mut().find(|(of, _)| *of == f.of) {
                Some((_, all)) => all.push(f),
                None => out.push((&f.of, vec![f])),
            }
        }
        out
    }

    fn n(&self, of: &str, what: &str) -> Option<usize> {
        let mut all = self.facts.iter();
        all.find(|f| f.of == of && f.what == what).map(|f| f.n)
    }

    /// What is unusual about the task, the worst first.
    pub fn findings(&self) -> Vec<Finding> {
        let mut out: Vec<Finding> = Vec::new();
        let mut say = |level, text: String, hint| out.push(Finding { level, text, hint });
        use Level::*;
        match self.state {
            State::Failed => say(
                Bad,
                format!("Stopped with an error in the step \"{}\".", self.stage),
                "",
            ),
            State::Cancelled => say(
                Note,
                "Cancelled before it was finished. Results until then are kept.".into(),
                "",
            ),
            State::LimitReached => say(
                Note,
                "Stopped at the token budget.".into(),
                "The budget is set under Settings → Speed and limits.",
            ),
            _ => {}
        }
        let t = &self.tokens;
        let answers = t.requests + t.failed_requests;
        if t.failed_requests > 0 {
            let (n, bad) = (t.failed_requests, t.failed_requests * 5 >= answers);
            say(
                if bad { Bad } else { Note },
                format!("AI requests without an answer: {n} of {answers}."),
                "The reasons are listed under Problems. \"Run the checks\" under Settings → Diagnostics tests the connection to the AI server.",
            );
        }
        if t.unreadable > 0 {
            let bad = t.unreadable * 10 >= answers;
            say(
                if bad { Bad } else { Note },
                format!("AI answers that could not be read: {} of {answers}.", t.unreadable),
                "The answers are shown under Settings → AI server. A larger model, or \"JSON mode\" json_schema, usually helps.",
            );
        }
        if t.asked_again * 5 >= answers.max(1) && t.asked_again > 0 {
            say(
                Note,
                format!("AI answers in the wrong form at first: {} of {answers}. They were requested again.", t.asked_again),
                "This costs time, but the results are complete.",
            );
        }
        if t.busy_retries > 0 {
            say(
                Info,
                format!(
                    "The AI server was busy {} times; the app waited and continued.",
                    t.busy_retries
                ),
                "Fewer \"Parallel AI requests\" under Settings → Speed and limits avoid this.",
            );
        }
        let of = |what: &str| self.n(THINKING, what).unwrap_or(0);
        let (free, written, thought) = (of(NO_LEVEL), of(WRITTEN), of(THOUGHT));
        if free > 0 {
            say(
                Note,
                format!("The AI server refused the thinking level: {free} requests were sent without it."),
                "The model then thinks as much as it does by default, which can take much longer. The reason is listed under Problems; the level can also be set on the AI server.",
            );
        }
        if written >= 100_000 && thought * 10 >= written * 6 {
            say(
                Info,
                format!("About {}% of what the AI wrote was thinking.", thought * 100 / written),
                "The thinking level Low (Settings → AI models) makes this faster. Compare a few results before you keep it.",
            );
        }
        if t.backup_requests > 0 {
            say(
                Info,
                format!(
                    "Answered by the backup model: {} requests.",
                    t.backup_requests
                ),
                "",
            );
        }
        match (self.job.as_str(), self.about.as_str()) {
            ("portfolio", "compare") => self.of_comparison(&mut say),
            ("portfolio", "groups") => {
                if self.n(GROUPS, "Capabilities to assign") == Some(0) {
                    say(
                        Info,
                        "Every capability has a group already, so the AI was not asked.".into(),
                        "\"Group with AI\" on the page of a product finds the groups again.",
                    );
                }
            }
            ("analysis", _) => self.of_analysis(&mut say),
            _ => {
                if self.failed > 0 && self.total > 0 {
                    say(
                        Note,
                        format!("Not completed: {} of {}.", self.failed, self.total),
                        "Start the task again to add them.",
                    );
                }
            }
        }
        let n: usize = self.problems.iter().map(|p| p.n).sum();
        if n > 0 && self.state == State::Done && out.iter().all(|f| f.level < Note) {
            // a warning can be how the project is set up, and come with every run
            let serious = self.problems.iter().any(|p| p.level == "error");
            out.push(Finding {
                level: if serious { Note } else { Info },
                text: format!(
                    "Problems on the way: {n}. The task continued without what is listed below."
                ),
                hint: "",
            });
        }
        out.sort_by_key(|f| std::cmp::Reverse(f.level));
        out
    }

    fn of_comparison(&self, say: &mut impl FnMut(Level, String, &'static str)) {
        use Level::*;
        let n = |of: &str, what: &str| self.n(of, what).unwrap_or(0);
        let unread = n(READ, "Jira projects not read");
        if unread > 0 {
            say(
                Bad,
                format!("Jira projects that could not be read: {unread}."),
                "\"Check Jira…\" under Settings → Jira shows what is missing for a project.",
            );
        }
        if self.state != State::Done {
            return;
        }
        if n(READ, "Requirements") == 0 {
            say(
                Bad,
                "No requirement was found in the projects.".into(),
                "Requirements are the stories of a project or its specifications. Check the issue types under Settings → Stories and coverage, and what the project is compared by.",
            );
            return;
        }
        if n(READ, "Capabilities") == 0 {
            say(
                Bad,
                "No capability was found in the products.".into(),
                "Capabilities are the stories of a product. Check the issue types under Settings → Stories and coverage.",
            );
            return;
        }
        if n(READ, "Capabilities available") == 0 {
            say(
                Note,
                "No capability of the products counts as available, so \"In use\" stays at zero."
                    .into(),
                "Portfolio → Availability… defines which statuses or versions count as finished.",
            );
        }
        let compared = n(SIMILAR, "Requirements to compare");
        if compared == 0 {
            say(
                Info,
                "Nothing was new or changed since the last comparison, so the AI was not asked."
                    .into(),
                "\"Repeat the full comparison\" asks about every requirement again.",
            );
            return;
        }
        let of_all = |what: &str| -> usize {
            let parts = [LISTED, COMPARED, CHECKED];
            parts.iter().map(|p| n(p, what)).sum()
        };
        let (left_out, ended) = (of_all(LEFT_OUT), of_all(ENDED));
        if left_out * 10 > of_all("Questions") {
            say(
                Info,
                format!("The AI left {left_out} entries out of its answers, so they were asked again."),
                match ended {
                    0 => "The app asks about fewer at once for the rest of a comparison. A lower thinking level can help as well.",
                    _ => "Answers ended early: the server may limit their length. A lower thinking level leaves more room for the answer.",
                },
            );
        }
        let good = n(RESULT, "In the product") + n(RESULT, "Partly in the product");
        let listed = n(LISTED, "Requirements");
        let (likely, unknown) = (
            n(LISTED, "With a likely capability"),
            n(LISTED, "Named, but not in the list"),
        );
        if unknown > likely {
            say(
                Bad,
                format!("The AI named {unknown} capabilities that are not in the list it was given."),
                "Such answers cannot be used. A stronger model usually helps; please send the report, so that the app can read these answers.",
            );
        } else if listed >= 5 && likely == 0 {
            say(
                // the comparison itself works
                if good > 0 { Info } else { Note },
                "The AI found no likely capability in the list of all capabilities, for any requirement.".into(),
                "If that is wrong, the projects may use names the products do not have: explain them under Terms…",
            );
        }
        if compared >= 5 && good == 0 {
            say(
                Note,
                format!("None of the {compared} requirements was matched with a capability."),
                "Open a requirement that a product should provide: Step by step… on its page shows what the AI was given and what it answered. Names of the project can be explained under Terms…",
            );
        }
        let nameless = n(COMPARED, "Provided, but by no known capability")
            + n(COMPARED, "Not provided, but a capability does it");
        if nameless > 0 {
            say(
                Note,
                format!("Unusable AI answers: {nameless}. They contradict themselves or name no capability that was shown."),
                "They are asked again at the next comparison. If there are many, please send the report, so that the app can read these answers.",
            );
        }
        let open = n(RESULT, "To be checked");
        if open * 4 >= compared {
            say(
                Note,
                format!("No clear result for {open} of {compared} requirements: they are marked \"To be checked\"."),
                "They are asked again at the next comparison. A stronger model, or the thinking level High for Analysis, usually helps.",
            );
        }
    }

    fn of_analysis(&self, say: &mut impl FnMut(Level, String, &'static str)) {
        use Level::*;
        if self.state != State::Done {
            return;
        }
        let n = |what: &str| self.n(READ, what);
        if n("Stories") == Some(0) {
            say(
                Bad,
                "No story was found in the project.".into(),
                "Check the issue types under Settings → Stories and coverage.",
            );
            return;
        }
        if n("Tests") == Some(0) {
            say(
                Note,
                "No test was found in the project.".into(),
                "Check the test issue type under Settings → Tests and executions.",
            );
        } else if n("Stories with a linked test") == Some(0) {
            say(
                Note,
                "No test is linked to a story, so every story counts as not covered.".into(),
                "Check the link type under Settings → Tests and executions and the rules under Settings → Issue links.",
            );
        }
        if self.failed > 0 {
            say(
                if self.failed * 5 >= self.total {
                    Bad
                } else {
                    Note
                },
                format!(
                    "Stories the AI could not analyze: {} of {}.",
                    self.failed, self.total
                ),
                "Analyze the project again to add them; finished stories are kept.",
            );
        }
        if self.reused > 0 && self.reused == self.total {
            say(
                Info,
                "No story was new or changed since the last analysis, so the AI was not asked about stories.".into(),
                "\"Analyze every story again\" asks about all of them.",
            );
        }
    }

    /// In one word: "ok", "notes", "failed" or "stopped" (by the user or the budget).
    pub fn verdict(&self) -> &'static str {
        match self.state {
            State::Failed => "failed",
            State::Cancelled | State::LimitReached => "stopped",
            _ => match self.findings().iter().map(|f| f.level).max() {
                Some(Level::Bad) => "failed",
                Some(Level::Note) => "notes",
                _ => "ok",
            },
        }
    }

    pub fn view(&self) -> Value {
        let mut v = json!(self);
        v["name"] = json!(self.name());
        v["verdict"] = json!(self.verdict());
        v["findings"] = json!(self.findings());
        v
    }
}

/// The parts of the work that numbers belong to.
pub const READ: &str = "Found in Jira";
pub const SIMILAR: &str = "Search for similar texts";
pub const LISTED: &str = "AI: list of all capabilities";
pub const COMPARED: &str = "AI: comparison";
pub const CHECKED: &str = "AI: second check";
pub const TOGETHER: &str = "AI: several products together";
pub const CONFLICTS: &str = "AI: conflicts between requests";
pub const DRAFTED: &str = "AI: test design";
pub const GROUPS: &str = "Capability groups";
pub const RESULT: &str = "Result";
/// Of every task that asks the AI
pub const THINKING: &str = "AI: thinking";
pub const NO_LEVEL: &str = "Requests without the thinking level that is set";
pub const WRITTEN: &str = "Tokens written";
pub const THOUGHT: &str = "Tokens of thinking (about)";
/// Of a question about many at once
pub const LEFT_OUT: &str = "Left out of an answer and asked again";
pub const ENDED: &str = "Answers that ended early";
pub const BEHIND: &str = "Products used by the products";

/// Lines of the log, the same ones together, in the order they came first.
pub fn problems<'a>(lines: impl Iterator<Item = &'a log::Line>) -> Vec<Problem> {
    static VARIES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[A-Z][A-Z0-9_]+(?:-\d+)?\b|\d+").expect("a pattern of its own")
    });
    let same = |text: &str| VARIES.replace_all(text, "0").into_owned();
    let mut out: Vec<Problem> = Vec::new();
    for l in lines {
        let is_same = |p: &&mut Problem| {
            (&p.place, &p.during) == (&l.place, &l.during) && same(&p.text) == same(&l.text)
        };
        if let Some(p) = out.iter_mut().find(is_same) {
            p.n += 1;
            // the lines may come in either order
            p.at = p.at.clone().max(l.at.clone());
        } else if out.len() < PROBLEMS {
            out.push(Problem {
                level: l.level.clone(),
                place: l.place.clone(),
                during: l.during.clone(),
                text: l.text.clone(),
                n: 1,
                at: l.at.clone(),
            });
        }
    }
    out
}

/// The last tasks, newest first.
pub fn runs(store: &Store) -> Result<Vec<Run>> {
    let v = store.get_setting(RUNS_KEY)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// Keep what a task did, now that it has ended.
pub fn keep(store: &Store, s: &Snapshot, id: u64, trails: Vec<Trail>) -> Result<Run> {
    let run = Run::of(s, id, &log::lines());
    let new = run.clone();
    store.change_setting(RUNS_KEY, |old| {
        let mut all: Vec<Run> = old
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        all.insert(0, new);
        all.truncate(KEEP);
        Ok(json!(all))
    })?;
    if !trails.is_empty() {
        // of the last comparison only: there can be thousands
        store.put_setting(TRAILS_KEY, &json!({"id": id, "trails": trails}))?;
    }
    Ok(run)
}

/// How the results of the last comparison that had something to compare came about, and the task
/// it was.
pub fn trails(store: &Store) -> Result<(u64, Vec<Trail>)> {
    let mut v = store.get_setting(TRAILS_KEY)?.unwrap_or_default();
    let trails = serde_json::from_value(v["trails"].take()).unwrap_or_default();
    Ok((v["id"].as_u64().unwrap_or(0), trails))
}

/// How many results came about in the same way, the most frequent first.
pub fn paths(trails: &[Trail]) -> Vec<(String, usize)> {
    let mut n: BTreeMap<&str, usize> = BTreeMap::new();
    for t in trails {
        *n.entry(&t.path).or_default() += 1;
    }
    let mut out: Vec<(String, usize)> = n.into_iter().map(|(p, n)| (p.into(), n)).collect();
    out.sort_by_key(|x| std::cmp::Reverse(x.1));
    out
}

const DETAILED_KEY: &str = "diagnostics:detailed";

/// Whether the user turned detailed recording on.
pub fn wants_details(store: &Store) -> bool {
    let v = store.get_setting(DETAILED_KEY).ok().flatten();
    v == Some(json!(true))
}

pub fn record_details(store: &Store, on: bool) -> Result<()> {
    store.put_setting(DETAILED_KEY, &json!(on))?;
    log::set_detailed(on);
    Ok(())
}

pub fn clear(store: &Store) -> Result<()> {
    log::clear();
    store.put_setting(RUNS_KEY, &json!([]))?;
    store.put_setting(TRAILS_KEY, &Value::Null)
}

/// For the page: the last tasks, and what went wrong outside of them.
pub fn view(store: &Store) -> Result<Value> {
    let runs = runs(store)?;
    let trails = store.get_setting(TRAILS_KEY)?.unwrap_or_default();
    let lines = log::lines();
    // the newest first, also of those that came more than once
    let other = lines.iter().rev().filter(|l| l.job == 0 && l.is_problem());
    Ok(json!({
        "detailed": log::is_detailed(),
        "since": lines.first().map(|l| &l.at),
        "runs": runs.iter().map(Run::view).collect::<Vec<_>>(),
        // the task of which it is known how each result came about
        "latest": trails["id"],
        "problems": problems(other),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(job: &str, about: &str, facts: &[(&str, &str, usize)]) -> Run {
        Run {
            job: job.into(),
            about: about.into(),
            state: State::Done,
            facts: (facts.iter())
                .map(|(of, what, n)| Counted {
                    of: of.to_string(),
                    what: what.to_string(),
                    n: *n,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn texts(r: &Run) -> String {
        let all = r.findings().into_iter().map(|f| f.text);
        all.collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn a_comparison_says_where_it_went_wrong() {
        let mut facts = vec![
            (READ, "Requirements", 40),
            (READ, "Capabilities", 90),
            (READ, "Capabilities available", 60),
            (SIMILAR, "Requirements to compare", 40),
            (LISTED, "Requirements", 40),
            (LISTED, "With a likely capability", 30),
            (RESULT, "In the product", 12),
            (RESULT, "To be checked", 2),
            (COMPARED, "Provided, but by no known capability", 0),
        ];
        let good = run("portfolio", "compare", &facts);
        assert_eq!((good.verdict(), good.findings().len()), ("ok", 0));
        assert_eq!(good.name(), "Comparison of products and projects");

        facts[2].2 = 0;
        facts[5].2 = 0;
        facts[6].2 = 0;
        facts[7].2 = 30;
        facts[8].2 = 4;
        let r = run("portfolio", "compare", &facts);
        assert_eq!(r.verdict(), "notes");
        let t = texts(&r);
        for part in [
            "\"In use\" stays at zero",
            "no likely capability",
            "None of the 40",
            "for 30 of 40",
            "Unusable AI answers: 4",
        ] {
            assert!(t.contains(part), "{part}: {t}");
        }

        facts[3].2 = 0;
        facts[2].2 = 5;
        let same = run("portfolio", "compare", &facts);
        assert_eq!(same.verdict(), "ok");
        assert!(texts(&same).contains("Nothing was new"));
        facts[1].2 = 0;
        assert_eq!(run("portfolio", "compare", &facts).verdict(), "failed");

        // of any task: how much the AI thinks
        let facts = [
            (THINKING, NO_LEVEL, 7),
            (THINKING, WRITTEN, 200_000),
            (THINKING, THOUGHT, 150_000),
        ];
        let l = run("epics", "", &facts).findings();
        assert_eq!(l.len(), 2, "{l:?}");
        assert!(l[0].text.contains("7 requests were sent without it"));
        assert!(l[1].text.contains("75%"));
    }

    #[test]
    fn answers_that_are_missing_or_unreadable_are_told() {
        let mut r = run("verify", "", &[]);
        assert_eq!(r.verdict(), "ok");
        r.tokens.requests = 100;
        r.tokens.asked_again = 3;
        r.tokens.busy_retries = 2;
        assert_eq!(r.verdict(), "ok", "{:?}", r.findings());
        r.tokens.failed_requests = 1;
        assert_eq!(r.verdict(), "notes");
        r.tokens.unreadable = 30;
        assert_eq!(r.verdict(), "failed");
        assert!(r.findings()[0].text.contains("30 of 101"));
        r.state = State::Cancelled;
        assert_eq!(r.verdict(), "stopped");
    }

    #[test]
    fn an_analysis_without_links_is_told() {
        let mut r = run(
            "analysis",
            "",
            &[
                (READ, "Stories", 5),
                (READ, "Tests", 9),
                (READ, "Stories with a linked test", 0),
            ],
        );
        assert!(texts(&r).contains("No test is linked"));
        r.facts[0].n = 0;
        assert_eq!(r.verdict(), "failed");
    }

    #[test]
    fn the_last_tasks_are_kept_with_their_problems() {
        let store = Store::open(":memory:").unwrap();
        let line = |job, place: &str| log::Line {
            job,
            level: "warn".into(),
            place: place.into(),
            text: format!("SHOP-{job} not read"),
            at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        };
        let lines = [
            line(1, "a:1"),
            line(2, "a:1"),
            line(1, "a:1"),
            line(1, "b:2"),
        ];
        let s = Snapshot {
            project: "portfolio:".into(),
            about: "groups".into(),
            state: State::Done,
            ..Default::default()
        };
        let r = Run::of(&s, 1, &lines);
        let n: Vec<_> = r.problems.iter().map(|p| (p.place.as_str(), p.n)).collect();
        assert_eq!(n, [("a:1", 2), ("b:2", 1)]);
        // a warning is for information, an error is a note
        assert_eq!((r.verdict(), r.name()), ("ok", "Capability groups"));
        assert!(texts(&r).contains("Problems on the way: 3"));
        let mut bad = line(1, "c:3");
        bad.level = "error".into();
        assert_eq!(Run::of(&s, 1, &[bad]).verdict(), "notes");

        let trail = |path: &str| Trail {
            path: path.into(),
            ..Default::default()
        };
        for id in 1..=45 {
            let t = vec![trail("a"), trail("b"), trail("b")];
            keep(&store, &s, id, t).unwrap();
        }
        let all = runs(&store).unwrap();
        assert_eq!((all.len(), all[0].id), (KEEP, 45));
        let (of, trails) = trails(&store).unwrap();
        assert_eq!(of, 45);
        let p = paths(&trails);
        assert_eq!(p, [("b".to_string(), 2), ("a".to_string(), 1)]);
    }
}
