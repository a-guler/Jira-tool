//! The sprint from a tester's side: its stories with how ready they are to be tested, their tests,
//! the tests' last results and the bugs on them; and the readiness check of a story (can tests be
//! written from it?), quick rules at once and the AI on request.
use std::collections::{BTreeMap, BTreeSet};

use crate::dates::Day;
use anyhow::{anyhow, Result};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::complete_json;
use crate::analyzer::{fingerprint, language_rule, Analyzer};
use crate::fit;
use crate::models::{Issue, Sprint};
use crate::types::{jql_list, match_types};

pub const READINESS_SYSTEM: &str = "You check whether a user story is ready to be built and tested: \
could a tester write clear pass / fail tests from it? Use only the story and the project context.\n\
Report the problems that stop or slow down writing tests, of these kinds:\n\
- missing_criteria: no acceptance criteria, or they leave out the main behaviour\n\
- vague: words a test cannot check (fast, easy, user-friendly, appropriate …); quote them\n\
- missing_limit: a number, limit, format, time or role a test needs is not given\n\
- missing_error: what happens on wrong input, a failure or without permission is not said\n\
- conflict: two statements, or a statement and a project rule, contradict each other\n\
- dependency: it relies on something not described (another system, data, another story)\n\
- too_big: it holds several independent features and should be split\n\
For each problem: kind, text (one specific sentence that quotes the story) and question (what to \
ask the product owner to settle it).\n\
verdict: ready (nothing stops writing tests), needs_work (tests can start but questions remain) or \
not_ready (tests cannot be written yet). summary: one sentence.\n\
Do not report wording, grammar or layout. Do not invent problems: a short, clear story can be ready.\n";

pub const KINDS: &[&str] = &[
    "missing_criteria",
    "vague",
    "missing_limit",
    "missing_error",
    "conflict",
    "dependency",
    "too_big",
];

#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Problem {
    #[schemars(extend("enum" = KINDS))]
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub question: String,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Readiness {
    #[schemars(extend("enum" = ["ready", "needs_work", "not_ready"]))]
    pub verdict: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub problems: Vec<Problem>,
}

/// Words a test cannot check (English and Turkish).
const VAGUE: &[&str] = &[
    "fast",
    "quick",
    "quickly",
    "easy",
    "easily",
    "simple",
    "user-friendly",
    "user friendly",
    "intuitive",
    "appropriate",
    "appropriately",
    "efficient",
    "flexible",
    "robust",
    "seamless",
    "seamlessly",
    "as needed",
    "if necessary",
    "reasonable",
    "adequate",
    "optimal",
    "etc",
    "and so on",
    "hızlı",
    "hızlıca",
    "kolay",
    "kolayca",
    "basit",
    "kullanıcı dostu",
    "uygun",
    "gerektiğinde",
    "esnek",
    "sorunsuz",
    "makul",
    "yeterli",
    "vb",
    "vs",
];

/// The vague words in `text`, each once, in the order of the list.
pub fn vague_words(text: &str) -> Vec<String> {
    let t = text.to_lowercase();
    VAGUE
        .iter()
        .filter(|w| {
            Regex::new(&format!(
                r"(?:^|[^\p{{L}}\p{{N}}]){}(?:$|[^\p{{L}}\p{{N}}])",
                regex::escape(w)
            ))
            .unwrap()
            .is_match(&t)
        })
        .map(|w| w.to_string())
        .collect()
}

/// The acceptance criteria of a story as lines (bullets or numbered).
fn criteria(i: &Issue) -> Vec<String> {
    i.acceptance_criteria
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '#', '•']).trim())
        .filter(|l| l.chars().count() > 3)
        .map(String::from)
        .collect()
}

/// The story says what must be true for it to be accepted.
pub fn has_criteria(i: &Issue) -> bool {
    !criteria(i).is_empty()
}

