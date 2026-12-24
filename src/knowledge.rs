//! Project knowledge: what the AI knows about a project, which the user can read and correct.
//!
//! - The project brief the AI writes at each analysis. A field the user edits is locked: later
//!   analyses do not overwrite it, and a different AI version is shown as a proposal instead.
//! - What the team adds: a glossary, business rules, where things are in the application, what is
//!   out of scope, the test environment.
//! - Questions the AI asks after an analysis about what it had to guess; the answers become
//!   knowledge (and, when the user asks for it, a comment on the stories in Jira).
//!
//! Where it is used: rules, out of scope, environment and project-wide answers go into the
//! instructions of every story (so changing them re-analyses every story, like the house style);
//! glossary terms, facts about the application and answers about a story go into the prompt of the
//! stories they concern only.
//! Kept per project as the setting `knowledge:{project}`, on this computer only.
use std::collections::{BTreeSet, HashSet};

use anyhow::{anyhow, bail, Result};
use futures::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{complete_json, Entries, Learned, NoAnswers};
use crate::ai_work::Work;
use crate::analyzer::{clip, fingerprint, is_turkish, language_rule, Analyzer};
use crate::answer::jira_key;
use crate::models::{Issue, ProjectBrief};
use crate::store::Store;

pub const QUESTION_SYSTEM: &str = "You are a senior QA engineer who has just analysed a Jira \
project to write its test cases. You get the project brief, what the test team has already told \
you, and the stories (with their acceptance criteria). List the questions whose answers would most \
improve the tests: the things you had to guess.
Kinds: conflict (two stories, or a story and an NCR, say different things), limit (a number, size, \
time-out or limit is missing), term (a term or abbreviation is unclear), role (who may do it is \
unclear), rule (a business rule is missing), other.
For each: question (one clear question a product owner can answer), why (one sentence: what you had \
to guess, and where), stories (the keys it concerns; empty when it concerns the whole project), \
options (2-4 likely answers to select from, each a complete answer of at most 12 words; never \
empty: when you do not know, give the most plausible ones), kind, importance (high: affects many tests or a \
risky area; medium; low).
Do not ask what the team already answered, what a story states clearly, or what a tester does not \
need. Most important first.";

/// Bump when the prompt or the answer format changes, so cached answers are not re-used.
const QUESTIONS_VERSION: &str = "questions-2";
/// Stories per question request, requests per run, questions per request and open at a time.
const STORIES_PER_CALL: usize = 60;
const MAX_CALLS: usize = 4;
const QUESTIONS_PER_CALL: usize = 5;
const MAX_OPEN: usize = 12;
/// Limits on what the user enters.
pub(crate) const MAX_ITEMS: usize = 300;
const MAX_TEXT: usize = 1000;
/// Facts about the application in one prompt.
const MAX_FACTS: usize = 40;

pub const BRIEF_FIELDS: &[&str] = &[
    "summary",
    "modules",
    "user_roles",
    "key_risks",
    "known_problems",
];
pub const LISTS: &[&str] = &[
    "test_rules",
    "story_rules",
    "rules",
    "application",
    "out_of_scope",
    "environment",
];

pub const LESSON_SYSTEM: &str = "You are a senior QA lead. The test team rejected some test cases \
an AI suggested for their Jira project, each with a reason, and corrected others before accepting \
them (the AI's version, the team's version and, where a reviewer said it, what was asked for). Find what the rejections and corrections have in \
common and write general rules for suggesting test cases in this project that would have avoided them.
For each: rule (one short instruction to the AI that writes the tests, e.g. \"Do not suggest separate \
tests for message texts; check them in the functional test\"), why (one sentence: which rejections \
or corrections show it), examples (titles of 2-4 tests it covers).
Only patterns seen in at least two rejections or corrections. Do not repeat a rule the team already has. At most 5, \
the most useful first. None when there is no pattern.";

/// Bump when the lesson prompt or answer format changes.
const LESSONS_VERSION: &str = "lessons-3";
/// Corrected drafts kept per project.
const MAX_EDITS: usize = 300;
/// Rejections kept per project, and new ones with a reason that start learning after an analysis.
const MAX_REJECTIONS: usize = 500;
const LEARN_AFTER: usize = 3;

/// Why a test draft was rejected: code → what the AI is told.
pub const REJECT_REASONS: &[(&str, &str)] = &[
    ("duplicate", "duplicates an existing test"),
    ("out_of_scope", "out of scope for this team"),
    (
        "wrong",
        "misunderstands the story (wrong steps or expected result)",
    ),
    ("trivial", "too small or not worth a separate test"),
    ("not_testable", "cannot be tested like this"),
    ("other", "other"),
];

/// Answers to show for a question.
fn likely(options: &[String]) -> Vec<String> {
    let l = options.iter().map(|o| clip(o.trim(), 200));
    l.filter(|o| !o.is_empty()).take(MAX_LIKELY).collect()
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Lessons {
    pub lessons: Vec<Lesson>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Lesson {
    pub rule: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub examples: Vec<String>,
}

/// A test case as one line for the lesson prompt: what a correction changed is visible in it.
fn test_line(t: &crate::models::SuggestedTest) -> String {
    let steps: Vec<String> = t
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {} → {}", i + 1, s.action.trim(), s.expected.trim()))
        .collect();
    clip(
        &format!(
            "{} | {} | {}{} | steps: {}",
            t.title.trim(),
            t.test_type,
            t.priority,
            if t.preconditions.trim().is_empty() {
                String::new()
            } else {
                format!(" | before: {}", t.preconditions.trim())
            },
            steps.join("; ")
        ),
        900,
    )
}

fn reason_text(code: &str) -> &'static str {
    REJECT_REASONS
        .iter()
        .find(|(c, _)| *c == code)
        .map_or("other", |(_, t)| t)
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Questions {
    pub questions: Vec<Question>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Question {
    pub question: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub stories: Vec<String>,
    /// Has to be there, so that a server that enforces the form does not let a model leave it out
    pub options: Vec<String>,
    #[serde(default)]
    #[schemars(extend("enum" = ["conflict", "limit", "term", "role", "rule", "other"]))]
    pub kind: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["high", "medium", "low"]))]
    pub importance: String,
}

/// Likely answers to questions that came without.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct LikelyAnswers {
    pub questions: Vec<LikelyAnswer>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct LikelyAnswer {
    /// The number of the question
    pub n: u32,
    pub options: Vec<String>,
}

const LIKELY_SYSTEM: &str = "A test team has open questions about its Jira project. For each \
numbered question, write options: 2-4 likely answers the team can select with one click. Each is a \
complete answer of at most 12 words, and they differ clearly from each other. You need not know \
which one is right: take the most plausible ones from the stories and from common practice. No \
\"other\", \"unknown\" or \"to be decided\". Answer every question; n is its number.";
/// Bump when this prompt or its answer format changes.
const LIKELY_VERSION: &str = "likely-1";
/// Answers offered for a question.
const MAX_LIKELY: usize = 4;

/// The parts of the knowledge a prompt needs, read once per run.
#[derive(Debug, Default, Clone)]
pub struct Knowledge {
    /// (term, meaning)
    pub glossary: Vec<(String, String)>,
    pub rules: Vec<String>,
    /// Where things are in the application and what they are called ("Export is in the toolbar of
    /// the order list").
    pub application: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub environment: Vec<String>,
    /// (question, answer, stories)
    pub answers: Vec<(String, String, Vec<String>)>,
    /// How the team wants test cases written (learned from rejections or added by hand).
    pub test_rules: Vec<String>,
    /// How the team wants user stories written and cut (missing stories only).
    pub story_rules: Vec<String>,
    /// Rejected test drafts: (story, title, why).
    pub rejected: Vec<(String, String, String)>,
    /// What the standards the project uses say.
    pub clauses: crate::standards::cite::Clauses,
}

fn setting_key(project: &str) -> String {
    format!("knowledge:{project}")
}

/// The team's own terms of a project, as (term, meaning).
pub(crate) fn own_terms(store: &Store, project: &str) -> Result<Vec<(String, String)>> {
    let v = store.get_setting(&setting_key(project))?;
    let v = v.unwrap_or(Value::Null);
    let all = v["glossary"].as_array().into_iter().flatten();
    let of = |g: &Value, f: &str| g[f].as_str().map(String::from);
    Ok(all
        .filter_map(|g| Some((of(g, "term")?, of(g, "meaning")?)))
        .collect())
}

fn now() -> String {
    crate::dates::stamp_exact()
}

fn question_id(text: &str) -> String {
    let norm: String = text
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    format!("q{}", &fingerprint(&[&norm])[..10])
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["text"].as_str())
        .map(String::from)
        .collect()
}

