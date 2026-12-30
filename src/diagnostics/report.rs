//! A report for the developer: what the app did, without anything of the user's projects. Every
//! text that is not the app's own goes through [`plain`].
use std::collections::BTreeMap;
use std::fmt::Write;

use serde::Deserialize;
use serde_json::Value;

use super::plain::{form, plain, Names};
use super::{log, paths, Level, Problem, Run};
use crate::ai_work::Work;
use crate::config::{ApiStyle, JiraDeployment, JsonMode, Settings};
use crate::portfolio::Map;
use crate::progress::Trail;

/// Tasks in a report.
const RUNS: usize = 12;
/// Lines of the detailed log in a report.
const LINES: usize = 300;
/// Answers of the AI in a report, and how much of each.
const ANSWERS: usize = 5;
const LONGEST_ANSWER: usize = 1200;

/// What the user puts into a report.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Options {
    /// What was expected, and what happened, in the user's own words
    pub told: String,
    /// The names of the AI models
    pub models: bool,
    /// The last answers that could not be read, as they are
    pub answers: bool,
}

/// What a report is made of.
pub struct Source<'a> {
    pub s: &'a Settings,
    pub map: &'a Map,
    /// "windows", or "server" when it runs without a window
    pub app: &'a str,
    pub language: &'a str,
    pub runs: Vec<Run>,
    /// How the results of the last run that has them came about
    /// How the results of a comparison came about, and which of `runs` it was
    pub trails: (u64, Vec<Trail>),
    pub lines: Vec<log::Line>,
    /// The last check of the connections, see `server::diagnostics`
    pub check: Value,
    /// How the answers of the AI could be read ([`crate::limits::Answers::view`])
    pub answers: Value,
    /// What was adapted for each model in use
    pub adapted: Vec<Vec<String>>,
    /// Names and keys of the user's projects, also those that are ordinary words
    pub names: Names,
}

fn yes(b: bool) -> &'static str {
    match b {
        true => "yes",
        false => "no",
    }
}

fn set(s: &str) -> &'static str {
    match s.trim().is_empty() {
        true => "not set",
        false => "set",
    }
}

struct Report<'a> {
    of: &'a Source<'a>,
    out: String,
    /// The projects of the tasks, by the number they get in the report
    projects: BTreeMap<String, usize>,
}

/// The report as text.
pub fn report(of: &Source, options: &Options) -> String {
    let mut r = Report {
        of,
        out: String::new(),
        projects: BTreeMap::new(),
    };
    r.start(options);
    r.settings(options);
    r.check();
    r.tasks();
    r.others();
    r.unreadable(options);
    r.log();
    r.out
}

