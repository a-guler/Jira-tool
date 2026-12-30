//! A bug report from a failed test: the AI drafts it from the test, its steps, the step that
//! failed and what the tester saw; the tester checks it against similar bugs and NCRs, edits it
//! and creates it in Jira, linked to the test and its story and added to the test run in Xray.
use anyhow::{anyhow, bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

use crate::ai::complete_read;
use crate::analyzer::{language_rule, Analyzer};
use crate::bug_answer::{fill_in, known_value, title_of, BugAnswer};
use crate::fit;
use crate::jira::{FieldChange, NewIssue, SeverityField};
use crate::linkrules::{rule_for, types_of, wording};
use crate::models::{Issue, JiraUser, TestStep};
use crate::types::match_types;

pub const BUG_SYSTEM: &str = "You write a bug report for Jira from a manual test that failed. \
Use only what is given: the test, its steps, the step that failed, what the tester saw, the story the \
test checks and the project context. Do not invent error messages, data, versions or causes; leave out \
what is not known.\n\
- summary: what is wrong, where and under which condition, at most 120 characters, e.g. \"Checkout \
total ignores the discount after the quantity is changed\" (not \"Test SHOP-103 failed\").\n\
- steps: the steps to reproduce, from a clear starting state up to and including the action that \
fails; one action per step, with the test data that matters.\n\
- expected: what should happen, from the test's expected result and the story.\n\
- actual: what happened, the tester's words made precise.\n\
- environment: only what is given (test environment, version, browser).\n\
- severity: exactly one of SEVERITIES, which are listed MOST SEVERE FIRST. Judge by impact: data loss, \
wrong amounts of money, security holes or a blocked main flow are the most severe; a cosmetic problem \
with a workaround the least.\n\
- priority: exactly one of PRIORITIES.\n\
- components: only from COMPONENTS, the ones the bug is in.\n\
- reason: one sentence on why this severity.\n";

/// Added to the instructions for a finding of a test that passed.
const PASSED_RULES: &str = "\nTHE TEST PASSED: its expected results were met. The tester reports an \
issue noticed beside them. Do not write that the test or a step failed. Take one of the LEAST severe \
severities unless what the tester saw clearly has a greater impact. steps: up to where the issue \
is seen. expected: what should be the case there, not the expected result that was met.\n";

#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct BugDraft {
    pub summary: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub actual: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub priority: String,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

/// The severity for an issue of a test that passed: "Minor" where there is one, else the least
/// severe. `all`: the most severe first.
fn minor(all: &[String]) -> String {
    let named = |s: &&String| {
        let s = s.to_lowercase();
        s.contains("minor") || s.contains("düşük")
    };
    let found = all.iter().find(named).or(all.last());
    found.cloned().unwrap_or_default()
}

/// Seconds, to a tenth.
fn secs(d: std::time::Duration) -> f64 {
    (d.as_secs_f64() * 10.0).round() / 10.0
}

/// What the tester saw.
#[derive(Debug, Default, Deserialize)]
pub struct BugRequest {
    pub test: String,
    #[serde(default)]
    pub execution: String,
    /// 1-based number of the step that failed (0: not said).
    #[serde(default)]
    pub step: usize,
    #[serde(default)]
    pub actual: String,
    #[serde(default)]
    pub environment: String,
    /// The test passed all the same: what was seen beside its expected results is reported.
    #[serde(default)]
    pub passed: bool,
    /// Without the AI: the report is filled in from the test and what the tester wrote.
    #[serde(default)]
    pub manual: bool,
}

/// The reviewed bug to create.
#[derive(Debug, Default, Deserialize)]
pub struct NewBug {
    #[serde(flatten)]
    pub draft: BugDraft,
    #[serde(default)]
    pub issue_type: String,
    pub test: String,
    #[serde(default)]
    pub execution: String,
    #[serde(default)]
    pub story: String,
    /// Labels to set; None: just `found-by-test`.
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    /// Affects Version/s, by name.
    #[serde(default)]
    pub affects_versions: Vec<String>,
    /// The test passed: the description says so
    #[serde(default)]
    pub passed: bool,
    /// Who it is assigned to. None: Jira decides; an empty id: nobody
    #[serde(default)]
    pub assignee: Option<JiraUser>,
}

/// A link a new bug or NCR gets.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NewLink {
    pub key: String,
    #[serde(rename = "type")]
    pub issue_type: String,
    pub link: String,
    /// From the new issue to `key`, not the other way round
    #[serde(skip)]
    pub onward: bool,
    /// How it reads on the new issue: "is created by"
    pub text: String,
}

/// The label every bug from a failed test gets unless the tester removes it.
pub const FOUND_BY_TEST: &str = "found-by-test";