/// What can be seen without the AI: no criteria, very little text, vague words, too many criteria.
pub fn quick_check(i: &Issue) -> Vec<Problem> {
    let mut out = vec![];
    let crit = criteria(i);
    let text = format!("{} {} {}", i.summary, i.description, i.acceptance_criteria);
    if crit.is_empty() {
        out.push(Problem {
            kind: "missing_criteria".into(),
            text: "No acceptance criteria.".into(),
            question: "What must be true for this story to be accepted?".into(),
        });
    }
    if i.description.trim().chars().count() + i.acceptance_criteria.trim().chars().count() < 60 {
        out.push(Problem {
            kind: "missing_criteria".into(),
            text: "Very little is written about this story.".into(),
            question: "Can the story describe who does what, and what should happen?".into(),
        });
    }
    let vague = vague_words(&text);
    if !vague.is_empty() {
        out.push(Problem {
            kind: "vague".into(),
            text: format!("Words a test cannot check: {}.", vague.join(", ")),
            question: format!("What exactly is meant by {}?", vague.join(", ")),
        });
    }
    if crit.len() > 12 {
        out.push(Problem {
            kind: "too_big".into(),
            text: format!(
                "{} acceptance criteria: the story may be too big.",
                crit.len()
            ),
            question: "Can this story be split into smaller ones?".into(),
        });
    }
    out
}

/// The verdict of the quick check: not ready without criteria, needs work with other problems.
pub fn quick_verdict(p: &[Problem]) -> &'static str {
    if p.iter().any(|x| x.kind == "missing_criteria") {
        "not_ready"
    } else if !p.is_empty() {
        "needs_work"
    } else {
        "ok"
    }
}

/// The text the readiness check reads (a change makes the saved check out of date).
pub fn story_fp(i: &Issue) -> String {
    fingerprint(&[&i.summary, &i.description, &i.acceptance_criteria])
}

/// What a story's tests show: none, unlinked (tests look like they cover it), not run, failing,
/// passing, or partly run.
pub fn test_state(tests: usize, unlinked: bool, pass: usize, fail: usize) -> &'static str {
    if tests == 0 {
        if unlinked {
            "unlinked"
        } else {
            "none"
        }
    } else if fail > 0 {
        "failing"
    } else if pass == 0 {
        "not_run"
    } else if pass == tests {
        "passing"
    } else {
        "partly"
    }
}

/// The stories of a release have the id "release:2.4" in place of a sprint.
pub const RELEASE: &str = "release:";

/// Issues of a sprint that are read.
const SPRINT_ISSUES: usize = 500;

fn days_between(a: &str, b: Day) -> Option<i64> {
    crate::dates::day(a).map(|d| crate::dates::days_between(b, d))
}

impl Analyzer {
    /// The project's sprints: the active ones, then future ones, then the last closed ones.
    pub async fn sprint_list(&self, project: &str) -> Result<Value> {
        let read = self.jira.sprints(project).await;
        let unread = read.is_err();
        let (sprints, note) = match read {
            Ok(s) if s.is_empty() => (s, Some("No scrum board with sprints was found for this project, so its open stories are shown.")),
            Ok(s) => (s, None),
            // the connection itself fails: the stories could not be read either
            Err(e) if crate::trouble::of(&e).is_some_and(crate::trouble::Refused::general) => {
                return Err(e)
            }
            Err(e) => {
                tracing::warn!("sprints of {project} not read: {e:#}");
                (vec![], Some("The sprints could not be read (they need Jira Software boards), so the project's open stories are shown."))
            }
        };
        let order = |s: &Sprint| match s.state.as_str() {
            "active" => 0,
            "future" => 1,
            _ => 2,
        };
        let mut sprints = sprints;
        sprints.sort_by(|a, b| {
            order(a).cmp(&order(b)).then(if order(a) == 2 {
                b.end.cmp(&a.end)
            } else {
                a.start.cmp(&b.start)
            })
        });
        Ok(json!({ "sprints": sprints, "note": note, "unread": unread }))
    }

    /// All issues of a sprint, in the order of the board.
    pub async fn sprint_issues(&self, id: u64) -> Result<Vec<Issue>> {
        let ranked = format!("sprint = {id} ORDER BY Rank ASC");
        match self.jira.search(&ranked, SPRINT_ISSUES).await {
            Ok(l) => Ok(l),
            Err(_) => {
                let plain = format!("sprint = {id}");
                self.jira.search(&plain, SPRINT_ISSUES).await
            }
        }
    }