impl Report<'_> {
    fn line(&mut self, text: impl AsRef<str>) {
        self.out.push_str(text.as_ref());
        self.out.push('\n');
    }

    fn head(&mut self, text: &str) {
        self.line(format!("\n## {text}"));
    }

    fn safe(&self, text: &str) -> String {
        plain(text, &self.of.names)
    }

    fn start(&mut self, options: &Options) {
        let version = env!("CARGO_PKG_VERSION");
        self.line(format!("# Report of Jira Test Assistant {version}"));
        let s = self.of.s;
        self.line(format!(
            "Created {}. {} ({} {}), update channel {}, language {}{}.",
            crate::dates::stamp(),
            self.of.app,
            std::env::consts::OS,
            std::env::consts::ARCH,
            self.safe(&s.update_channel),
            match self.of.language {
                "tr" => "tr",
                _ => "en",
            },
            if s.demo_mode { ", demo mode" } else { "" },
        ));
        self.line(
            "Texts, names, issue keys and addresses of the user's projects are replaced by \"…\".",
        );
        self.head("What was expected, and what happened instead");
        match options.told.trim() {
            "" => self.line("(not described)"),
            told => self.line(told),
        }
    }

    fn settings(&mut self, options: &Options) {
        let (s, map) = (self.of.s, self.of.map);
        self.head("Settings");
        let list = |l: &[String]| match l.is_empty() {
            true => "none".to_string(),
            false => self.safe(&l.join(", ")),
        };
        let mut lines = vec![format!(
            "Jira: {}, address {}, https {}, requirements: {}, tests: {}, NCRs: {}, link type of tests: {}, extra JQL {}, severity field {}, criteria field {}, comments {}, read-only (dry run) {}",
            match s.jira_deployment {
                JiraDeployment::Cloud => "Cloud",
                JiraDeployment::Server => "Data Center/Server",
            },
            set(&s.jira_base_url),
            yes(s.jira_base_url.starts_with("https://")),
            list(&s.requirement_types),
            self.safe(&s.test_issue_type),
            list(&s.ncr_types),
            self.safe(&s.test_link_type),
            set(&s.extra_jql),
            set(&s.severity_field),
            set(&s.acceptance_criteria_field),
            yes(s.story_comments),
            yes(s.dry_run),
        )];
        let reading = &s.reading;
        let by = |b: &str| match b.is_empty() {
            true => "as Jira says".to_string(),
            false => self.safe(b),
        };
        lines.push(format!(
            "Rules: {} link rules; closed: {}; finished releases: {}; order of versions: {}",
            s.link_rules.len(),
            by(&reading.closed.by),
            by(&reading.released.by),
            by(&reading.order.by),
        ));
        lines.push(format!(
            "Xray: Cloud key {}, steps of new tests {}, test sets {}",
            set(&s.xray_client_id),
            self.safe(&s.test_steps_mode),
            self.safe(&s.test_set_mode),
        ));
        let thinking = |w: Work| {
            let level = s.ai_thinking.get(w.name());
            format!("{} {}", w.name(), level.map_or("usual", |l| l.as_str()))
        };
        lines.push(format!(
            "AI: {} style, answers as {}, thinking: {}, stories per request {}, parallel requests {}, timeout {} s, context {} tokens, answer limit {}, budget {} tokens, limits per minute {} requests / {} tokens, light model {}, backup model {}, own models per task {}, extra fields {}, masking {}",
            match s.ai_api_style {
                ApiStyle::Anthropic => "Anthropic",
                _ => "OpenAI",
            },
            match s.ai_json_mode {
                JsonMode::Schema => "json_schema",
                JsonMode::Object => "json_object",
                JsonMode::Off => "free text",
            },
            Work::ALL.map(thinking).join(", "),
            s.ai_batch_size,
            s.ai_concurrency,
            s.ai_timeout_s,
            s.ai_context_tokens,
            s.ai_max_tokens.map_or("none".into(), |n| n.to_string()),
            s.ai_token_budget,
            s.ai_requests_per_minute,
            s.ai_tokens_per_minute,
            set(&s.ai_light_model),
            set(&s.ai_backup_model),
            s.ai_models.len(),
            match s.ai_extra_body.is_empty() {
                true => "none".into(),
                false => {
                    let names: Vec<&str> = s.ai_extra_body.keys().map(String::as_str).collect();
                    self.safe(&names.join(", "))
                }
            },
            yes(s.redact_pii),
        ));
        if options.models {
            let of: Vec<String> = (s.models_in_use().into_iter())
                .map(|(what, m)| format!("{what}: {m}"))
                .collect();
            lines.push(format!("AI models: {}", of.join("; ")));
        }
        for (i, what) in self.of.adapted.iter().enumerate() {
            if !what.is_empty() {
                let what = self.safe(&what.join("; "));
                lines.push(format!("Adapted for AI model {}: {what}", i + 1));
            }
        }
        lines.push(format!(
            "Embedding model: {}, server {}, similar from {}, duplicate from {}",
            set(&s.emb_model),
            match s.emb_base_url.is_empty() {
                true => "that of the AI",
                false => "its own",
            },
            s.emb_match_threshold,
            s.emb_dup_threshold,
        ));
        let kinds = |k: &str| map.items.iter().filter(|i| i.kind == k).count();
        let families = {
            let mut f: Vec<&str> = map.items.iter().map(|i| i.family.as_str()).collect();
            f.sort_unstable();
            f.dedup();
            f.iter().filter(|f| !f.is_empty()).count()
        };
        lines.push(format!(
            "Portfolio: {} products, {} projects, {} without a kind, {} relations, {} families; available by: {}, {} items with their own rule; every night: {}",
            kinds("product"),
            kinds("project"),
            kinds(""),
            map.relations.len(),
            families,
            by(&map.available.by),
            map.items.iter().filter(|i| i.available.is_some()).count(),
            self.safe(&s.portfolio_refresh),
        ));
        for l in lines {
            self.line(format!("- {l}"));
        }
    }

    fn check(&mut self) {
        self.head("Check of the connections");
        let check = &self.of.check;
        let Some(at) = check["at"].as_str() else {
            self.line("(not run)");
            return;
        };
        self.line(format!("Run {at}."));
        for part in check["parts"].as_array().into_iter().flatten() {
            let ok = match part["ok"].as_bool() {
                Some(true) => "ok",
                Some(false) => "FAILED",
                None => "not set",
            };
            let of = |f: &str| part[f].as_str().unwrap_or_default().to_string();
            let mut told = vec![of("message")];
            for l in part["lines"].as_array().into_iter().flatten() {
                // the message may consist of these lines
                let new = l.as_str().filter(|l| !told[0].contains(l));
                told.extend(new.map(String::from));
            }
            told.retain(|t| !t.is_empty());
            let told = self.safe(&told.join("\n")).replace('\n', "\n  ");
            self.line(format!("- {}: {ok}. {told}", of("name")));
        }
    }

    /// A project by its number in the report.
    fn project(&mut self, key: &str) -> String {
        if key.is_empty() {
            return String::new();
        }
        let next = self.projects.len() + 1;
        let n = *self.projects.entry(key.to_string()).or_insert(next);
        format!(", project {n}")
    }

    fn tasks(&mut self) {
        self.head("Tasks, the last one first");
        let runs: Vec<Run> = self.of.runs.iter().take(RUNS).cloned().collect();
        if runs.is_empty() {
            self.line("(none)");
        }
        let (compared, trails) = &self.of.trails;
        for (i, r) in runs.iter().enumerate() {
            let project = self.project(&r.project);
            let verdict = match r.verdict() {
                "ok" => "worked",
                "notes" => "worked, with notes",
                "stopped" => "stopped",
                _ => "FAILED",
            };
            self.line(format!("\n### {}. {}{project}: {verdict}", i + 1, r.name()));
            self.line(format!(
                "{}, {} s, app {}{}; {} of {} done, {} kept from earlier, {} failed",
                r.at,
                r.secs,
                r.version,
                if r.automatic { ", automatic" } else { "" },
                r.done,
                r.total,
                r.reused,
                r.failed,
            ));
            if let Some(e) = &r.error {
                let e = self.safe(e);
                self.line(format!("Error in \"{}\": {e}", r.stage));
            }
            for f in r.findings() {
                let level = match f.level {
                    Level::Bad => "Problem",
                    Level::Note => "Note",
                    Level::Info => "Information",
                };
                self.line(format!("- {level}: {}", f.text));
            }
            if let Some(n) = &r.note {
                let n = self.safe(n).replace('\n', "\n  ");
                self.line(format!("Told to the user: {n}"));
            }
            let t = &r.tokens;
            if t.requests + t.failed_requests > 0 {
                self.line(format!(
                    "AI: {} requests in {} s, {} without an answer, {} asked again, {} unreadable, {} waits for a busy server, {} by the backup model; tokens: {} in ({} from the cache), {} out",
                    t.requests + t.failed_requests,
                    t.ai_ms / 1000,
                    t.failed_requests,
                    t.asked_again,
                    t.unreadable,
                    t.busy_retries,
                    t.backup_requests,
                    t.input_tokens,
                    t.cached_input_tokens,
                    t.output_tokens,
                ));
            }
            let steps: Vec<String> = (r.steps.iter())
                .map(|s| match s.ai_requests {
                    0 => format!("{} {:.1} s", s.label, s.secs),
                    n => format!("{} {:.1} s ({n} AI requests)", s.label, s.secs),
                })
                .collect();
            if !steps.is_empty() {
                self.line(format!("Steps: {}", steps.join("; ")));
            }
            for (of, facts) in r.counted() {
                let facts: Vec<String> = (facts.iter())
                    .map(|f| format!("{} {}", f.what, f.n))
                    .collect();
                self.line(format!("- {of}: {}", facts.join(", ")));
            }
            if r.id == *compared && !trails.is_empty() {
                self.line("How the results came about:");
                for (path, n) in paths(trails) {
                    let same = trails.iter().filter(|t| t.path == path).take(2);
                    let such: Vec<&str> = same.map(|t| t.detail.as_str()).collect();
                    self.line(format!("- {n} × {path} (such as: {})", such.join("; ")));
                }
            }
            self.problems("Problems on the way:", &r.problems);
        }
    }

    fn problems(&mut self, head: &str, all: &[Problem]) {
        if all.is_empty() {
            return;
        }
        self.line(head);
        for p in all {
            let text = self.safe(&p.text).replace('\n', " ");
            let during = match p.during.is_empty() || p.during == p.place {
                true => String::new(),
                false => format!(" during {}", p.during),
            };
            self.line(format!(
                "- {} × {} {}{during}, last {}: {text}",
                p.n,
                p.level,
                p.place,
                short(&p.at)
            ));
        }
    }

    fn others(&mut self) {
        self.head("Problems outside of tasks");
        let mine = self.of.lines.iter().rev();
        let all = super::problems(mine.filter(|l| l.job == 0 && l.is_problem()));
        match all.is_empty() {
            true => self.line("(none)"),
            false => self.problems("The last ones first:", &all),
        }
    }

    fn unreadable(&mut self, options: &Options) {
        let a = &self.of.answers;
        self.head("Answers of the AI since the app was started");
        let n = |f: &str| a[f].as_u64().unwrap_or(0);
        self.line(format!(
            "Read at once: {}, after asking again: {}, not readable: {}",
            n("read"),
            n("again"),
            n("unreadable"),
        ));
        for p in a["problems"].as_array().into_iter().flatten().take(ANSWERS) {
            let of = |f: &str| p[f].as_str().unwrap_or_default();
            let solved = match p["solved"].as_bool() {
                Some(true) => "solved by asking again",
                _ => "not solved",
            };
            let why = self.safe(of("why")).replace('\n', " ");
            let about = self.safe(of("about"));
            self.line(format!("- {}, {solved}, {about}: {why}", of("at")));
            self.line(format!("  Form: {}", form(of("answer"), LONGEST_ANSWER)));
            if options.answers {
                let text: String = of("answer").chars().take(LONGEST_ANSWER).collect();
                self.line(format!("  Answer: {text}"));
            }
        }
    }

    /// Everything of late, where the user asked for detailed recording.
    fn log(&mut self) {
        let detailed = |l: &&log::Line| l.level == "debug";
        if !self.of.lines.iter().any(|l| detailed(&l)) {
            return;
        }
        self.head("Detailed recording, the last lines");
        // what is said several times in a row is one line, so that more of the others are left
        let mut all: Vec<(&str, String, usize)> = Vec::new();
        for l in &self.of.lines {
            let text = self.safe(&l.text).replace('\n', " ");
            let said = format!("{} {} {text}", l.level, l.place);
            match all.last_mut().filter(|(_, last, _)| *last == said) {
                Some((.., n)) => *n += 1,
                None => all.push((l.at.get(11..23).unwrap_or(&l.at), said, 1)),
            }
        }
        let mut out = String::new();
        for (time, said, n) in &all[all.len().saturating_sub(LINES)..] {
            let _ = match n {
                1 => writeln!(out, "{time} {said}"),
                n => writeln!(out, "{time} {said} (× {n})"),
            };
        }
        self.out.push_str(&out);
    }
}