/// Labels to suggest for a new bug, each with why: those on the most similar bugs and NCRs, on
/// bugs and NCRs of the same components, the story's labels that bugs also use, and labels many
/// bugs use. Also every label of `recent` by use, for picking one by name. `found-by-test` is
/// left out: it is set by default.
pub fn bug_label_suggestions(
    similar: &[&Issue],
    recent: &[Issue],
    components: &[String],
    story: Option<&Issue>,
) -> (Vec<Value>, Vec<String>) {
    let mut freq: BTreeMap<&str, usize> = BTreeMap::new();
    let mut same_comp: BTreeMap<&str, usize> = BTreeMap::new();
    for i in recent {
        let shares = i.components.iter().any(|c| components.contains(c));
        for l in &i.labels {
            *freq.entry(l.as_str()).or_default() += 1;
            if shares {
                *same_comp.entry(l.as_str()).or_default() += 1;
            }
        }
    }
    let mut out: Vec<Value> = vec![];
    let mut push = |label: &str, why: String| {
        let skip = label.trim().is_empty() || label == FOUND_BY_TEST;
        if !skip && out.len() < 6 && !out.iter().any(|x| x["label"] == label) {
            out.push(json!({"label": label, "why": why}));
        }
    };
    for i in similar {
        for l in &i.labels {
            push(l, format!("on the similar {}", i.key));
        }
    }
    fn by<'a>(m: &BTreeMap<&'a str, usize>) -> Vec<(&'a str, usize)> {
        let mut v: Vec<(&str, usize)> = m.iter().map(|(k, n)| (*k, *n)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }
    for (l, n) in by(&same_comp).into_iter().filter(|(_, n)| *n >= 2) {
        push(l, format!("used on {n} NCRs or bugs of the same component"));
    }
    if let Some(s) = story {
        for l in s.labels.iter().filter(|l| freq.contains_key(l.as_str())) {
            push(l, "the story's label, also used on bugs".into());
        }
    }
    for (l, n) in by(&freq).into_iter().filter(|(_, n)| *n >= 3) {
        push(l, format!("used on {n} NCRs or bugs"));
    }
    let known = by(&freq)
        .into_iter()
        .map(|(l, _)| l.to_string())
        .filter(|l| l != FOUND_BY_TEST)
        .take(60)
        .collect();
    (out, known)
}

/// Labels as Jira takes them: no spaces, no duplicates, none empty.
pub fn clean_labels(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in v {
        let l = l.split_whitespace().collect::<Vec<_>>().join("_");
        if !l.is_empty() && !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

fn clip(s: &str, n: usize) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n {
        t
    } else {
        format!("{}…", t.chars().take(n).collect::<String>())
    }
}

/// The steps of a test written in its description: a table (`|1|action|expected|`), or a
/// numbered list (`1. Open the cart -> cart shown`, one per line, `#` items or all on one line).
pub fn steps_from_description(d: &str) -> Vec<TestStep> {
    let table: Vec<TestStep> = d
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if !l.starts_with('|') || l.starts_with("||") {
                return None;
            }
            let cells: Vec<&str> = l.trim_matches('|').split('|').map(str::trim).collect();
            if cells.len() < 3 || cells[0].parse::<u32>().is_err() {
                return None;
            }
            let (action, data, expected) = if cells.len() >= 4 {
                (cells[1], cells[2], cells[3])
            } else {
                (cells[1], "", cells[2])
            };
            Some(TestStep {
                action: action.to_string(),
                expected: expected.to_string(),
                data: data.trim().to_string(),
            })
        })
        .collect();
    if !table.is_empty() {
        return table;
    }
    let item = regex::Regex::new(r"(?m)(?:^\s*#\s+|(?:^|\s)\d{1,2}[.)]\s+)").unwrap();
    let starts: Vec<(usize, usize)> = item.find_iter(d).map(|m| (m.start(), m.end())).collect();
    if starts.len() < 2 && !d.trim_start().starts_with("1.") {
        return vec![];
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &(_, from))| {
            let to = starts.get(n + 1).map_or(d.len(), |x| x.0);
            let text = d[from..to].trim();
            let (action, expected) = text
                .split_once("->")
                .or_else(|| text.split_once("=>"))
                .unwrap_or((text, ""));
            TestStep {
                action: action.trim().to_string(),
                expected: expected.trim().to_string(),
                data: String::new(),
            }
        })
        .filter(|s| !s.action.is_empty())
        .collect()
}

/// The description of the bug in Jira's wiki markup.
/// `passed`: the test passed, and the issue was noticed beside its expected results.
pub fn bug_description(d: &BugDraft, test: &str, execution: &str, passed: bool) -> String {
    let mut l: Vec<String> = vec!["h3. Steps to reproduce".into()];
    l.extend(
        d.steps
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| format!("# {s}")),
    );
    for (h, t) in [
        ("Expected result", &d.expected),
        ("Actual result", &d.actual),
        ("Environment", &d.environment),
    ] {
        if !t.trim().is_empty() {
            l.push(String::new());
            l.push(format!("h3. {h}"));
            l.push(t.trim().to_string());
        }
    }
    l.push(String::new());
    let place = match execution {
        "" => test.to_string(),
        e => format!("{test} in {e}"),
    };
    l.push(match passed {
        true => format!("Noticed while running test {place}. The test passed."),
        false => format!("Found by test {place}."),
    });
    l.push("_Drafted with AI by Jira Test Assistant and reviewed before creation._".into());
    l.join("\n")
}

impl Analyzer {
    /// The bugs of a project, open or not, the newest first.
    pub async fn bugs_of(&self, project: &str) -> Result<Vec<Issue>> {
        let types = bug_types(&self.issue_type_names(project).await);
        if types.is_empty() {
            return Ok(vec![]);
        }
        let jql = format!(
            "project = \"{project}\" AND issuetype in ({}) ORDER BY created DESC",
            crate::types::jql_list(&types)
        );
        self.jira.search(&jql, MAX_BUGS).await
    }
}

/// The name of this issue type is that of a bug: Bug, Defect, Hata, Software Bug …
pub fn is_bug_name(issue_type: &str) -> bool {
    let t = issue_type.to_lowercase();
    ["bug", "defect", "hata"].iter().any(|w| t.contains(w))
}

/// Bugs read of a project, the newest first.
const MAX_BUGS: usize = 1000;

/// The bug issue types of a project (Bug, Defect, Hata …), the first one being the default.
pub fn bug_types(types: &[String]) -> Vec<String> {
    let mut out: Vec<String> = types.iter().filter(|t| is_bug_name(t)).cloned().collect();
    out.sort_by_key(|t| (t.to_lowercase() != "bug", t.len()));
    out
}