/// Shared words of two texts (Dice), to recognise a question asked again in other words.
pub(crate) fn similar(a: &str, b: &str) -> f32 {
    let (x, y) = (crate::stories::words(a), crate::stories::words(b));
    if x.is_empty() || y.is_empty() {
        return 0.0;
    }
    2.0 * x.intersection(&y).count() as f32 / (x.len() + y.len()) as f32
}

fn same_text(entry: &Value, text: &str) -> bool {
    let plain = crate::answer::plain;
    entry["text"]
        .as_str()
        .is_some_and(|t| plain(t) == plain(text))
}

/// Does `text` mention `term` as a word (case ignored)?
pub(crate) fn mentions(text: &str, term: &str) -> bool {
    let t = term.trim().to_lowercase();
    if t.is_empty() {
        return false;
    }
    let hay = text.to_lowercase();
    hay.match_indices(&t).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + t.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// Words of a fact about the application that do not say what it is about.
const PLACES: &[&str] = &[
    "button",
    "buttons",
    "menu",
    "screen",
    "window",
    "dialog",
    "field",
    "left",
    "right",
    "corner",
    "above",
    "below",
    "under",
    "next",
    "there",
    "called",
    "named",
    "label",
    "icon",
    "link",
    "list",
    "düğme",
    "düğmesi",
    "buton",
    "butonu",
    "ekran",
    "ekranı",
    "ekranında",
    "menü",
    "menüsü",
    "sayfa",
    "sayfası",
    "sayfasında",
    "altında",
    "üstünde",
    "sağda",
    "solda",
    "sağ",
    "sol",
    "değil",
    "yanında",
    "alan",
    "alanı",
    "içinde",
    "liste",
    "not",
];

/// Whether a fact about the application concerns `text`: they share a word that says something.
/// Words with different endings count ("sipariş" and "siparişler").
fn concerns(fact: &str, text: &BTreeSet<String>) -> bool {
    let start = |w: &str| w.chars().take(5).collect::<String>();
    let of = crate::stories::words(fact);
    of.iter()
        .filter(|w| w.chars().count() >= 4 && !PLACES.contains(&w.as_str()))
        .any(|w| {
            text.contains(w)
                || (w.chars().count() >= 5
                    && text
                        .iter()
                        .any(|t| t.chars().count() >= 5 && start(t) == start(w)))
        })
}

impl Knowledge {
    /// The facts about the application that `text` concerns, as part of a prompt.
    pub fn application_text(&self, text: &str) -> String {
        let said = crate::stories::words(text);
        let facts: Vec<String> = self
            .application
            .iter()
            .filter(|f| concerns(f, &said))
            .take(MAX_FACTS)
            .map(|f| format!("- {f}"))
            .collect();
        if facts.is_empty() {
            return String::new();
        }
        format!(
            "Where things are in the application (from the team; use these names and places):\n{}",
            facts.join("\n")
        )
    }

    /// For the instructions of every story: rules, out of scope, environment, project answers.
    pub fn system_text(&self) -> String {
        let mut out = Vec::new();
        let list = |title: &str, v: &[String]| {
            (!v.is_empty()).then(|| {
                format!(
                    "{title}:\n{}",
                    v.iter()
                        .map(|x| format!("- {x}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            })
        };
        out.extend(list(
            "How the team wants test cases (follow it)",
            &self.test_rules,
        ));
        out.extend(list("Business rules", &self.rules));
        out.extend(list(
            "Out of scope (do not suggest tests for it)",
            &self.out_of_scope,
        ));
        out.extend(list("Test environment and data", &self.environment));
        let general: Vec<String> = self
            .answers
            .iter()
            .filter(|(_, _, s)| s.is_empty())
            .map(|(q, a, _)| format!("{q} → {a}"))
            .collect();
        out.extend(list("Answers from the team", &general));
        if out.is_empty() {
            return String::new();
        }
        format!(
            "\n\nTEAM KNOWLEDGE (confirmed by the project's test team: follow it over your own \
             assumptions)\n{}",
            out.join("\n")
        )
    }

    /// For one story's prompt: the glossary terms it uses and the answers about it.
    pub fn story_text(&self, key: &str, text: &str) -> String {
        let mut out = Vec::new();
        let terms: Vec<String> = self
            .glossary
            .iter()
            .filter(|(t, _)| mentions(text, t))
            .map(|(t, m)| format!("- {t}: {m}"))
            .collect();
        if !terms.is_empty() {
            out.push(format!(
                "Terms used in it (team glossary):\n{}",
                terms.join("\n")
            ));
        }
        let facts = self.application_text(text);
        if !facts.is_empty() {
            out.push(facts);
        }
        let clauses = self.clauses.text_for(text);
        if !clauses.is_empty() {
            out.push(clauses);
        }
        let answers: Vec<String> = self
            .answers
            .iter()
            .filter(|(_, _, s)| s.iter().any(|k| k == key))
            .map(|(q, a, _)| format!("- {q} → {a}"))
            .collect();
        if !answers.is_empty() {
            out.push(format!(
                "Answers from the team about it (follow them):\n{}",
                answers.join("\n")
            ));
        }
        let rejected: Vec<String> = self
            .rejected
            .iter()
            .filter(|(k, _, _)| k == key)
            .map(|(_, t, why)| format!("- {t} ({why})"))
            .collect();
        if !rejected.is_empty() {
            out.push(format!(
                "Tests the team rejected for it (do not suggest them, or anything like them, again):\n{}",
                rejected.join("\n")
            ));
        }
        out.join("\n")
    }

    /// For a prompt about a group of items (missing stories, specifications): everything that is
    /// global, and the glossary terms and story answers that `text` concerns.
    pub fn text_for(&self, text: &str) -> String {
        let mut s = self.system_text();
        s.push_str(&self.story_rules_text());
        let terms: Vec<String> = self
            .glossary
            .iter()
            .filter(|(t, _)| mentions(text, t))
            .map(|(t, m)| format!("- {t}: {m}"))
            .collect();
        let answers: Vec<String> = self
            .answers
            .iter()
            .filter(|(_, _, st)| st.iter().any(|k| mentions(text, k)))
            .map(|(q, a, _)| format!("- {q} → {a}"))
            .collect();
        if !terms.is_empty() {
            s.push_str(&format!("\nGlossary:\n{}", terms.join("\n")));
        }
        let facts = self.application_text(text);
        if !facts.is_empty() {
            s.push_str(&format!("\n{facts}"));
        }
        let clauses = self.clauses.text_for(text);
        if !clauses.is_empty() {
            s.push_str(&format!("\n{clauses}"));
        }
        if !answers.is_empty() {
            s.push_str(&format!(
                "\nAnswers about these items:\n{}",
                answers.join("\n")
            ));
        }
        s
    }

    /// For prompts that find, cut or write user stories: how the team wants them.
    pub fn story_rules_text(&self) -> String {
        if self.story_rules.is_empty() {
            return String::new();
        }
        format!(
            "\n\nHOW THE TEAM WANTS USER STORIES (follow it over the general rules above):\n{}",
            self.story_rules
                .iter()
                .map(|r| format!("- {r}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    pub fn is_empty(&self) -> bool {
        self.glossary.is_empty()
            && self.rules.is_empty()
            && self.application.is_empty()
            && self.out_of_scope.is_empty()
            && self.environment.is_empty()
            && self.answers.is_empty()
            && self.test_rules.is_empty()
            && self.story_rules.is_empty()
            && self.rejected.is_empty()
    }
}

/// A brief field as JSON, for comparing and showing.
fn brief_field(b: &ProjectBrief, f: &str) -> Value {
    match f {
        "summary" => json!(b.summary),
        "modules" => json!(b.modules),
        "user_roles" => json!(b.user_roles),
        "key_risks" => json!(b.key_risks),
        "known_problems" => json!(b.known_problems),
        _ => Value::Null,
    }
}

fn clean_list(v: &Value, what: &str) -> Result<Vec<String>> {
    let a = v
        .as_array()
        .ok_or_else(|| anyhow!("{what} must be a list"))?;
    if a.len() > MAX_ITEMS {
        bail!("{what}: at most {MAX_ITEMS} entries");
    }
    let mut out = Vec::new();
    for x in a {
        let t = x
            .as_str()
            .ok_or_else(|| anyhow!("{what} must be a list of texts"))?
            .trim();
        if t.chars().count() > MAX_TEXT {
            bail!("{what}: an entry is too long (at most {MAX_TEXT} characters)");
        }
        if !t.is_empty() && !out.iter().any(|o: &String| o.eq_ignore_ascii_case(t)) {
            out.push(t.to_string());
        }
    }
    Ok(out)
}

impl Analyzer {
    pub(crate) fn knowledge_raw(&self, project: &str) -> Result<Value> {
        Ok(self
            .store
            .get_setting(&setting_key(project))?
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})))
    }

    pub(crate) fn put_knowledge(&self, project: &str, mut v: Value) -> Result<()> {
        v["updated_at"] = json!(now());
        self.store.put_setting(&setting_key(project), &v)
    }

    /// The knowledge for prompts.
    pub fn knowledge(&self, project: &str) -> Knowledge {
        let v = match self.knowledge_raw(project) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("project knowledge not read: {e:#}");
                return Knowledge::default();
            }
        };
        let clauses = self.store.clauses_of(project).unwrap_or_else(|e| {
            tracing::warn!("the standards of {project} not read: {e:#}");
            Default::default()
        });
        let mut k = Knowledge {
            glossary: v["glossary"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|g| {
                    Some((
                        g["term"].as_str()?.to_string(),
                        g["meaning"].as_str()?.to_string(),
                    ))
                })
                .collect(),
            rules: texts(&v["rules"]),
            application: texts(&v["application"]),
            out_of_scope: texts(&v["out_of_scope"]),
            environment: texts(&v["environment"]),
            test_rules: texts(&v["test_rules"]),
            story_rules: texts(&v["story_rules"]),
            rejected: v["rejections"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    let note = r["note"].as_str().unwrap_or("").trim();
                    let why = reason_text(r["reason"].as_str().unwrap_or("other"));
                    Some((
                        r["covers"].as_str()?.to_string(),
                        r["title"].as_str()?.to_string(),
                        if note.is_empty() {
                            why.to_string()
                        } else {
                            format!("{why}: {note}")
                        },
                    ))
                })
                .collect(),
            answers: v["answers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| {
                    Some((
                        a["question"].as_str()?.to_string(),
                        a["answer"].as_str()?.to_string(),
                        a["stories"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|k| k.as_str().map(String::from))
                            .collect(),
                    ))
                })
                .collect(),
            clauses,
        };
        // the team's own meaning of a term comes first
        for (t, m) in std::mem::take(&mut k.clauses.terms) {
            if !k.glossary.iter().any(|(x, _)| x.eq_ignore_ascii_case(&t)) {
                k.glossary.push((t, m));
            }
        }
        k
    }

    /// Keep the AI's brief, and return the brief to use: the user's fields where they set them.
    pub fn effective_brief(&self, project: &str, ai: &ProjectBrief) -> ProjectBrief {
        let mut v = match self.knowledge_raw(project) {
            Ok(v) => v,
            Err(_) => return ai.clone(),
        };
        v["ai_brief"] = json!(ai);
        if let Err(e) = self.put_knowledge(project, v.clone()) {
            tracing::warn!("project knowledge not saved: {e:#}");
        }
        Self::merge_brief(&v, ai)
    }

    fn merge_brief(v: &Value, ai: &ProjectBrief) -> ProjectBrief {
        let mine = &v["brief"];
        let list = |f: &str, dflt: &Vec<String>| -> Vec<String> {
            match mine[f].as_array() {
                Some(a) => a
                    .iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect(),
                None => dflt.clone(),
            }
        };
        ProjectBrief {
            summary: mine["summary"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| ai.summary.clone()),
            modules: list("modules", &ai.modules),
            user_roles: list("user_roles", &ai.user_roles),
            key_risks: list("key_risks", &ai.key_risks),
            known_problems: list("known_problems", &ai.known_problems),
        }
    }

    /// Everything for the Project knowledge page: the brief in use, which fields are yours, the
    /// AI's proposals for them, the lists, the questions and the answers.
    pub fn knowledge_view(&self, project: &str) -> Result<Value> {
        let v = self.knowledge_raw(project)?;
        let ai: Option<ProjectBrief> =
            serde_json::from_value(v["ai_brief"].clone())
                .ok()
                .or_else(|| {
                    self.store
                        .latest_report(project)
                        .ok()
                        .flatten()
                        .and_then(|r| serde_json::from_value(r["brief"].clone()).ok())
                });
        let brief = ai.as_ref().map(|a| Self::merge_brief(&v, a));
        let mut proposals = serde_json::Map::new();
        if let Some(a) = &ai {
            for f in BRIEF_FIELDS {
                let theirs = brief_field(a, f);
                let mine = &v["brief"][*f];
                if !mine.is_null() && *mine != theirs && v["dismissed"][*f] != theirs {
                    proposals.insert(f.to_string(), theirs);
                }
            }
        }
        let questions: Vec<Value> = v["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|q| q["status"] == "open")
            .cloned()
            .collect();
        Ok(json!({
            "project": project,
            "brief": brief,
            "has_brief": ai.is_some(),
            "mine": BRIEF_FIELDS.iter().filter(|f| !v["brief"][**f].is_null()).collect::<Vec<_>>(),
            "proposals": proposals,
            "glossary": v["glossary"].as_array().cloned().unwrap_or_default(),
            "rules": v["rules"].as_array().cloned().unwrap_or_default(),
            "application": v["application"].as_array().cloned().unwrap_or_default(),
            "out_of_scope": v["out_of_scope"].as_array().cloned().unwrap_or_default(),
            "environment": v["environment"].as_array().cloned().unwrap_or_default(),
            "test_rules": v["test_rules"].as_array().cloned().unwrap_or_default(),
            "story_rules": v["story_rules"].as_array().cloned().unwrap_or_default(),
            "rejections": Self::rejection_summary(&v),
            "lessons": v["lessons"].as_array().map(|a| a.iter().filter(|l| l["status"] == "open").cloned().collect::<Vec<_>>()).unwrap_or_default(),
            "lessons_at": v["lessons_at"],
            "answers": v["answers"].as_array().cloned().unwrap_or_default(),
            "questions": questions,
            "questions_at": v["questions_at"],
            "dismissed_questions": v["questions"].as_array().map_or(0, |a| a.iter().filter(|q| q["status"] == "dismissed").count()),
            "updated_at": v["updated_at"],
            "sharing": self.exchange_status(project, &crate::sharing::normal(&v)),
        }))
    }

    /// Change the brief and the lists. `brief.<field>` null gives the field back to the AI.
    /// The lists are replaced: glossary `[{term, meaning}]`, the others lists of texts.
    pub fn update_knowledge(&self, project: &str, patch: &Value) -> Result<Value> {
        let mut v = self.knowledge_raw(project)?;
        if let Some(b) = patch.get("brief").and_then(Value::as_object) {
            for (f, val) in b {
                if !BRIEF_FIELDS.contains(&f.as_str()) {
                    bail!("unknown brief field {f}");
                }
                let new = if val.is_null() {
                    Value::Null
                } else if f == "summary" {
                    let s = val
                        .as_str()
                        .ok_or_else(|| anyhow!("the summary must be a text"))?;
                    if s.chars().count() > 4000 {
                        bail!("the summary is too long (at most 4000 characters)");
                    }
                    json!(s.trim())
                } else {
                    json!(clean_list(val, f)?)
                };
                v["brief"][f] = new;
            }
        }
        if let Some(g) = patch.get("glossary") {
            let a = g
                .as_array()
                .ok_or_else(|| anyhow!("glossary must be a list"))?;
            if a.len() > MAX_ITEMS {
                bail!("glossary: at most {MAX_ITEMS} entries");
            }
            let old = v["glossary"].as_array().cloned().unwrap_or_default();
            let mut out: Vec<Value> = Vec::new();
            for x in a {
                let term = x["term"].as_str().unwrap_or("").trim();
                let meaning = x["meaning"].as_str().unwrap_or("").trim();
                if term.is_empty() || meaning.is_empty() {
                    continue;
                }
                if term.chars().count() > 100 || meaning.chars().count() > MAX_TEXT {
                    bail!("glossary: an entry is too long");
                }
                if out.iter().any(|o| {
                    o["term"]
                        .as_str()
                        .is_some_and(|t| t.eq_ignore_ascii_case(term))
                }) {
                    bail!("glossary: \"{term}\" is there twice");
                }
                let same = old
                    .iter()
                    .find(|o| o["term"] == term && o["meaning"] == meaning);
                out.push(json!({
                    "term": term, "meaning": meaning,
                    "at": same.map_or_else(|| json!(now()), |o| o["at"].clone()),
                }));
            }
            v["glossary"] = json!(out);
        }
        for list in LISTS {
            if let Some(l) = patch.get(*list) {
                let old = v[*list].as_array().cloned().unwrap_or_default();
                v[*list] = json!(clean_list(l, list)?
                    .into_iter()
                    .map(|t| {
                        let same = old.iter().find(|o| o["text"] == t.as_str());
                        same.cloned()
                            .unwrap_or_else(|| json!({"text": t, "at": now()}))
                    })
                    .collect::<Vec<_>>());
            }
        }
        self.put_knowledge(project, v)?;
        self.knowledge_view(project)
    }

    /// Add one entry to a list of the knowledge, unless it is there already.
    pub fn remember(&self, project: &str, list: &str, text: &str) -> Result<()> {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !LISTS.contains(&list) {
            bail!("unknown knowledge list {list}");
        }
        if text.is_empty() || text.chars().count() > MAX_TEXT {
            bail!("an entry has 1 to {MAX_TEXT} characters");
        }
        self.store.change_setting(&setting_key(project), |old| {
            let mut v = old.filter(Value::is_object).unwrap_or_else(|| json!({}));
            let mut all = v[list].as_array().cloned().unwrap_or_default();
            if !all.iter().any(|x| same_text(x, &text)) {
                if all.len() >= MAX_ITEMS {
                    bail!("{list}: at most {MAX_ITEMS} entries");
                }
                all.push(json!({"text": text, "at": now()}));
                v[list] = json!(all);
                v["updated_at"] = json!(now());
            }
            Ok(v)
        })?;
        Ok(())
    }

    /// Whether a list of the knowledge has this entry.
    pub fn remembers(knowledge: &Value, list: &str, text: &str) -> bool {
        let its = knowledge[list].as_array().into_iter().flatten();
        its.into_iter().any(|x| same_text(x, text))
    }

    /// Take the AI's version of a field you edited, or keep yours and stop showing that version.
    pub fn brief_proposal(&self, project: &str, field: &str, accept: bool) -> Result<Value> {
        if !BRIEF_FIELDS.contains(&field) {
            bail!("unknown brief field {field}");
        }
        let mut v = self.knowledge_raw(project)?;
        let ai: ProjectBrief = serde_json::from_value(v["ai_brief"].clone())
            .map_err(|_| anyhow!("no proposal for {field}"))?;
        if accept {
            v["brief"][field] = Value::Null;
        } else {
            v["dismissed"][field] = brief_field(&ai, field);
        }
        self.put_knowledge(project, v)?;
        self.knowledge_view(project)
    }

    /// Answer a question (it becomes knowledge); with `comment`, also as a comment on the
    /// stories it concerns (not in dry run).
    pub async fn answer_question(
        &self,
        project: &str,
        id: &str,
        answer: &str,
        comment: bool,
    ) -> Result<Value> {
        let answer = answer.trim();
        if answer.is_empty() {
            bail!("write an answer first");
        }
        if answer.chars().count() > MAX_TEXT {
            bail!("the answer is too long (at most {MAX_TEXT} characters)");
        }
        let v = self.knowledge_raw(project)?;
        let q = v["questions"]
            .as_array()
            .and_then(|a| a.iter().find(|q| q["id"] == id))
            .cloned()
            .ok_or_else(|| anyhow!("no question {id}"))?;
        let stories: Vec<String> = q["stories"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| k.as_str().map(String::from))
            .collect();
        // the comment first: when Jira refuses, the answer is still kept
        let mut commented: Vec<String> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        if comment && !stories.is_empty() {
            let (lq, la) = if is_turkish(&self.s.output_language) {
                ("Test ekibinin sorusu", "Cevap")
            } else {
                ("Question from the test team", "Answer")
            };
            let body = format!(
                "{lq}: {}\n{la}: {answer}\n_(Jira Test Assistant)_",
                q["question"].as_str().unwrap_or("")
            );
            for k in &stories {
                if self.s.dry_run {
                    tracing::info!("[dry-run] would comment on {k}");
                    continue;
                }
                match self.jira.add_comment(k, &body).await {
                    Ok(()) => commented.push(k.clone()),
                    Err(e) => warnings.push(format!("{k}: comment not added ({e:#})")),
                }
            }
        }
        let mut v = self.knowledge_raw(project)?;
        let entry = json!({
            "id": id, "question": q["question"], "answer": answer, "stories": stories,
            "kind": q["kind"], "at": now(), "commented": commented,
        });
        let mut answers = v["answers"].as_array().cloned().unwrap_or_default();
        answers.retain(|a| a["id"] != id);
        answers.insert(0, entry.clone());
        v["answers"] = json!(answers);
        if let Some(q) = v["questions"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|q| q["id"] == id))
        {
            q["status"] = json!("answered");
        }
        self.put_knowledge(project, v)?;
        Ok(
            json!({"answer": entry, "dry_run": comment && self.s.dry_run && !stories.is_empty(), "warnings": warnings}),
        )
    }

    pub fn dismiss_question(&self, project: &str, id: &str) -> Result<Value> {
        let mut v = self.knowledge_raw(project)?;
        let q = v["questions"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|q| q["id"] == id))
            .ok_or_else(|| anyhow!("no question {id}"))?;
        q["status"] = json!("dismissed");
        self.put_knowledge(project, v)?;
        self.knowledge_view(project)
    }

    /// Change an answer, or delete it (`None`).
    pub fn edit_answer(&self, project: &str, id: &str, answer: Option<&str>) -> Result<Value> {
        let mut v = self.knowledge_raw(project)?;
        let mut answers = v["answers"].as_array().cloned().unwrap_or_default();
        let i = answers
            .iter()
            .position(|a| a["id"] == id)
            .ok_or_else(|| anyhow!("no answer {id}"))?;
        match answer.map(str::trim) {
            Some("") => bail!("write an answer first"),
            Some(a) if a.chars().count() > MAX_TEXT => {
                bail!("the answer is too long (at most {MAX_TEXT} characters)")
            }
            Some(a) => {
                answers[i]["answer"] = json!(a);
                answers[i]["at"] = json!(now());
            }
            None => {
                answers.remove(i);
            }
        }
        v["answers"] = json!(answers);
        self.put_knowledge(project, v)?;
        self.knowledge_view(project)
    }

    /// Ask the AI what it had to guess. Questions answered or dismissed before (also in other
    /// words) are not asked again; open ones from earlier are replaced by the new list.
    pub async fn ask_questions(
        &self,
        project: &str,
        brief: &ProjectBrief,
        reqs: &[Issue],
        ncrs: &[Issue],
    ) -> Result<usize> {
        if reqs.is_empty() {
            return Ok(0);
        }
        let k = self.knowledge(project);
        let v = self.knowledge_raw(project)?;
        let old: Vec<Value> = v["questions"].as_array().cloned().unwrap_or_default();
        let closed: Vec<&Value> = old.iter().filter(|q| q["status"] != "open").collect();
        let mut head = format!(
            "Project {project}.\nPROJECT BRIEF\n{}\nModules: {}\nRoles: {}\n",
            brief.summary,
            brief.modules.join(", "),
            brief.user_roles.join(", ")
        );
        let told = k.system_text();
        if !told.is_empty() {
            head.push_str(&told);
            head.push('\n');
        }
        if !k.glossary.is_empty() {
            head.push_str(&format!(
                "Glossary: {}\n",
                k.glossary
                    .iter()
                    .map(|(t, m)| format!("{t} = {m}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        let story_answers: Vec<String> = k
            .answers
            .iter()
            .filter(|(_, _, s)| !s.is_empty())
            .map(|(q, a, s)| format!("- [{}] {q} → {a}", s.join(", ")))
            .collect();
        if !story_answers.is_empty() || !closed.is_empty() {
            head.push_str("ALREADY ANSWERED OR NOT RELEVANT (do not ask again):\n");
            head.push_str(&story_answers.join("\n"));
            for q in &closed {
                head.push_str(&format!("\n- {}", q["question"].as_str().unwrap_or("")));
            }
            head.push('\n');
        }
        if !ncrs.is_empty() {
            head.push_str("NON-CONFORMANCE REPORTS:\n");
            for n in ncrs.iter().take(30) {
                head.push_str(&format!("- {} {}\n", n.key, clip(&n.summary, 120)));
            }
        }
        head.push_str(&format!(
            "\nAt most {QUESTIONS_PER_CALL} questions.\n\nSTORIES"
        ));
        let calls: Vec<Vec<(String, String)>> = reqs
            .chunks(STORIES_PER_CALL)
            .take(MAX_CALLS)
            .map(|chunk| {
                let entry = |r: &Issue| {
                    let text = format!(
                        "=== {} [{}] {}\n{}",
                        r.key,
                        r.issue_type,
                        r.summary,
                        clip(
                            &format!("{} {}", r.description, r.acceptance_criteria)
                                .replace('\n', " "),
                            1200
                        )
                    );
                    (r.key.clone(), text)
                };
                chunk.iter().map(entry).collect()
            })
            .collect();
        let system = format!(
            "{QUESTION_SYSTEM}{}",
            language_rule(&self.s.output_language)
        );
        let (head, system, learned) = (&head, &system, &Learned::default());
        // the questions, the stories the AI did not answer about, and why
        type Answered = (Vec<Question>, usize, Option<anyhow::Error>);
        let answers: Vec<Answered> = stream::iter(calls)
            .map(|entries| async move {
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head,
                    entries,
                    learned,
                    stop: &|| false,
                };
                let user = question.whole();
                let fp =
                    self.fingerprint(Work::Checks, &format!("{QUESTIONS_VERSION}{system}"), &user);
                let item = format!("questions:{}", &fp[..16]);
                let saved = self.store.cached_result(project, &item, &fp).ok().flatten();
                if let Some(q) = saved.and_then(|v| serde_json::from_value::<Questions>(v).ok()) {
                    return (q.questions, 0, None);
                }
                let r = question.together::<Questions>().await;
                let questions: Vec<Question> =
                    r.answers.into_iter().flat_map(|q| q.questions).collect();
                if r.failed == 0 {
                    let v = json!({ "questions": questions });
                    let _ = self.store.put_cached_result(project, &item, &fp, &v);
                }
                (questions, r.failed, r.error)
            })
            .buffer_unordered(2)
            .collect()
            .await;
        let of = reqs.len().min(STORIES_PER_CALL * MAX_CALLS);
        let failed: usize = answers.iter().map(|a| a.1).sum();
        let (mut new, mut why) = (vec![], None);
        for (questions, _, e) in answers {
            new.extend(questions);
            why = why.or(e);
        }
        if failed == of {
            return Err(NoAnswers {
                what: "stories",
                of,
                why: why.map_or_else(String::new, |e| format!("{e:#}")),
            }
            .into());
        }
        let keys: HashSet<&str> = reqs.iter().map(|r| r.key.as_str()).collect();
        let rank = |q: &Question| match q.importance.trim().to_lowercase().as_str() {
            "high" => 0,
            "medium" => 1,
            _ => 2,
        };
        new.sort_by_key(rank);
        let asked_before = |text: &str| {
            closed
                .iter()
                .any(|q| similar(q["question"].as_str().unwrap_or(""), text) >= 0.6)
                || k.answers.iter().any(|(q, _, _)| similar(q, text) >= 0.6)
        };
        let mut out: Vec<Value> = closed.iter().map(|q| (*q).clone()).collect();
        let mut open = 0;
        let today = now();
        for q in new {
            let text = q.question.trim();
            if text.is_empty() || asked_before(text) {
                continue;
            }
            let id = question_id(text);
            if out.iter().any(|o| {
                o["id"] == id.as_str() || similar(o["question"].as_str().unwrap_or(""), text) >= 0.6
            }) {
                continue;
            }
            if open >= MAX_OPEN {
                break;
            }
            let stories: Vec<String> = q
                .stories
                .iter()
                .map(|s| jira_key(s))
                .filter(|s| keys.contains(s.as_str()))
                .collect();
            let kind = match q.kind.trim().to_lowercase().as_str() {
                k @ ("conflict" | "limit" | "term" | "role" | "rule") => k.to_string(),
                _ => "other".into(),
            };
            let importance = match rank(&q) {
                0 => "high",
                1 => "medium",
                _ => "low",
            };
            // an open question asked before keeps its date
            let at = old
                .iter()
                .find(|o| o["id"] == id.as_str())
                .map_or_else(|| json!(today), |o| o["asked_at"].clone());
            out.push(json!({
                "id": id, "question": clip(text, 500), "why": clip(q.why.trim(), 400),
                "stories": stories,
                "options": likely(&q.options),
                "kind": kind, "importance": importance, "status": "open", "asked_at": at,
            }));
            open += 1;
        }
        // the AI did not answer about some stories: the questions from earlier stay
        for o in old.iter().filter(|o| failed > 0 && o["status"] == "open") {
            let text = o["question"].as_str().unwrap_or("");
            let same = |q: &Value| similar(q["question"].as_str().unwrap_or(""), text) >= 0.6;
            if open < MAX_OPEN && !out.iter().any(same) {
                out.push(o.clone());
                open += 1;
            }
        }
        self.add_likely_answers(project, brief, reqs, &mut out)
            .await;
        let mut v = self.knowledge_raw(project)?;
        v["questions"] = json!(out);
        v["questions_at"] = json!(today);
        self.put_knowledge(project, v)?;
        Ok(open)
    }

    /// Ask for likely answers to the open questions that have none. Without an answer of the AI
    /// they stay as they are: the user writes the answer.
    async fn add_likely_answers(
        &self,
        project: &str,
        brief: &ProjectBrief,
        reqs: &[Issue],
        questions: &mut [Value],
    ) {
        let bare = |q: &Value| {
            q["status"] == "open" && q["options"].as_array().is_none_or(|o| o.is_empty())
        };
        let open: Vec<usize> = (0..questions.len())
            .filter(|i| bare(&questions[*i]))
            .collect();
        if open.is_empty() {
            return;
        }
        let one_line = |t: &str, most: usize| clip(&t.replace(['\n', '\r'], " "), most);
        let entry = |(n, i): (usize, &usize)| {
            let q = &questions[*i];
            let mut t = format!(
                "=== {}\nQuestion: {}\nWhy: {}",
                n + 1,
                one_line(q["question"].as_str().unwrap_or(""), 500),
                one_line(q["why"].as_str().unwrap_or(""), 400)
            );
            for k in q["stories"].as_array().into_iter().flatten().take(2) {
                if let Some(r) = reqs.iter().find(|r| k == r.key.as_str()) {
                    let text = format!("{} {}", r.description, r.acceptance_criteria);
                    t.push_str(&format!(
                        "\nStory {}: {}. {}",
                        r.key,
                        one_line(&r.summary, 200),
                        one_line(&text, 800)
                    ));
                }
            }
            ((n + 1).to_string(), t)
        };
        let entries: Vec<(String, String)> = open.iter().enumerate().map(entry).collect();
        let head = format!(
            "Project {project}.\n{}\nModules: {}\nRoles: {}\n\nQUESTIONS",
            brief.summary,
            brief.modules.join(", "),
            brief.user_roles.join(", ")
        );
        let system = format!("{LIKELY_SYSTEM}{}", language_rule(&self.s.output_language));
        let question = Entries {
            ai: self.ai.as_ref(),
            system: &system,
            head: &head,
            entries,
            learned: &Learned::default(),
            stop: &|| false,
        };
        let fp = self.fingerprint(
            Work::Checks,
            &format!("{LIKELY_VERSION}{system}"),
            &question.whole(),
        );
        let item = format!("likely-answers:{}", &fp[..16]);
        let saved = self.store.cached_result(project, &item, &fp).ok().flatten();
        let saved = saved.and_then(|v| serde_json::from_value::<Vec<LikelyAnswer>>(v).ok());
        let found = match saved {
            Some(l) => l,
            None => {
                let r = question
                    .each(false, |a: LikelyAnswers| {
                        let some = a.questions.into_iter().filter(|q| !q.options.is_empty());
                        some.map(|q| (q.n.to_string(), q.options)).collect()
                    })
                    .await;
                if let Some(e) = &r.error {
                    tracing::warn!("no likely answers for some questions: {e:#}");
                }
                let numbered = |(i, options): (usize, Vec<String>)| LikelyAnswer {
                    n: i as u32,
                    options,
                };
                let l: Vec<LikelyAnswer> = r.found.into_iter().map(numbered).collect();
                if l.len() == open.len() {
                    let _ = self.store.put_cached_result(project, &item, &fp, &json!(l));
                }
                l
            }
        };
        for l in found {
            if let Some(i) = open.get(l.n as usize) {
                questions[*i]["options"] = json!(likely(&l.options));
            }
        }
    }

    /// Ask again now, from the stories of the last analysis.
    pub async fn ask_questions_now(&self, project: &str) -> Result<Value> {
        let (reqs, _) = self.fetch(project).await?;
        let ncrs = self
            .fetch_ncrs_with_note(project)
            .await
            .map(|(n, _)| n)
            .unwrap_or_default();
        let ncr_keys: HashSet<&str> = ncrs.iter().map(|n| n.key.as_str()).collect();
        let reqs: Vec<Issue> = reqs
            .into_iter()
            .filter(|r| !ncr_keys.contains(r.key.as_str()))
            .collect();
        let v = self.knowledge_raw(project)?;
        let ai: ProjectBrief = serde_json::from_value(v["ai_brief"].clone())
            .ok()
            .or_else(|| {
                self.store
                    .latest_report(project)
                    .ok()
                    .flatten()
                    .and_then(|r| serde_json::from_value(r["brief"].clone()).ok())
            })
            .ok_or_else(|| anyhow!("analyse the project first"))?;
        let brief = Self::merge_brief(&v, &ai);
        // the stories most in need first: the order of the last report
        let order: Vec<String> = self
            .store
            .latest_report(project)?
            .and_then(|r| r["requirements"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|r| r["key"].as_str().map(String::from))
            .collect();
        let mut reqs = reqs;
        reqs.sort_by_key(|r| order.iter().position(|k| *k == r.key).unwrap_or(usize::MAX));
        self.ask_questions(project, &brief, &reqs, &ncrs).await?;
        self.knowledge_view(project)
    }

    /// Rejections per reason and the latest ones, for the page.
    fn rejection_summary(v: &Value) -> Value {
        let all = v["rejections"].as_array().cloned().unwrap_or_default();
        let mut by: serde_json::Map<String, Value> = serde_json::Map::new();
        for r in &all {
            let k = r["reason"].as_str().unwrap_or("other").to_string();
            let n = by.get(&k).and_then(Value::as_u64).unwrap_or(0);
            by.insert(k, json!(n + 1));
        }
        let since = v["lessons_at"].as_str().unwrap_or("");
        json!({
            "total": all.len(),
            "by_reason": by,
            "new": all.iter().filter(|r| r["at"].as_str().unwrap_or("") > since).count(),
            "edits": v["edits"].as_array().map_or(0, Vec::len),
            "new_edits": v["edits"].as_array().map_or(0, |a| a.iter().filter(|e| e["at"].as_str().unwrap_or("") > since).count()),
            "latest": all.iter().rev().take(20).collect::<Vec<_>>(),
        })
    }

    /// Remember why a test draft was rejected: its story is told at the next analysis, and the
    /// reasons are what the AI learns rules from.
    pub fn note_rejection(
        &self,
        project: &str,
        draft: i64,
        covers: &str,
        title: &str,
        reason: &str,
        note: &str,
    ) -> Result<()> {
        if !REJECT_REASONS.iter().any(|(c, _)| *c == reason) {
            bail!("unknown reason {reason}");
        }
        if note.chars().count() > MAX_TEXT {
            bail!("the note is too long (at most {MAX_TEXT} characters)");
        }
        let mut v = self.knowledge_raw(project)?;
        let mut all = v["rejections"].as_array().cloned().unwrap_or_default();
        all.retain(|r| r["draft"] != draft);
        all.push(
            json!({"draft": draft, "covers": covers, "title": title, "reason": reason,
            "note": note.trim(), "at": now()}),
        );
        if all.len() > MAX_REJECTIONS {
            all.drain(..all.len() - MAX_REJECTIONS);
        }
        v["rejections"] = json!(all);
        self.put_knowledge(project, v)
    }

    /// Remember how the team corrected a test draft: the first version is the AI's. Only the
    /// content counts (title, type, priority, preconditions, steps), not labels or test data.
    /// `said`: what the reviewer asked the AI for, when the AI made the change.
    pub fn note_edit(
        &self,
        project: &str,
        draft: i64,
        covers: &str,
        before: &crate::models::SuggestedTest,
        after: &crate::models::SuggestedTest,
        said: &str,
    ) -> Result<()> {
        let (b, a) = (test_line(before), test_line(after));
        if a == b {
            return Ok(());
        }
        let mut v = self.knowledge_raw(project)?;
        let mut all = v["edits"].as_array().cloned().unwrap_or_default();
        let old = all.iter().find(|e| e["draft"] == draft).cloned();
        let old = old.unwrap_or_default();
        let ai = old["before"].as_str().map_or(b, String::from);
        let mut words = old["said"].as_array().cloned().unwrap_or_default();
        if !said.trim().is_empty() {
            words.push(json!(clip(said.trim(), 300)));
        }
        all.retain(|e| e["draft"] != draft);
        // edited back to the AI's version: nothing to learn
        if ai != a {
            let mut e = json!({"draft": draft, "covers": covers, "title": after.title.trim(),
                "before": ai, "after": a, "at": now()});
            if !words.is_empty() {
                e["said"] = json!(words);
            }
            all.push(e);
        }
        if all.len() > MAX_EDITS {
            all.drain(..all.len() - MAX_EDITS);
        }
        v["edits"] = json!(all);
        self.put_knowledge(project, v)
    }

    /// A rejection was undone.
    pub fn forget_rejection(&self, project: &str, draft: i64) -> Result<()> {
        let mut v = self.knowledge_raw(project)?;
        let Some(all) = v["rejections"].as_array_mut() else {
            return Ok(());
        };
        let before = all.len();
        all.retain(|r| r["draft"] != draft);
        if all.len() != before {
            self.put_knowledge(project, v)?;
        }
        Ok(())
    }

    /// Ask the AI which rules would have avoided the rejected tests. The rules are proposals:
    /// accepted ones go to "How to write tests here".
    pub async fn learn_lessons(&self, project: &str) -> Result<Value> {
        let v = self.knowledge_raw(project)?;
        let all = v["rejections"].as_array().cloned().unwrap_or_default();
        let usable: Vec<&Value> = all
            .iter()
            .filter(|r| r["reason"] != "duplicate" || !r["note"].as_str().unwrap_or("").is_empty())
            .collect();
        let edits = v["edits"].as_array().cloned().unwrap_or_default();
        if usable.len() + edits.len() < 2 {
            bail!("reject at least 2 test drafts with a reason, or correct them, first");
        }
        let k = self.knowledge(project);
        let old: Vec<Value> = v["lessons"].as_array().cloned().unwrap_or_default();
        let mut user = format!("Project {project}.\n");
        let known: Vec<String> = k
            .test_rules
            .iter()
            .cloned()
            .chain(
                old.iter()
                    .filter(|l| l["status"] == "dismissed")
                    .filter_map(|l| l["rule"].as_str().map(String::from)),
            )
            .collect();
        if !known.is_empty() {
            user.push_str("RULES THE TEAM HAS OR TURNED DOWN (do not repeat):\n");
            for r in &known {
                user.push_str(&format!("- {r}\n"));
            }
        }
        user.push_str("REJECTED TEST CASES\n");
        for r in usable.iter().rev().take(150) {
            let note = r["note"].as_str().unwrap_or("");
            user.push_str(&format!(
                "- [{}] {} | reason: {}{}\n",
                r["covers"].as_str().unwrap_or(""),
                clip(r["title"].as_str().unwrap_or(""), 200),
                reason_text(r["reason"].as_str().unwrap_or("other")),
                if note.is_empty() {
                    String::new()
                } else {
                    format!(" | note: {}", clip(note, 300))
                }
            ));
        }
        if !edits.is_empty() {
            user.push_str("CORRECTED TEST CASES (the AI's version → the team's version)\n");
            for e in edits.iter().rev().take(60) {
                user.push_str(&format!(
                    "- [{}]\n  AI:   {}\n  team: {}\n",
                    e["covers"].as_str().unwrap_or(""),
                    e["before"].as_str().unwrap_or(""),
                    e["after"].as_str().unwrap_or("")
                ));
                for s in e["said"].as_array().into_iter().flatten() {
                    user.push_str(&format!("  asked for: {}\n", s.as_str().unwrap_or("")));
                }
            }
        }
        let system = format!("{LESSON_SYSTEM}{}", language_rule(&self.s.output_language));
        let fp = self.fingerprint(Work::Checks, &format!("{LESSONS_VERSION}{system}"), &user);
        let item = format!("lessons:{}", &fp[..16]);
        let got: Lessons = match self.store.cached_result(project, &item, &fp) {
            Ok(Some(c)) => serde_json::from_value(c).unwrap_or_default(),
            _ => {
                let l: Lessons = complete_json(self.ai.as_ref(), &system, &user).await?;
                let _ = self.store.put_cached_result(project, &item, &fp, &json!(l));
                l
            }
        };
        let mut v = self.knowledge_raw(project)?;
        let mut out: Vec<Value> = old.into_iter().filter(|l| l["status"] != "open").collect();
        let mut added = 0;
        for l in got.lessons.into_iter().take(5) {
            let rule = l.rule.trim();
            if rule.is_empty()
                || known.iter().any(|r| similar(r, rule) >= 0.6)
                || out
                    .iter()
                    .any(|o| similar(o["rule"].as_str().unwrap_or(""), rule) >= 0.6)
            {
                continue;
            }
            out.push(json!({
                "id": format!("l{}", &fingerprint(&[&rule.to_lowercase()])[..10]),
                "rule": clip(rule, 400), "why": clip(l.why.trim(), 400),
                "examples": l.examples.iter().take(4).map(|e| clip(e, 200)).collect::<Vec<_>>(),
                "status": "open", "at": now(),
            }));
            added += 1;
        }
        v["lessons"] = json!(out);
        v["lessons_at"] = json!(now());
        self.put_knowledge(project, v)?;
        let mut view = self.knowledge_view(project)?;
        view["learned"] = json!(added);
        Ok(view)
    }

    /// After an analysis: learn when enough new rejections with a reason came in.
    pub async fn learn_if_due(&self, project: &str) {
        let v = match self.knowledge_raw(project) {
            Ok(v) => v,
            Err(_) => return,
        };
        let since = v["lessons_at"].as_str().unwrap_or("").to_string();
        let new = v["rejections"].as_array().map_or(0, |a| {
            a.iter()
                .filter(|r| {
                    r["at"].as_str().unwrap_or("") > since.as_str() && r["reason"] != "duplicate"
                })
                .count()
        }) + v["edits"].as_array().map_or(0, |a| {
            a.iter()
                .filter(|e| e["at"].as_str().unwrap_or("") > since.as_str())
                .count()
        });
        if new >= LEARN_AFTER {
            if let Err(e) = self.learn_lessons(project).await {
                tracing::warn!("lessons not learned: {e:#}");
            }
        }
    }

    /// Take a proposed rule into "How to write tests here", or turn it down.
    pub fn lesson(&self, project: &str, id: &str, accept: bool) -> Result<Value> {
        let mut v = self.knowledge_raw(project)?;
        let l = v["lessons"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|l| l["id"] == id))
            .ok_or_else(|| anyhow!("no lesson {id}"))?;
        l["status"] = json!(if accept { "accepted" } else { "dismissed" });
        let rule = l["rule"].as_str().unwrap_or("").to_string();
        if accept {
            let mut rules = v["test_rules"].as_array().cloned().unwrap_or_default();
            if !rules.iter().any(|r| {
                r["text"]
                    .as_str()
                    .is_some_and(|t| t.eq_ignore_ascii_case(&rule))
            }) {
                rules.push(json!({"text": rule, "at": now(), "learned": true}));
            }
            v["test_rules"] = json!(rules);
        }
        self.put_knowledge(project, v)?;
        self.knowledge_view(project)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_found_as_words() {
        assert!(mentions("The TDS export fails", "tds"));
        assert!(!mentions("The STDS export", "TDS"));
        assert!(mentions("Bayi siparişi onaylar", "bayi"));
        let k = Knowledge {
            glossary: vec![("TDS".into(), "Technical document system".into())],
            rules: vec!["Orders over 500 EUR need approval".into()],
            answers: vec![
                (
                    "Lock time?".into(),
                    "15 minutes".into(),
                    vec!["SHOP-2".into()],
                ),
                ("Guests check out?".into(), "No".into(), vec![]),
            ],
            ..Default::default()
        };
        let s = k.system_text();
        assert!(
            s.contains("500 EUR")
                && s.contains("Guests check out? → No")
                && !s.contains("Lock time")
        );
        let st = k.story_text("SHOP-2", "Export to TDS");
        assert!(st.contains("Technical document system") && st.contains("15 minutes"));
        assert!(k.story_text("SHOP-3", "Cart").is_empty());
        assert!(
            similar(
                "How long is the account locked?",
                "How long is an account locked"
            ) >= 0.6
        );
    }
}