    /// One sprint (`id`), a release ([`RELEASE`] and its name) or, with "open", the project's
    /// stories not done yet.
    pub async fn sprint_view(&self, project: &str, id: &str, today: Day) -> Result<Value> {
        let req_types = self.requirement_types_for(project).await;
        let (sprint, issues): (Option<Sprint>, Vec<Issue>) = if id == "open" {
            // bugs can be among the types of the stories
            let ncr = &self.s.ncr_types;
            let mut problems = req_types.clone();
            problems.retain(|t| crate::reading::is_problem(t, ncr));
            let q = format!(
                "project = \"{project}\" AND issuetype in ({}) AND {} ORDER BY priority DESC, created DESC",
                jql_list(&req_types),
                self.s.reading.not_done(&problems)
            );
            let mut l = self.jira.search(&q, 300).await?;
            l.retain(|i| !i.done);
            (None, l)
        } else if let Some(version) = id.strip_prefix(RELEASE) {
            // the same issues as for its sign-off; a story is its work by Fix Version/s only
            let q = crate::models::release_jql(project, version);
            let mut l = self
                .jira
                .search(&q, crate::lead::MAX_RELEASE_ISSUES)
                .await?;
            l.retain(|i| !i.affects_only(version));
            (None, l)
        } else {
            let n: u64 = id.parse().map_err(|_| anyhow!("no such sprint"))?;
            let sprint = self
                .jira
                .sprints(project)
                .await
                .unwrap_or_default()
                .into_iter()
                .find(|s| s.id == n);
            (sprint, self.sprint_issues(n).await?)
        };
        let test_type = self.s.test_issue_type.to_lowercase();
        let (ncr_types, _) = self.ncr_types_for(project).await;
        let is_bug = |t: &str| {
            crate::bugs::is_bug_name(t) || ncr_types.iter().any(|n| n.eq_ignore_ascii_case(t))
        };
        let (mut stories, mut bugs, mut other) = (vec![], vec![], 0usize);
        for i in issues {
            // a bug in the sprint is to be re-tested, even where bugs are analysed like stories
            if is_bug(&i.issue_type) {
                bugs.push(i);
            } else if !match_types(std::slice::from_ref(&i.issue_type), &req_types).is_empty() {
                stories.push(i);
            } else if i.issue_type.to_lowercase() != test_type {
                other += 1;
            }
        }
        self.unlink_obsolete(project, &mut stories).await;
        // the last analysis, the tests' last results, the bugs linked to the stories
        let rows: BTreeMap<String, Value> = self
            .store
            .latest_report(project)?
            .and_then(|r| r["requirements"].as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|x| Some((x["key"].as_str()?.to_string(), x)))
            .collect();
        let linked_bugs: BTreeSet<String> = stories
            .iter()
            .flat_map(|s| s.links.iter())
            .filter(|l| is_bug(&l.issue_type))
            .map(|l| l.key.clone())
            .collect();
        let keys: Vec<String> = linked_bugs.into_iter().collect();
        // the bugs linked to the stories, and the tests' last results: read side by side
        let read_bugs = async {
            let mut bug_info: BTreeMap<String, Issue> = BTreeMap::new();
            for chunk in keys.chunks(100) {
                if let Ok(found) = self
                    .jira
                    .search(&format!("key in ({})", chunk.join(", ")), chunk.len())
                    .await
                {
                    bug_info.extend(found.into_iter().map(|i| (i.key.clone(), i)));
                }
            }
            bug_info
        };
        let tests: Vec<String> = stories
            .iter()
            .flat_map(|s| &s.links)
            .filter(|l| l.issue_type.to_lowercase() == test_type)
            .map(|l| l.key.clone())
            .collect();
        let ((last, results_note), mut bug_info) =
            tokio::join!(self.last_results(project, &tests), read_bugs);
        for b in &bugs {
            bug_info.insert(b.key.clone(), b.clone());
        }
        let saved = self.store.readiness(project)?;

        // where each story stands, and what it needs
        let known = crate::story_state::Known {
            rows: &rows,
            last: &last,
            issues: bug_info.clone(),
        };
        let states = self.story_states(project, &stories, known).await?;

        let mut out = vec![];
        let mut k = BTreeMap::<&str, usize>::new();
        for s in &stories {
            let tests: Vec<String> = s
                .links
                .iter()
                .filter(|l| l.issue_type.to_lowercase() == test_type)
                .map(|l| l.key.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let row = rows.get(&s.key);
            let category = row.and_then(|r| r["category"].as_str()).unwrap_or("");
            let (mut pass, mut fail, mut runs) = (0, 0, vec![]);
            for t in &tests {
                match last.get(t) {
                    Some(r) => {
                        let kind = crate::run_status::kind(&r.status);
                        pass += (kind == "pass") as usize;
                        fail += (kind == "fail") as usize;
                        runs.push(json!({"test": t, "status": r.status, "result": kind, "execution": r.execution}));
                    }
                    None => runs.push(json!({"test": t, "status": "", "execution": ""})),
                }
            }
            let state = test_state(tests.len(), category == "unlinked", pass, fail);
            let open_bugs: Vec<Value> = s
                .links
                .iter()
                .filter(|l| is_bug(&l.issue_type))
                .filter_map(|l| bug_info.get(&l.key))
                .filter(|b| !b.done)
                .map(|b| json!({"key": b.key, "summary": b.summary, "type": b.issue_type, "status": b.status, "priority": b.priority}))
                .collect();
            let quick = quick_check(s);
            let fp = story_fp(s);
            let ai = saved.get(&s.key).map(|(f, v)| {
                let mut v = v.clone();
                v["outdated"] = json!(f != &fp);
                v
            });
            let verdict = match &ai {
                Some(v) if v["outdated"] == false => {
                    v["verdict"].as_str().unwrap_or("ok").to_string()
                }
                _ => quick_verdict(&quick).to_string(),
            };
            *k.entry("stories").or_default() += 1;
            if s.done {
                *k.entry("done").or_default() += 1;
            }
            if verdict == "not_ready" || verdict == "needs_work" {
                *k.entry("not_ready").or_default() += 1;
            }
            if matches!(state, "none" | "unlinked") {
                *k.entry("without_tests").or_default() += 1;
            }
            if state == "failing" {
                *k.entry("failing").or_default() += 1;
            }
            if state == "passing" {
                *k.entry("passing").or_default() += 1;
            }
            out.push(json!({
                "key": s.key, "summary": s.summary, "type": s.issue_type, "status": s.status,
                "done": s.done, "assignee": s.assignee, "priority": s.priority, "components": s.components,
                "fix_versions": s.fix_versions,
                "criteria": criteria(s).len(),
                "tests": tests, "runs": runs, "pass": pass, "fail": fail, "test_state": state,
                "category": category, "coverage_score": row.map(|r| r["coverage_score"].clone()),
                "bugs": open_bugs,
                "verdict": verdict, "quick": quick, "ai": ai,
                "state": states.get(&s.key),
            }));
        }
        let open_bugs = bugs.iter().filter(|b| !b.done).count();
        let sprint_json = sprint.as_ref().map(|s| {
            let left = days_between(&s.end, today);
            let total = match (days_between(&s.end, today), days_between(&s.start, today)) {
                (Some(e), Some(b)) => Some(e - b),
                _ => None,
            };
            json!({"id": s.id, "name": s.name, "state": s.state, "start": s.start, "end": s.end,
                   "goal": s.goal, "board": s.board, "days_left": left, "days_total": total})
        });
        Ok(json!({
            "project": project,
            "sprint": sprint_json,
            "open": id == "open",
            "release": id.strip_prefix(RELEASE),
            "stories": out,
            "bugs": bugs.iter().map(|b| json!({"key": b.key, "summary": b.summary, "type": b.issue_type,
                "status": b.status, "done": b.done, "priority": b.priority, "assignee": b.assignee})).collect::<Vec<_>>(),
            "other": other,
            "kpis": {
                "stories": k.get("stories").copied().unwrap_or(0),
                "done": k.get("done").copied().unwrap_or(0),
                "not_ready": k.get("not_ready").copied().unwrap_or(0),
                "without_tests": k.get("without_tests").copied().unwrap_or(0),
                "failing": k.get("failing").copied().unwrap_or(0),
                "passing": k.get("passing").copied().unwrap_or(0),
                "open_bugs": open_bugs,
            },
            "results": !last.is_empty(),
            "results_note": results_note,
            "analysed": !rows.is_empty(),
        }))
    }

    /// The AI's readiness check of one story, saved; an unchanged story keeps its saved check
    /// unless `force`.
    pub async fn check_readiness(&self, project: &str, key: &str, force: bool) -> Result<Value> {
        let s = self
            .jira
            .search(&format!("key in ({key})"), 1)
            .await?
            .into_iter()
            .find(|i| i.key == key)
            .ok_or_else(|| anyhow!("{key} was not found in Jira"))?;
        let fp = story_fp(&s);
        if !force {
            if let Some((f, v)) = self.store.readiness(project)?.remove(&s.key) {
                if f == fp {
                    return Ok(json!({"key": s.key, "ai": v, "cached": true}));
                }
            }
        }
        let kn = self.knowledge(project);
        let mut user = format!(
            "STORY {}: {}\nType: {} · Status: {}{}\nDescription:\n{}\nAcceptance criteria:\n{}\n",
            s.key,
            s.summary,
            s.issue_type,
            s.status,
            if s.components.is_empty() {
                String::new()
            } else {
                format!(" · Components: {}", s.components.join(", "))
            },
            fit::text(&s.key, &s.description, fit::STORY),
            if s.acceptance_criteria.trim().is_empty() {
                "(none)".to_string()
            } else {
                fit::text(&s.key, &s.acceptance_criteria, fit::CRITERIA)
            },
        );
        if !s.parent.is_empty() {
            user.push_str(&format!("Epic: {}\n", s.parent));
        }
        let system = format!(
            "{READINESS_SYSTEM}{}{}",
            kn.system_text(),
            language_rule(&self.s.output_language)
        );
        let mut r: Readiness = complete_json(self.ai.as_ref(), &system, &user).await?;
        if !["ready", "needs_work", "not_ready"].contains(&r.verdict.as_str()) {
            r.verdict = if r.problems.is_empty() {
                "ready".into()
            } else {
                "needs_work".into()
            };
        }
        r.problems.retain(|p| !p.text.trim().is_empty());
        for p in &mut r.problems {
            if !KINDS.contains(&p.kind.as_str()) {
                p.kind = "missing_limit".into();
            }
        }
        r.problems.truncate(8);
        let v = serde_json::to_value(&r)?;
        self.store.put_readiness(project, &s.key, &fp, &v)?;
        let mut v = v;
        v["checked_at"] = json!(crate::store::now());
        v["outdated"] = json!(false);
        Ok(json!({"key": s.key, "ai": v, "cached": false}))
    }

    /// Post the questions about a story as a comment in Jira (the tester's text).
    pub async fn post_readiness_questions(
        &self,
        project: &str,
        key: &str,
        text: &str,
    ) -> Result<Value> {
        let _writing = self.store.begin_write(project, "adding a comment")?;
        if self.s.dry_run {
            return Ok(json!({"dry_run": true}));
        }
        self.jira.add_comment(key, text).await?;
        Ok(json!({"ok": true, "dry_run": false}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(desc: &str, ac: &str) -> Issue {
        Issue {
            key: "X-1".into(),
            summary: "Search products".into(),
            description: desc.into(),
            acceptance_criteria: ac.into(),
            ..Default::default()
        }
    }

    #[test]
    fn vague_words_are_whole_words() {
        assert_eq!(
            vague_words("The page loads fast and is easy to use."),
            ["fast", "easy"]
        );
        assert!(vague_words("Breakfast menu; a quickstart guide").is_empty());
        assert_eq!(vague_words("Arama hızlı olmalı, vb."), ["hızlı", "vb"]);
        assert_eq!(vague_words("A user-friendly form"), ["user-friendly"]);
    }

    #[test]
    fn quick_check_finds_what_stops_tests() {
        let p = quick_check(&story("Shoppers search.", ""));
        assert_eq!(quick_verdict(&p), "not_ready");
        let p = quick_check(&story(
            "Shoppers search products by name from the header on every page of the shop.",
            "- Results appear fast\n- Matching is case-insensitive",
        ));
        assert_eq!(quick_verdict(&p), "needs_work");
        assert_eq!(p[0].text, "Words a test cannot check: fast.");
        let p = quick_check(&story(
            "Shoppers search products by name from the header on every page of the shop.",
            "- Results within 2 seconds\n- Matching is case-insensitive\n- No results shows a message",
        ));
        assert_eq!(quick_verdict(&p), "ok");
    }

    #[test]
    fn test_state_of_a_story() {
        assert_eq!(test_state(0, false, 0, 0), "none");
        assert_eq!(test_state(0, true, 0, 0), "unlinked");
        assert_eq!(test_state(2, false, 1, 1), "failing");
        assert_eq!(test_state(2, false, 0, 0), "not_run");
        assert_eq!(test_state(2, false, 2, 0), "passing");
        assert_eq!(test_state(2, false, 1, 0), "partly");
    }
}