/// Severities with the most severe first: numbers from 1 ("1", "S1", "2 - Major"), else by the
/// words teams use. Values that are neither stay in Jira's order.
pub fn most_severe_first(mut v: Vec<String>) -> Vec<String> {
    const WORDS: [&[&str]; 5] = [
        &["critical", "blocker", "highest", "kritik", "engelleyici"],
        &[
            "major", "high", "severe", "serious", "yüksek", "büyük", "ciddi",
        ],
        &["medium", "moderate", "normal", "orta"],
        &["minor", "low", "düşük", "küçük"],
        &["trivial", "lowest", "cosmetic", "önemsiz", "kozmetik"],
    ];
    let number = |x: &String| -> Option<u64> {
        let digits: String = x
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    };
    let word = |x: &String| -> Option<u64> {
        let x = x.trim().to_lowercase();
        let at = WORDS.iter().position(|w| w.contains(&x.as_str()))?;
        Some(at as u64)
    };
    let rank: &dyn Fn(&String) -> Option<u64> = if v.iter().all(|x| number(x).is_some()) {
        &number
    } else if v.iter().all(|x| word(x).is_some()) {
        &word
    } else {
        return v;
    };
    v.sort_by_key(|x| rank(x));
    v
}

/// The scale behind the severities in use: with numbers, every one from 1 to the highest used,
/// as the most severe may not have been needed yet.
fn scale_in_use(mut used: Vec<String>) -> Vec<String> {
    let numbers: Option<Vec<u32>> = used.iter().map(|x| x.trim().parse().ok()).collect();
    match numbers.and_then(|n| {
        n.iter()
            .max()
            .copied()
            .filter(|m| !n.contains(&0) && *m <= 10)
    }) {
        Some(max) => (1..=max).map(|n| n.to_string()).collect(),
        None => {
            used.dedup();
            most_severe_first(used)
        }
    }
}

/// The newest bugs and NCRs of a project: for the severities in use and for similar ones.
fn defects_jql(project: &str, types: &[String]) -> String {
    format!(
        "project = \"{project}\" AND issuetype in ({}) ORDER BY created DESC",
        crate::types::jql_list(types)
    )
}
const DEFECTS: usize = 400;

/// The issue types a bug can be reported as.
struct DefectTypes {
    bugs: Vec<String>,
    /// Those of the project that are not bug types.
    ncrs: Vec<String>,
    /// Both, and the NCR types the project may not list.
    all: Vec<String>,
    /// How severity is given, for the types that have it.
    severity: BTreeMap<String, SeverityField>,
}

impl Analyzer {
    async fn defect_types(&self, project: &str) -> DefectTypes {
        let (types, (ncr_types, _)) =
            tokio::join!(self.jira.issue_types(project), self.ncr_types_for(project));
        let types = types.unwrap_or_default();
        let mut bugs = bug_types(&types);
        if bugs.is_empty() {
            bugs.push("Bug".to_string());
        }
        let ncrs: Vec<String> = ncr_types
            .iter()
            .filter(|t| types.is_empty() || types.contains(t))
            .filter(|t| !bugs.contains(t))
            .cloned()
            .collect();
        let mut all = bugs.clone();
        for t in ncr_types {
            if !all.contains(&t) {
                all.push(t);
            }
        }
        let offered: Vec<String> = bugs.iter().chain(&ncrs).cloned().collect();
        let severity = self.severity_of_types(project, &offered, &all).await;
        DefectTypes {
            bugs,
            ncrs,
            all,
            severity,
        }
    }

    /// Whether the project's Jira has severities at all.
    async fn has_severity(&self) -> bool {
        !self.s.severity_field.trim().is_empty()
            || !self.jira.severities().await.unwrap_or_default().is_empty()
    }

    /// The severities on the newest bugs and NCRs of `types`, by issue type.
    async fn severities_in_use(&self, project: &str, types: &[String]) -> Vec<(String, String)> {
        let found = self
            .jira
            .search(&defects_jql(project, types), DEFECTS)
            .await;
        let mut v: Vec<(String, String)> = vec![];
        for i in found.unwrap_or_default() {
            let one = (i.issue_type, i.severity.trim().to_string());
            if !one.1.is_empty() && !v.contains(&one) {
                v.push(one);
            }
        }
        v
    }