/// A time without parts of a second.
fn short(at: &str) -> &str {
    at.get(..19).unwrap_or(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{Counted, READ, RESULT};
    use crate::progress::State;
    use serde_json::json;

    /// Everything a company would not want to see in somebody else's hands.
    const SECRET: [&str; 14] = [
        "acme",
        "Acme",
        "Harbour",
        "harbour",
        "HRB",
        "zoe",
        "Zorblax",
        "assembly",
        "gpt-x9",
        "s3cret",
        "10.1.2.3",
        "Quuxifier",
        "Çağrıbey",
        "K-9000",
    ];

    fn source<'a>(s: &'a Settings, map: &'a Map) -> Source<'a> {
        let run = Run {
            id: 1,
            job: "portfolio".into(),
            about: "compare".into(),
            project: "HRB".into(),
            state: State::Failed,
            stage: "Comparing with the products".into(),
            error: Some("Jira at https://jira.acme.example answered 502 for HRB-12".into()),
            note: Some("Harbour Kiosk was not compared: Zorblax Quuxifier".into()),
            facts: vec![
                Counted {
                    of: READ.into(),
                    what: "Requirements".into(),
                    n: 40,
                },
                Counted {
                    of: RESULT.into(),
                    what: "In the product".into(),
                    n: 7,
                },
            ],
            problems: vec![Problem {
                level: "warn".into(),
                place: "src/jira.rs:12".into(),
                text: "the field 'Zorblax grade' of Çağrıbey is not known".into(),
                n: 3,
                at: "2026-01-01T00:00:00Z".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let line = |level: &str, text: &str| log::Line {
            level: level.into(),
            place: "GET /api/projects/{key}/sprint".into(),
            text: text.into(),
            at: "2026-01-01T00:00:00.123Z".into(),
            ..Default::default()
        };
        Source {
            s,
            map,
            app: "Desktop app",
            language: "tr",
            runs: vec![run],
            trails: (
                1,
                vec![Trail {
                    key: "HRB HRB-12".into(),
                    path: "likely in the list → In the product".into(),
                    detail: "shown 8".into(),
                }],
            ),
            lines: vec![
                line("warn", "zoe@acme.example is not allowed on 10.1.2.3"),
                line("debug", "GET /rest/api/2/issue/HRB-7 answered 200 in 0.2 s"),
                line("debug", "field \"Zorblax\" not found in Jira"),
                line("debug", "field \"harbour\" not found in Jira"),
            ],
            check: json!({"at": "2026-01-01T00:00:00Z", "parts": [
                {"name": "Jira", "ok": true, "message": "Connected. 2 project(s) visible: HRB, K-9000"},
                {"name": "AI server", "ok": false, "message": "'gpt-x9' failed", "lines": ["Key s3cret is wrong"]},
            ]}),
            answers: json!({"read": 5, "again": 1, "unreadable": 1, "problems": [
                {"at": "2026-01-01", "model": "gpt-x9", "about": "You are a systems engineer.",
                 "why": "missing field `items`", "solved": false,
                 "answer": "{\"needs\": [{\"n\": 1, \"act\": \"mark the assembly area\"}]}"},
            ]}),
            adapted: vec![vec![
                "the server cannot enforce the form of an answer".into()
            ]],
            names: Names::of(&["HRB".into(), "Harbour Kiosk".into(), "Acme".into()]),
        }
    }

    #[test]
    fn a_report_holds_nothing_of_the_projects() {
        let mut s = Settings::from_env().unwrap();
        s.jira_base_url = "https://jira.acme.example".into();
        s.jira_api_token = "s3cret".into();
        s.jira_email = "zoe@acme.example".into();
        s.requirement_types = vec!["Story".into(), "Zorblax".into()];
        s.ai_model = "gpt-x9".into();
        s.extra_jql = "labels = harbour".into();
        s.ai_extra_body = serde_json::from_str(r#"{"temperature": 0.1, "acme": 1}"#).unwrap();
        let map = Map::default();
        let of = source(&s, &map);
        let r = report(&of, &Options::default());
        for secret in SECRET {
            assert!(!r.contains(secret), "{secret} in:\n{r}");
        }
        for part in [
            "requirements: Story, …",
            "Comparison of products and projects, project 1: FAILED",
            "answered 502 for (issue)",
            "Found in Jira: Requirements 40",
            "1 × likely in the list → In the product (such as: shown 8)",
            "3 × warn src/jira.rs:12",
            "GET /api/projects/{key}/sprint",
            "\"n\": 0, \"act\": \"…\"",
            "the server cannot enforce the form of an answer",
            "GET /rest/api/2/issue/(issue) answered 200 in 0.2 s",
            "- AI server: FAILED.",
            "field \"…\" not found in Jira (× 2)",
            "language tr",
        ] {
            assert!(r.contains(part), "{part} not in:\n{r}");
        }

        // only what the user puts in
        let o = Options {
            told: "The Harbour project stays at zero.".into(),
            models: true,
            answers: true,
        };
        let r = report(&of, &o);
        for part in [
            "The Harbour project stays",
            "Model: gpt-x9",
            "assembly area",
        ] {
            assert!(r.contains(part), "{part} not in:\n{r}");
        }
        assert!(!r.contains("s3cret") && !r.contains("acme.example"));
    }
}