    /// How severity is given when an issue of each type is created: the values Jira offers for
    /// it, in the order of Settings when they are set there. Where Jira does not say, or the
    /// field is a text or a number, the values in use on the newest `defects`. Types without the
    /// field are left out.
    async fn severity_of_types(
        &self,
        project: &str,
        types: &[String],
        defects: &[String],
    ) -> BTreeMap<String, SeverityField> {
        let mut out = BTreeMap::new();
        if !self.has_severity().await {
            return out;
        }
        let asked = types.iter().map(|t| self.jira.severity_field(project, t));
        let asked = futures::future::join_all(asked).await;
        let set = &self.s.severity_values;
        let lacks_values = |r: &Result<Option<SeverityField>>| match r {
            Ok(Some(f)) => f.values.is_empty(),
            _ => true,
        };
        let in_use = if set.is_empty() && asked.iter().any(lacks_values) {
            self.severities_in_use(project, defects).await
        } else {
            vec![]
        };
        let used = |by: Option<&String>| {
            let v = in_use.iter().filter(|(t, _)| by.is_none_or(|b| b == t));
            let mut v: Vec<String> = v.map(|(_, s)| s.clone()).collect();
            v.sort();
            scale_in_use(v)
        };
        for (t, r) in types.iter().zip(asked) {
            let f = match r {
                Ok(Some(mut f)) if !f.values.is_empty() => {
                    let both: Vec<String> = set
                        .iter()
                        .filter_map(|v| f.values.iter().find(|x| x.trim().eq_ignore_ascii_case(v)))
                        .cloned()
                        .collect();
                    f.values = match both.is_empty() {
                        true => most_severe_first(f.values),
                        false => both,
                    };
                    f
                }
                Ok(Some(f)) => SeverityField {
                    values: if set.is_empty() {
                        used(None)
                    } else {
                        set.clone()
                    },
                    free: set.is_empty(),
                    ..f
                },
                // not on the create screen: offered when it is used on this type all the same,
                // or Settings names the values (it is then set right after creating the issue)
                Ok(None) => SeverityField {
                    values: if set.is_empty() {
                        used(Some(t))
                    } else {
                        set.clone()
                    },
                    ..Default::default()
                },
                Err(e) => {
                    tracing::info!("{project}: severities of {t} not read: {e:#}");
                    SeverityField {
                        values: if set.is_empty() {
                            used(None)
                        } else {
                            set.clone()
                        },
                        required: false,
                        free: set.is_empty(),
                    }
                }
            };
            if !f.values.is_empty() || f.required || f.free {
                out.insert(t.clone(), f);
            }
        }
        out
    }

    /// Every severity of the project's bugs and NCRs, most severe first: from Settings, else what
    /// Jira offers for them. Empty when the whole scale is not known (words found in use may
    /// lack the most severe one).
    pub(crate) async fn severity_scale(&self, project: &str) -> Vec<String> {
        if !self.s.severity_values.is_empty() {
            return self.s.severity_values.clone();
        }
        if !self.has_severity().await {
            return vec![];
        }
        let kinds = self.defect_types(project).await;
        let of = |f: &&SeverityField| {
            let numbers = f.values.iter().all(|x| x.trim().parse::<u32>().is_ok());
            !f.values.is_empty() && (!f.free || numbers)
        };
        let mut all = kinds.bugs.iter().chain(&kinds.ncrs);
        all.find_map(|t| kinds.severity.get(t).filter(of))
            .map(|f| f.values.clone())
            .unwrap_or_default()
    }

    /// Read what the bug dialog needs from Jira while the tester describes the bug; the cache
    /// keeps it.
    pub async fn warm_bug_dialog(&self, project: &str) {
        tokio::join!(
            self.defect_types(project),
            async { self.jira.versions(project).await.ok() },
            async { self.jira.priorities().await.ok() },
            async { self.jira.components(project).await.ok() },
        );
    }

    pub(crate) async fn issue(&self, key: &str) -> Result<Issue> {
        self.jira
            .search(&format!("key in ({key})"), 1)
            .await?
            .into_iter()
            .find(|i| i.key.eq_ignore_ascii_case(key))
            .ok_or_else(|| anyhow!("{key} was not found in Jira"))
    }

    /// The severities an issue type knows, the most severe first; empty when it has none.
    pub(crate) async fn severities_of(&self, project: &str, issue_type: &str) -> Vec<String> {
        let kinds = self.defect_types(project).await;
        let of = kinds.severity.get(issue_type);
        of.map(|f| f.values.clone()).unwrap_or_default()
    }

    /// A test's steps: from the test tool, else from its description.
    pub async fn steps_of(&self, key: &str) -> Result<(Issue, Vec<TestStep>)> {
        let test = self.issue(key).await?;
        let mut steps = self.jira.test_steps(&test.key).await.unwrap_or_default();
        if steps.is_empty() {
            steps = steps_from_description(&test.description);
        }
        Ok((test, steps))
    }

    /// Draft a bug report for a failed test, with similar bugs and NCRs to check first.
    ///
    /// The Jira reads run at the same time, and the similar issues are read while the AI writes.
    pub async fn draft_bug(&self, project: &str, r: &BugRequest) -> Result<Value> {
        if r.actual.trim().is_empty() {
            bail!("describe what happened first");
        }
        let started = std::time::Instant::now();
        // what Jira has to say, read at the same time (each read waits a few hundred ms)
        let exec = async {
            match r.execution.trim() {
                "" => None,
                k => self.issue(k).await.ok(),
            }
        };
        let (test_steps, req_types, kinds, exec, versions, priorities, components) = tokio::join!(
            self.steps_of(&r.test),
            self.requirement_types_for(project),
            self.defect_types(project),
            exec,
            self.jira.versions(project),
            self.jira.priorities(),
            self.jira.components(project),
        );
        let (test, steps) = test_steps?;
        // for the AI: the first type that has severities (a project's types share the field)
        let severities: Vec<String> = kinds
            .bugs
            .iter()
            .chain(&kinds.ncrs)
            .filter_map(|t| kinds.severity.get(t))
            .map(|f| f.values.clone())
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let versions = versions.unwrap_or_default();
        let priorities = priorities.unwrap_or_default();
        let components = components.unwrap_or_default();
        let story = test
            .links
            .iter()
            .find(|l| {
                !match_types(std::slice::from_ref(&l.issue_type), &req_types).is_empty()
                    && bug_types(std::slice::from_ref(&l.issue_type)).is_empty()
            })
            .map(|l| l.key.clone());
        let story = match story {
            Some(k) => self.issue(&k).await.ok(),
            // the link may only be listed on the story's side: Jira finds it (reading every
            // story of the project only if it cannot)
            None => {
                let of = |extra: &str| {
                    format!(
                        "project = \"{project}\" AND issuetype in ({}){extra}",
                        crate::types::jql_list(&req_types)
                    )
                };
                let linked = self
                    .jira
                    .search(
                        &of(&format!(" AND issue in linkedIssues(\"{}\")", test.key)),
                        20,
                    )
                    .await;
                let found = match linked {
                    Ok(v) => v,
                    Err(_) => self
                        .jira
                        .search(&of(""), crate::analyzer::MAX_REQUIREMENTS)
                        .await
                        .unwrap_or_default(),
                };
                found
                    .into_iter()
                    .find(|r| r.links.iter().any(|l| l.key == test.key))
            }
        };
        // the version under test: the execution's release, else the story's
        let known = |v: &Vec<String>| -> Vec<String> {
            v.iter()
                .filter(|n| versions.is_empty() || versions.iter().any(|x| &x.name == *n))
                .cloned()
                .collect()
        };
        let (affects, affects_from) = match exec.as_ref().map(|e| known(&e.release_versions())) {
            Some(v) if !v.is_empty() => (v, "execution"),
            _ => match story.as_ref().map(|s| known(&s.fix_versions)) {
                Some(v) if !v.is_empty() => (v, "story"),
                _ => (vec![], ""),
            },
        };
        // unreleased versions first, then the released ones, newest first
        let mut version_list: Vec<&crate::models::Version> = versions.iter().collect();
        version_list.sort_by(|a, b| {
            a.released.cmp(&b.released).then_with(|| match a.released {
                true => b.release_date.cmp(&a.release_date),
                false => std::cmp::Ordering::Equal,
            })
        });
        let kn = self.knowledge(project);

        let mut user = format!(
            "TEST {}: {}\n{}\n",
            test.key,
            test.summary,
            fit::text(&test.key, &test.description, fit::ISSUE)
        );
        if !steps.is_empty() {
            user.push_str("STEPS\n");
            for (n, s) in steps.iter().enumerate() {
                let mark = match (r.step == n + 1, r.passed) {
                    (true, true) => "  <- SEEN HERE",
                    (true, false) => "  <- FAILED HERE",
                    _ => "",
                };
                user.push_str(&format!(
                    "{}. {}{} => expected: {}{mark}\n",
                    n + 1,
                    s.action,
                    if s.data.is_empty() {
                        String::new()
                    } else {
                        format!(" (data: {})", s.data)
                    },
                    s.expected
                ));
            }
        }
        if r.passed {
            user.push_str("RESULT OF THE TEST: passed\n");
        }
        user.push_str(&format!("WHAT HAPPENED: {}\n", r.actual.trim()));
        let env = if r.environment.trim().is_empty() {
            kn.environment.join("; ")
        } else {
            r.environment.trim().to_string()
        };
        if !env.is_empty() {
            user.push_str(&format!("ENVIRONMENT: {env}\n"));
        }
        if let Some(s) = &story {
            user.push_str(&format!(
                "STORY {}: {}\n{}\nAcceptance criteria: {}\n",
                s.key,
                s.summary,
                fit::text(&s.key, &s.description, fit::ISSUE),
                fit::text(&s.key, &s.acceptance_criteria, fit::ISSUE)
            ));
        }
        user.push_str(&format!(
            "SEVERITIES (most severe first): {}\nPRIORITIES: {}\nCOMPONENTS: {}\n",
            if severities.is_empty() {
                "(none)".into()
            } else {
                severities.join(", ")
            },
            if priorities.is_empty() {
                "(none)".into()
            } else {
                priorities.join(", ")
            },
            if components.is_empty() {
                "(none)".into()
            } else {
                components.join(", ")
            },
        ));
        let clauses = kn.clauses.text_for(&user);
        if !clauses.is_empty() {
            user.push_str(&format!("\n{clauses}\n"));
        }
        let system = format!(
            "{BUG_SYSTEM}{}{}{}",
            if r.passed { PASSED_RULES } else { "" },
            kn.system_text(),
            language_rule(&self.s.output_language)
        );
        // bugs and NCRs that may already describe it: read (and their texts embedded) while the
        // AI writes the report
        let cand_text = |c: &Issue| format!("{} {}", c.summary, clip(&c.description, 300));
        let candidates = async {
            let cands = self
                .jira
                .search(&defects_jql(project, &kinds.all), DEFECTS)
                .await
                .unwrap_or_default();
            if self.embedder.is_some() && !r.manual && !cands.is_empty() {
                // kept by the embedding cache: only the report's own text is embedded later
                let texts: Vec<String> = cands.iter().map(cand_text).collect();
                let _ = self.vectors(&texts).await;
            }
            cands
        };
        let jira_s = started.elapsed();
        let asked = std::time::Instant::now();
        let ai = async {
            if r.manual {
                let d = BugDraft {
                    summary: title_of(r.actual.trim()),
                    ..Default::default()
                };
                return (Ok(BugAnswer(d)), asked.elapsed());
            }
            // every field is required: a server that keeps to the schema makes the model write each
            let d = complete_read::<BugAnswer>(
                self.ai.as_ref(),
                &system,
                &user,
                true,
                BugAnswer::from_answer,
            )
            .await;
            (d, asked.elapsed())
        };
        let ((d, ai_s), cands) = tokio::join!(ai, candidates);
        let BugAnswer(mut d) = d?;
        let mut filled = fill_in(&mut d, &steps, r.step, &r.actual, &r.environment);
        if r.passed && filled.contains(&"expected") {
            // what the test expected was met: it is not what is wrong
            d.expected.clear();
            filled.retain(|f| *f != "expected");
        }
        if !filled.is_empty() && !r.manual {
            tracing::warn!("the AI's report had no {}: filled in", filled.join(", "));
        }
        // only values Jira knows
        d.severity = known_value(&d.severity, &severities);
        if r.passed {
            // a model may judge it like a failure: it starts as minor, and the tester can raise it
            let least = minor(&severities);
            if d.severity != least {
                d.reason.clear();
            }
            d.severity = least;
        }
        d.priority = known_value(&d.priority, &priorities);
        if r.passed {
            d.priority.clear();
        }
        if !components.is_empty() {
            let known = d.components.iter().map(|c| known_value(c, &components));
            d.components = known.filter(|c| !c.is_empty()).collect();
            d.components.dedup();
        }
        if d.components.is_empty() {
            d.components = if test.components.is_empty() {
                story
                    .as_ref()
                    .map(|s| s.components.clone())
                    .unwrap_or_default()
            } else {
                test.components.clone()
            };
            d.components
                .retain(|c| components.is_empty() || components.contains(c));
        }
        d.summary = clip(&d.summary, 250);

        let mut texts = vec![format!("{} {}", d.summary, d.actual)];
        texts.extend(cands.iter().map(cand_text));
        // the embedding model may be down together with the AI
        let vecs = match r.manual {
            true => crate::stories::Vectors::of_words(&texts),
            false => self.vectors(&texts).await,
        };
        let floor = if vecs.embedded() {
            self.sim_thresholds().0
        } else {
            0.3
        };
        let mut similar: Vec<(f32, &Issue)> = cands
            .iter()
            .enumerate()
            .map(|(n, c)| (vecs.sim(0, n + 1), c))
            .filter(|(s, _)| *s >= floor)
            .collect();
        similar.sort_by(|a, b| b.0.total_cmp(&a.0));
        similar.truncate(5);
        let similar_issues: Vec<&Issue> = similar.iter().map(|(_, c)| *c).collect();
        let (label_suggestions, labels_known) =
            bug_label_suggestions(&similar_issues, &cands, &d.components, story.as_ref());

        // what it will be linked with, for each type it can get
        let mut links = BTreeMap::new();
        for t in kinds.bugs.iter().chain(&kinds.ncrs) {
            let pair = |i: Option<&Issue>| {
                i.map(|i| (i.key.clone(), i.issue_type.clone()))
                    .unwrap_or_default()
            };
            let (of, story, exec) = (pair(Some(&test)), pair(story.as_ref()), pair(exec.as_ref()));
            let made = self.links_of_new(t, &of, &story, &exec).await;
            links.insert(t.clone(), made);
        }

        Ok(json!({
            "people": self.people_for(&[exec.as_ref(), story.as_ref(), Some(&test)]).await,
            "draft": d,
            "links_by_type": links,
            // what the AI left out and was filled in from the test
            "filled": if r.manual { vec![] } else { filled },
            "manual": r.manual,
            "passed": r.passed,
            "issue_type": kinds.bugs[0],
            "issue_types": kinds.bugs,
            "ncr_types": kinds.ncrs,
            "labels": [FOUND_BY_TEST],
            "label_suggestions": label_suggestions,
            "labels_known": labels_known,
            "versions": version_list.iter().map(|v| json!({"name": v.name, "released": v.released})).collect::<Vec<_>>(),
            "affects_versions": affects,
            "affects_from": affects_from,
            "test": {"key": test.key, "summary": test.summary},
            "story": story.as_ref().map(|s| json!({"key": s.key, "summary": s.summary})),
            "execution": r.execution,
            "steps": steps.len(),
            "severities": severities,
            // per issue type: its values, and whether Jira requires one
            "severity_by_type": kinds.severity,
            "priorities": priorities,
            "components": components,
            "similar": similar.iter().map(|(s, c)| json!({
                "key": c.key, "summary": c.summary, "type": c.issue_type, "status": c.status,
                "done": c.done, "similarity": (s * 100.0).round() / 100.0,
            })).collect::<Vec<_>>(),
            "with_embeddings": vecs.embedded(),
            // where the time went: reading Jira, waiting for the AI, and finding similar issues
            // after the AI answered (they are looked for while it writes)
            "timing": {
                "jira_s": secs(jira_s),
                "ai_s": secs(ai_s),
                "similar_s": secs(started.elapsed().saturating_sub(jira_s + ai_s)),
                "total_s": secs(started.elapsed()),
            },
        }))
    }

    /// Who a new report is likely for: the user, the assignees of these issues (test execution,
    /// story, test) and the team. Each with why it is listed.
    async fn people_for(&self, of: &[Option<&Issue>; 3]) -> Vec<Value> {
        let mut all: Vec<Value> = vec![];
        let mut add = |id: &str, name: &str, why: &str| {
            if !id.is_empty() && !all.iter().any(|p| p["id"] == id) {
                all.push(json!({"id": id, "name": name, "why": why}));
            }
        };
        if let Ok(Some(me)) = self.jira.myself().await {
            add(&me.id, &me.name, "you");
        }
        for (i, why) in of.iter().zip(["test execution", "story", "test"]) {
            if let Some(i) = i {
                add(&i.assignee_id, &i.assignee, why);
            }
        }
        let team = self.store.get_setting("team").ok().flatten();
        for m in team.iter().filter_map(Value::as_array).flatten() {
            let s = |k: &str| m[k].as_str().unwrap_or_default();
            add(s("id"), s("name"), "your team");
        }
        all
    }

    /// What a new issue of type `issue_type` from a failed test is linked with, by the link rules:
    /// the test and its story, and the test execution when a rule says so. Each is (key, type).
    pub(crate) async fn links_of_new(
        &self,
        issue_type: &str,
        test: &(String, String),
        story: &(String, String),
        execution: &(String, String),
    ) -> Vec<NewLink> {
        let rules = &self.s.link_rules;
        let kinds = self.jira.link_kinds().await.unwrap_or_default();
        let relates = kinds
            .iter()
            .map(|k| &k.name)
            .find(|t| t.eq_ignore_ascii_case("relates"))
            .unwrap_or(&self.s.test_link_type);
        let by_run = rule_for(rules, &["found"], issue_type, &execution.1).is_some();
        [
            (execution, &["found"][..], by_run),
            (test, &["found", "verifies", "other"][..], true),
            (story, &["found", "other"][..], true),
        ]
        .into_iter()
        .filter(|((key, _), _, wanted)| *wanted && !key.is_empty())
        .map(|((key, ty), cases, _)| {
            let (link, onward, text) = wording(rules, cases, issue_type, ty, relates, &kinds);
            NewLink {
                key: key.clone(),
                issue_type: ty.clone(),
                link,
                onward,
                text,
            }
        })
        .collect()
    }

    /// Create the reviewed bug in Jira: link it to the test and its story, set severity and
    /// components, and add it to the test's run in the execution (Xray).
    pub async fn create_bug(&self, project: &str, b: &NewBug) -> Result<Value> {
        let _writing = self.store.begin_write(project, "creating a bug")?;
        let d = &b.draft;
        let summary = d.summary.trim();
        if summary.is_empty() {
            bail!("the bug needs a summary");
        }
        if summary.chars().count() > 250 {
            bail!("the summary is too long (250 characters at most)");
        }
        let issue_type = if b.issue_type.trim().is_empty() {
            "Bug".to_string()
        } else {
            b.issue_type.trim().to_string()
        };
        let description = bug_description(d, &b.test, &b.execution, b.passed);
        // the test, the story and (by a link rule) the execution
        let (story, execution) = (b.story.trim(), b.execution.trim());
        let keys = [&b.test, story, execution].map(String::from).into();
        let kinds = types_of(self.jira.as_ref(), &self.s.link_rules, &keys).await;
        let of = |k: &str| kinds.get(k).cloned().unwrap_or_default();
        let links = self
            .links_of_new(
                &issue_type,
                &(b.test.clone(), of(&b.test)),
                &(story.to_string(), of(story)),
                &(execution.to_string(), of(execution)),
            )
            .await;
        let keys: Vec<&String> = links.iter().map(|l| &l.key).collect();
        let labels = match &b.labels {
            None => vec![FOUND_BY_TEST.to_string()],
            Some(v) => clean_labels(v),
        };
        let affects: Vec<String> = b
            .affects_versions
            .iter()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect();
        if self.s.dry_run {
            return Ok(json!({
                "dry_run": true, "summary": summary, "type": issue_type, "links": keys,
                "severity": d.severity, "description": description, "labels": labels,
                "affects_versions": affects,
                "assignee": b.assignee.as_ref().map(|u| &u.name),
            }));
        }
        let priority = (!d.priority.trim().is_empty()).then_some(d.priority.trim());
        let what = format!(
            "{project} {issue_type} {summary} {} {}",
            b.test, b.execution
        );
        self.store.not_just_made(&what)?;
        let mut fields = vec![];
        if !d.severity.trim().is_empty() && self.has_severity().await {
            fields.push(FieldChange::Severity(d.severity.trim().to_string()));
        }
        if !d.components.is_empty() {
            fields.push(FieldChange::Components(d.components.clone()));
        }
        if !affects.is_empty() {
            fields.push(FieldChange::AffectsVersions(affects.clone()));
        }
        // the bug exists after this: later steps only add warnings
        let new = NewIssue {
            project: project.into(),
            issue_type: issue_type.clone(),
            summary: summary.into(),
            description: description.clone(),
            labels: labels.clone(),
            priority: priority.map(String::from),
            assignee: b.assignee.clone().filter(|u| !u.id.is_empty()),
            fields,
            ..Default::default()
        };
        let made = self.jira.create(&new).await?;
        let (key, mut warnings) = (made.key.clone(), made.warnings());
        self.store.just_made(&what, &key);
        for l in &links {
            let made = match l.onward {
                true => self.jira.link(&key, &l.key, &l.link).await,
                false => self.jira.link(&l.key, &key, &l.link).await,
            };
            if let Err(e) = made {
                warnings.push(format!("not linked to {}: {e:#}", l.key));
            }
        }
        // Jira may have given it to somebody by itself: "nobody" is written as well
        if let Some(u) = b.assignee.as_ref().filter(|_| !made.assigned) {
            if let Err(e) = self.jira.assign(&key, &u.id, &u.name).await {
                let why = crate::trouble::text(&e);
                warnings.push(match u.id.is_empty() {
                    true => format!("the assignee was not removed: {why}"),
                    false => format!("not assigned to {}: {why}", u.name),
                });
            }
        }
        let mut in_run = false;
        if !b.execution.trim().is_empty() {
            match self
                .jira
                .add_run_defect(b.execution.trim(), &b.test, &key)
                .await
            {
                Ok(done) => in_run = done,
                Err(e) => warnings.push(format!("not added to the test run: {e:#}")),
            }
        }
        Ok(
            json!({ "key": key, "type": issue_type, "linked": keys, "in_run": in_run,
                   "labels": labels, "affects_versions": affects, "warnings": warnings }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severities_are_ordered_from_the_most_severe() {
        let of = |v: &[&str]| most_severe_first(v.iter().map(|x| x.to_string()).collect());
        assert_eq!(of(&["10", "2", "1"]), ["1", "2", "10"]);
        assert_eq!(
            of(&["2 - Major", "1 - Critical"]),
            ["1 - Critical", "2 - Major"]
        );
        assert_eq!(of(&["S3", "S1"]), ["S1", "S3"]);
        assert_eq!(
            of(&["Minor", "Major", "Critical"]),
            ["Critical", "Major", "Minor"]
        );
        assert_eq!(
            of(&["Düşük", "Kritik", "Orta"]),
            ["Kritik", "Orta", "Düşük"]
        );
        // words not known: Jira's order
        assert_eq!(
            of(&["Safety", "Comfort", "Major"]),
            ["Safety", "Comfort", "Major"]
        );
    }

    #[test]
    fn an_issue_of_a_passed_test_is_minor() {
        let of = |v: &[&str]| minor(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(of(&["Critical", "Minor", "Trivial"]), "Minor");
        assert_eq!(of(&["1", "2", "3"]), "3");
        assert_eq!(of(&[]), "");
    }

    #[test]
    fn a_scale_of_numbers_starts_at_1() {
        let of = |v: &[&str]| scale_in_use(v.iter().map(|x| x.to_string()).collect());
        assert_eq!(of(&["3", "4"]), ["1", "2", "3", "4"]);
        assert_eq!(of(&["Minor", "Major", "Major"]), ["Major", "Minor"]);
        assert_eq!(of(&["0", "1"]), ["0", "1"]);
        assert_eq!(of(&["100", "50"]), ["50", "100"]);
        assert!(of(&[]).is_empty());
    }

    #[test]
    fn steps_are_read_from_the_description_table() {
        let d = "*Covers:* X-1\nh3. Steps\n||#||Action||Expected result||\n|1|Open the cart|Cart shown|\n|2|Set quantity 3|Total updates|";
        let s = steps_from_description(d);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].action, "Set quantity 3");
        assert_eq!(s[1].expected, "Total updates");
        let d = "||#||Action||Test data||Expected result||\n|1|Log in|buyer1| |\n";
        let s = steps_from_description(d);
        assert_eq!((s[0].data.as_str(), s[0].expected.as_str()), ("buyer1", ""));
    }

    #[test]
    fn numbered_steps_are_read_from_the_description() {
        let s =
            steps_from_description("1. Login 2. Click logout -> login page; back does not restore");
        assert_eq!(s.len(), 2);
        assert_eq!(
            (s[0].action.as_str(), s[0].expected.as_str()),
            ("Login", "")
        );
        assert_eq!(s[1].expected, "login page; back does not restore");
        let s = steps_from_description("Steps:\n# Open /cart\n# Set quantity 3 => total 30\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].action, "Set quantity 3");
        assert!(steps_from_description("Checks version 2. of the API").is_empty());
    }

    #[test]
    fn description_has_the_sections() {
        let d = BugDraft {
            summary: "x".into(),
            steps: vec![
                "Open the cart".into(),
                " ".into(),
                "Change the quantity".into(),
            ],
            expected: "Total 30".into(),
            actual: "Total 10".into(),
            ..Default::default()
        };
        let t = bug_description(&d, "SHOP-103", "SHOP-401", true);
        assert!(t.contains("Noticed while running test SHOP-103 in SHOP-401. The test passed."));
        assert!(!t.contains("Found by"));
        let t = bug_description(&d, "SHOP-103", "SHOP-401", false);
        assert!(t.starts_with("h3. Steps to reproduce\n# Open the cart\n# Change the quantity\n"));
        assert!(t.contains("h3. Actual result\nTotal 10"));
        assert!(!t.contains("Environment"));
        assert!(t.contains("Found by test SHOP-103 in SHOP-401."));
    }

    #[test]
    fn labels_are_suggested_with_a_reason() {
        let mk = |key: &str, comps: &[&str], labels: &[&str]| Issue {
            key: key.into(),
            components: comps.iter().map(|c| c.to_string()).collect(),
            labels: labels.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        };
        let recent = vec![
            mk("X-1", &["Cart"], &["cart", "found-by-test"]),
            mk("X-2", &["Cart"], &["cart", "ui"]),
            mk("X-3", &["Login"], &["ui"]),
            mk("X-4", &["Login"], &["ui", "auth"]),
        ];
        let story = mk("X-9", &[], &["auth", "q3"]);
        let (s, known) =
            bug_label_suggestions(&[&recent[1]], &recent, &["Cart".into()], Some(&story));
        let got: Vec<(&str, &str)> = s
            .iter()
            .map(|x| (x["label"].as_str().unwrap(), x["why"].as_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("cart", "on the similar X-2"),
                ("ui", "on the similar X-2"),
                ("auth", "the story's label, also used on bugs"),
            ]
        );
        // q3 is not used on bugs; found-by-test is set anyway
        assert_eq!(known, ["ui", "cart", "auth"]);
        let (s, _) = bug_label_suggestions(&[], &recent, &["Cart".into()], None);
        assert_eq!(s[0]["why"], "used on 2 NCRs or bugs of the same component");
        assert_eq!(s[1]["why"], "used on 3 NCRs or bugs");
    }

    #[test]
    fn labels_are_cleaned_for_jira() {
        let v: Vec<String> = ["a b", "a_b", "", "  ", "c"].map(String::from).to_vec();
        assert_eq!(clean_labels(&v), ["a_b", "c"]);
    }

    #[test]
    fn bug_types_put_bug_first() {
        let t: Vec<String> = ["Story", "Defect", "Bug", "Test"]
            .map(String::from)
            .to_vec();
        assert_eq!(bug_types(&t), ["Bug", "Defect"]);
    }
}
