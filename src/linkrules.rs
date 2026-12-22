//! Which issue types are linked with what kind of link, and in which case, as the team defines it
//! in Settings: "an NCR *is created by* the test execution that found it", "a test *tests* a story".
//!
//! The rules are used where the app creates links ([`connect`]), where it reads them (a rule can
//! say that no other link between its types counts, [`sort`]; which links are fixes, [`is_fix`])
//! and for the list of issues whose links are missing or different ([`check`]). They can be
//! suggested from the links a project already has ([`suggest`]). Without rules nothing changes.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::LazyLock;

use anyhow::{bail, Context, Result};
use futures::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::jira::JiraApi;
use crate::models::{Issue, Link, LinkKind};

/// In which case a link is made.
pub const CASES: [&str; 5] = ["covers", "found", "verifies", "fixes", "other"];
/// More rules than anybody needs.
const MAX_RULES: usize = 60;
/// Issues of one type read to suggest rules, and to check them.
const SAMPLE: usize = 150;
const MAX_CHECKED: usize = 3000;
/// Findings shown at most.
const MAX_ROWS: usize = 1500;
/// Links changed with one approval at most.
pub const MAX_CHANGES: usize = 300;

/// "from … link … to": every issue of a type in `from` is or can be linked like this to issues of
/// the types in `to`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkRule {
    pub from: Vec<String>,
    pub to: Vec<String>,
    /// The link type's name in Jira
    pub link: String,
    /// "outward" | "inward" as seen from `from`; "both": the link reads the same from both sides
    pub direction: String,
    /// As Jira words it from `from`'s side: "is created by"
    pub phrase: String,
    /// One of [`CASES`]
    pub case: String,
    /// The case in the team's words
    pub note: String,
    /// Every issue of `from` should have this link
    pub expected: bool,
    /// Expected only of issues with one of these: "" (all) | "status" | "label"
    pub only_by: String,
    pub only: Vec<String>,
    /// Other links between these types do not count
    pub strict: bool,
}

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn among(types: &[String], t: &str) -> bool {
    let t = norm(t);
    !t.is_empty() && types.iter().any(|x| norm(x) == t)
}

impl LinkRule {
    /// The rule is about issues of these two types, whichever side they are on.
    fn between(&self, a: &str, b: &str) -> bool {
        (among(&self.from, a) && among(&self.to, b)) || (among(&self.to, a) && among(&self.from, b))
    }

    /// `l`, a link listed on an issue of type `of`, is the link of this rule.
    fn fits(&self, of: &str, l: &Link) -> bool {
        if !l.link_type.eq_ignore_ascii_case(&self.link) {
            return false;
        }
        let same = self.direction == "both";
        (among(&self.from, of)
            && among(&self.to, &l.issue_type)
            && (same || l.direction == self.direction))
            || (among(&self.to, of)
                && among(&self.from, &l.issue_type)
                && (same || l.direction != self.direction))
    }

    /// The link is expected of this issue.
    fn asked_of(&self, i: &Issue) -> bool {
        let has = |v: &str| self.only.iter().any(|x| x.eq_ignore_ascii_case(v));
        match self.only_by.as_str() {
            "status" => has(&i.status),
            "label" => i.labels.iter().any(|l| has(l)),
            _ => true,
        }
    }
}

/// The rules as they are kept, or what is wrong with them.
pub fn clean(rules: &[LinkRule]) -> Result<Vec<LinkRule>> {
    if rules.len() > MAX_RULES {
        bail!("at most {MAX_RULES} link rules can be saved");
    }
    let names = |v: &[String]| {
        let mut out: Vec<String> = vec![];
        for x in v.iter().map(|x| x.trim()).filter(|x| !x.is_empty()) {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(x)) {
                out.push(x.chars().take(100).collect());
            }
        }
        out
    };
    let mut out: Vec<LinkRule> = vec![];
    for r in rules {
        let (from, to, only) = (names(&r.from), names(&r.to), names(&r.only));
        let link = r.link.trim().to_string();
        if from.is_empty() || to.is_empty() || link.is_empty() {
            bail!("a link rule needs issue types on both sides and a link type");
        }
        if !["outward", "inward", "both"].contains(&r.direction.as_str()) {
            bail!("unknown link direction \"{}\"", r.direction);
        }
        if !CASES.contains(&r.case.as_str()) {
            bail!("unknown case \"{}\" of a link rule", r.case);
        }
        if !["", "status", "label"].contains(&r.only_by.as_str()) {
            bail!("unknown condition \"{}\" of a link rule", r.only_by);
        }
        let phrase = r.phrase.trim();
        let rule = LinkRule {
            phrase: if phrase.is_empty() { &link } else { phrase }
                .chars()
                .take(100)
                .collect(),
            note: r.note.trim().chars().take(300).collect(),
            only_by: if only.is_empty() {
                String::new()
            } else {
                r.only_by.clone()
            },
            from,
            to,
            link,
            only,
            ..r.clone()
        };
        if !out.contains(&rule) {
            out.push(rule);
        }
    }
    Ok(out)
}

/// Does this link, listed on an issue of type `of`, count? It does unless a rule for the two types
/// says that only its own link counts, and no rule for them names this one.
fn counts(rules: &[LinkRule], of: &str, l: &Link) -> bool {
    let mut strict = false;
    for r in rules.iter().filter(|r| r.between(of, &l.issue_type)) {
        if r.fits(of, l) {
            return true;
        }
        strict |= r.strict;
    }
    !strict
}

/// Put the links that do not count aside, so that no page of the app takes them for one.
pub fn sort(rules: &[LinkRule], i: &mut Issue) {
    if i.links.iter().all(|l| counts(rules, &i.issue_type, l)) {
        return;
    }
    let (links, other) = std::mem::take(&mut i.links)
        .into_iter()
        .partition(|l| counts(rules, &i.issue_type, l));
    i.links = links;
    i.other_links = other;
}

/// The rule for linking `a` with `b` in one of these cases, the first case that has one.
pub fn rule_for<'a>(
    rules: &'a [LinkRule],
    cases: &[&str],
    a: &str,
    b: &str,
) -> Option<&'a LinkRule> {
    cases
        .iter()
        .find_map(|c| rules.iter().find(|r| r.case == *c && r.between(a, b)))
}

/// How a new link between issues of type `a` and `b` reads from `a`'s side, by the rule or else by
/// the link type `otherwise`: (type, from a to b?, words).
pub fn wording(
    rules: &[LinkRule],
    cases: &[&str],
    a: &str,
    b: &str,
    otherwise: &str,
    kinds: &[LinkKind],
) -> (String, bool, String) {
    let words = |link: &str, onward: bool| {
        kinds
            .iter()
            .find(|k| k.name.eq_ignore_ascii_case(link))
            .map(|k| if onward { &k.outward } else { &k.inward })
            .filter(|p| !p.is_empty())
            .cloned()
            .unwrap_or_else(|| link.to_string())
    };
    match rule_for(rules, cases, a, b) {
        Some(r) => {
            let from_a = among(&r.from, a) && among(&r.to, b);
            let onward = (r.direction != "inward") == from_a;
            let text = match from_a {
                true if !r.phrase.is_empty() => r.phrase.clone(),
                _ => words(&r.link, onward),
            };
            (r.link.clone(), onward, text)
        }
        None => (otherwise.to_string(), true, words(otherwise, true)),
    }
}

/// Link `a` with `b` (key, issue type) as the rule for this case says, else with the link type
/// `otherwise` from `a` to `b`.
pub async fn connect(
    jira: &dyn JiraApi,
    rules: &[LinkRule],
    cases: &[&str],
    a: (&str, &str),
    b: (&str, &str),
    otherwise: &str,
) -> Result<()> {
    let (link, onward, _) = wording(rules, cases, a.1, b.1, otherwise, &[]);
    match onward {
        true => jira.link(a.0, b.0, &link).await,
        false => jira.link(b.0, a.0, &link).await,
    }
}

/// The issue types of `keys`, read only when there are rules to choose from.
pub async fn types_of(
    jira: &dyn JiraApi,
    rules: &[LinkRule],
    keys: &BTreeSet<String>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if rules.is_empty() {
        return out;
    }
    let keys: Vec<&str> = keys
        .iter()
        .map(|k| k.as_str())
        .filter(|k| !k.is_empty())
        .collect();
    for part in keys.chunks(100) {
        match jira
            .search(&format!("key in ({})", part.join(", ")), part.len())
            .await
        {
            Ok(found) => out.extend(found.into_iter().map(|i| (i.key, i.issue_type))),
            Err(e) => tracing::warn!("issue types for the link rules not read: {e:#}"),
        }
    }
    out
}

/// Can this link of an NCR or bug be the fix? Not when a rule says it is something else (where it
/// was found, its test), and only when it is one, where a rule says how fixes are linked.
pub fn is_fix(rules: &[LinkRule], of: &str, l: &Link) -> bool {
    let mut fitting = rules.iter().filter(|r| r.fits(of, l)).peekable();
    if fitting.peek().is_some() {
        return fitting.any(|r| r.case == "fixes" || r.case == "other");
    }
    !rules
        .iter()
        .any(|r| r.case == "fixes" && r.between(of, &l.issue_type))
}

// ---------------------------------------------------------------- suggesting rules

/// What a type of issue is for the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Test,
    Ncr,
    Bug,
    Execution,
    Set,
    Story,
    Other,
}

/// The issue types by what they are for the app.
#[derive(Clone, Debug, Default)]
pub struct Roles {
    pub tests: Vec<String>,
    pub ncrs: Vec<String>,
    pub bugs: Vec<String>,
    pub executions: Vec<String>,
    pub sets: Vec<String>,
    pub stories: Vec<String>,
}

impl Roles {
    fn of(&self, t: &str) -> Role {
        [
            (&self.tests, Role::Test),
            (&self.ncrs, Role::Ncr),
            (&self.bugs, Role::Bug),
            (&self.executions, Role::Execution),
            (&self.sets, Role::Set),
            (&self.stories, Role::Story),
        ]
        .into_iter()
        .find(|(v, _)| among(v, t))
        .map_or(Role::Other, |(_, r)| r)
    }
}

/// A rule found in a project's links: `have` of the `of` issues read have the link.
#[derive(Clone, Debug, Serialize)]
pub struct Suggestion {
    pub rule: LinkRule,
    pub have: usize,
    pub of: usize,
}

/// `a` is the side a rule about these two is told from.
fn leads(a: Role, b: Role) -> bool {
    use Role::*;
    matches!(
        (a, b),
        (Test, Story) | (Ncr | Bug, Test | Execution | Set | Story)
    )
}

/// The case a link between these types is made in, by its words.
fn case_of(from: Role, to: Role, phrase: &str) -> &'static str {
    let p = phrase.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| p.contains(w));
    let origin = says(&[
        "creat", "found", "caus", "detect", "discover", "reveal", "rais", "report", "oluştur",
        "bul", "neden",
    ]);
    let checks = says(&["verif", "test", "valid", "doğrula"]);
    use Role::*;
    match (from, to) {
        (Test, Story) | (Story, Test) => "covers",
        (Ncr | Bug, Test) | (Test, Ncr | Bug) if checks && !origin => "verifies",
        (Ncr | Bug, Test | Execution | Set) | (Test | Execution | Set, Ncr | Bug) => "found",
        _ if (matches!(from, Ncr | Bug) || matches!(to, Ncr | Bug))
            && says(&[
                "fix",
                "solv",
                "implement",
                "correct",
                "resolv",
                "address",
                "düzelt",
                "çöz",
                "gider",
            ]) =>
        {
            "fixes"
        }
        _ => "other",
    }
}

/// Rules that describe the links these issues have, the most used first.
pub fn suggest(issues: &[Issue], kinds: &[LinkKind], roles: &Roles) -> Vec<Suggestion> {
    // how many issues of a type were read
    let keys: BTreeSet<&str> = issues.iter().map(|i| i.key.as_str()).collect();
    let mut read: BTreeMap<&str, usize> = BTreeMap::new();
    for i in issues {
        *read.entry(&i.issue_type).or_default() += 1;
    }
    // (link type, from type, to type), read outward -> the issues on either side that have it
    type Ends<'a> = (BTreeSet<&'a str>, BTreeSet<&'a str>);
    let mut seen: BTreeMap<(String, String, String), Ends> = BTreeMap::new();
    let same = |link: &str| {
        kinds
            .iter()
            .find(|k| k.name.eq_ignore_ascii_case(link))
            .is_some_and(|k| k.inward == k.outward)
    };
    for i in issues {
        for l in i.links.iter().chain(&i.other_links) {
            if l.issue_type.is_empty() || l.link_type.is_empty() {
                continue;
            }
            let mut out = l.direction == "outward";
            if same(&l.link_type) {
                // it has no direction: always the same way round
                out = (roles.of(&i.issue_type), &i.issue_type)
                    <= (roles.of(&l.issue_type), &l.issue_type);
            }
            let (a, b) = if out {
                (&i.issue_type, &l.issue_type)
            } else {
                (&l.issue_type, &i.issue_type)
            };
            let ends = seen
                .entry((l.link_type.clone(), a.clone(), b.clone()))
                .or_default();
            // only issues that were read count, so the share is right
            let (me, other) = if out {
                (&mut ends.0, &mut ends.1)
            } else {
                (&mut ends.1, &mut ends.0)
            };
            me.insert(&i.key);
            if keys.contains(l.key.as_str()) {
                other.insert(&l.key);
            }
        }
    }
    let mut out: Vec<Suggestion> = vec![];
    for ((link, a, b), (of_a, of_b)) in seen {
        let total = |t: &str| read.get(t).copied().unwrap_or(0);
        let share = |n: usize, t: &str| match total(t) {
            0 => 0.0,
            all => n as f64 / all as f64,
        };
        let (sa, sb) = (share(of_a.len(), &a), share(of_b.len(), &b));
        // a test covers a story, an NCR is found by a test; else the side whose issues nearly all
        // have the link is the one it is expected of
        let (ra, rb) = (roles.of(&a), roles.of(&b));
        let from_a = match (leads(ra, rb), leads(rb, ra)) {
            (true, _) => true,
            (_, true) => false,
            _ if (sa - sb).abs() < 0.1 => ra <= rb,
            _ => sa > sb,
        };
        let (have, share) = if from_a {
            (of_a.len(), sa)
        } else {
            (of_b.len(), sb)
        };
        if have < 2 || (share < 0.03 && have < 5) {
            continue;
        }
        let (from, to) = if from_a { (&a, &b) } else { (&b, &a) };
        let kind = kinds.iter().find(|k| k.name.eq_ignore_ascii_case(&link));
        let phrase = kind
            .map(|k| if from_a { &k.outward } else { &k.inward })
            .filter(|p| !p.is_empty())
            .unwrap_or(&link)
            .clone();
        let of = total(from);
        out.push(Suggestion {
            rule: LinkRule {
                case: case_of(roles.of(from), roles.of(to), &phrase).into(),
                from: vec![from.clone()],
                to: vec![to.clone()],
                direction: match (same(&link), from_a) {
                    (true, _) => "both",
                    (_, true) => "outward",
                    _ => "inward",
                }
                .into(),
                phrase,
                expected: share >= 0.8 && of >= 5,
                link,
                ..Default::default()
            },
            have,
            of,
        });
    }
    out.sort_by_key(|s| {
        let case = CASES.iter().position(|c| *c == s.rule.case);
        (case, std::cmp::Reverse(s.have), s.rule.from.clone())
    });
    // tests of stories, tasks, … are one rule when the link is the same
    let mut merged: Vec<Suggestion> = vec![];
    for s in out {
        let like = merged.iter_mut().find(|m| {
            s.rule.case == "covers"
                && m.rule.case == "covers"
                && m.rule.from == s.rule.from
                && m.rule.link == s.rule.link
                && m.rule.direction == s.rule.direction
        });
        match like {
            Some(m) => {
                m.rule.to.extend(s.rule.to);
                let fits = |i: &&Issue| {
                    among(&m.rule.from, &i.issue_type)
                        && i.links
                            .iter()
                            .chain(&i.other_links)
                            .any(|l| m.rule.fits(&i.issue_type, l))
                };
                m.have = issues.iter().filter(fits).count();
                m.rule.expected = m.of >= 5 && m.have * 10 >= m.of * 8;
            }
            None => merged.push(s),
        }
    }
    merged
}

// ---------------------------------------------------------------- checking a project

static KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z][A-Z0-9_]+-[1-9][0-9]*\b").expect("a valid pattern"));

/// An issue without the link a rule expects, or with another one.
#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    /// The number of the rule
    pub rule: usize,
    pub key: String,
    #[serde(rename = "type")]
    pub issue_type: String,
    pub summary: String,
    pub status: String,
    pub done: bool,
    /// "missing" | "different"
    pub state: &'static str,
    /// "different": the links it has instead
    pub have: Vec<Link>,
    /// "missing": issues its text names that would fit
    pub named: Vec<String>,
}

/// What `issues` have and lack of `rules`: for each rule (issues it is expected of or that have
/// it, those that have it), and the findings.
pub fn check(rules: &[LinkRule], issues: &[Issue]) -> (Vec<(usize, usize)>, Vec<Finding>) {
    // Jira lists a link on both issues, but one side may not have been read
    let mut back: HashMap<&str, Vec<Link>> = HashMap::new();
    for i in issues {
        for l in i.links.iter().chain(&i.other_links) {
            back.entry(&l.key).or_default().push(Link {
                link_type: l.link_type.clone(),
                direction: if l.direction == "outward" {
                    "inward".into()
                } else {
                    "outward".into()
                },
                key: i.key.clone(),
                issue_type: i.issue_type.clone(),
            });
        }
    }
    let mut counts = vec![];
    let mut out: Vec<Finding> = vec![];
    let mut told: BTreeSet<(String, String)> = BTreeSet::new();
    for (n, r) in rules.iter().enumerate() {
        let (mut asked, mut have) = (0, 0);
        for i in issues.iter().filter(|i| among(&r.from, &i.issue_type)) {
            let mut links: Vec<Link> = vec![];
            for l in i
                .links
                .iter()
                .chain(&i.other_links)
                .chain(back.get(i.key.as_str()).into_iter().flatten())
                .filter(|l| among(&r.to, &l.issue_type))
            {
                if !links.contains(l) {
                    links.push(l.clone());
                }
            }
            let ok = links.iter().any(|l| r.fits(&i.issue_type, l));
            let expected = r.expected && r.asked_of(i);
            asked += (ok || expected) as usize;
            have += ok as usize;
            if ok {
                continue;
            }
            // links between these types that no rule knows
            links.retain(|l| {
                !rules.iter().any(|x| x.fits(&i.issue_type, l))
                    && told.insert((i.key.clone(), l.key.clone()))
            });
            let state = match links.is_empty() {
                false => "different",
                true if expected => "missing",
                true => continue,
            };
            let named: BTreeSet<&str> = if state == "missing" {
                let details = i.details.iter().map(|(_, v)| v.as_str());
                [i.summary.as_str(), i.description.as_str()]
                    .into_iter()
                    .chain(details)
                    .flat_map(|t| KEY.find_iter(t).map(|m| m.as_str()))
                    .filter(|k| *k != i.key)
                    .collect()
            } else {
                BTreeSet::new()
            };
            out.push(Finding {
                rule: n,
                key: i.key.clone(),
                issue_type: i.issue_type.clone(),
                summary: i.summary.clone(),
                status: i.status.clone(),
                done: i.done,
                state,
                have: links,
                named: named.into_iter().take(12).map(String::from).collect(),
            });
        }
        counts.push((asked, have));
    }
    (counts, out)
}

/// A link to make (and one to remove) that was approved.
#[derive(Clone, Debug, Deserialize)]
pub struct LinkChange {
    pub from: String,
    pub to: String,
    /// The link type and direction of the rule
    pub link: String,
    pub direction: String,
    /// The issue types `to` can have
    #[serde(default)]
    pub types: Vec<String>,
    /// The type of the link to remove between the two
    #[serde(default)]
    pub remove: String,
}

impl Analyzer {
    async fn link_roles(&self, project: &str) -> Roles {
        let known = self.issue_type_names(project).await;
        let (plans, executions) = self.plan_types_for(project).await;
        let (ncrs, _) = self.ncr_types_for(project).await;
        let bugs = crate::bugs::bug_types(&known);
        Roles {
            tests: vec![self.s.test_issue_type.clone()],
            stories: self
                .requirement_types_for(project)
                .await
                .into_iter()
                .filter(|t| !among(&bugs, t) && !among(&ncrs, t))
                .collect(),
            sets: [plans, vec![self.s.test_set_type.clone()]].concat(),
            executions,
            ncrs,
            bugs,
        }
    }

    /// Rules suggested from the links of the project's newest issues of each type.
    pub async fn suggest_link_rules(&self, project: &str) -> Result<Value> {
        let types = self
            .jira
            .issue_types(project)
            .await
            .context("reading the issue types of the project")?;
        let kinds = self.jira.link_kinds().await?;
        let asks: Vec<String> = types
            .iter()
            .map(|t| {
                let t = crate::types::jql_list(std::slice::from_ref(t));
                format!("project = \"{project}\" AND issuetype in ({t}) ORDER BY created DESC")
            })
            .collect();
        let read: Vec<Result<Vec<Issue>>> = futures::stream::iter(asks)
            .map(|q| async move { self.jira.search(&q, SAMPLE).await })
            .buffered(4)
            .collect()
            .await;
        let mut issues: Vec<Issue> = vec![];
        let mut unread = vec![];
        let mut why = None;
        let mut keys = BTreeSet::new();
        for (t, r) in types.iter().zip(read) {
            match r {
                Ok(v) => issues.extend(v.into_iter().filter(|i| keys.insert(i.key.clone()))),
                Err(e) => {
                    tracing::warn!("{t} of {project} not read for link rules: {e:#}");
                    unread.push(t.clone());
                    why = why.or(Some(e));
                }
            }
        }
        if let Some(e) = why.filter(|_| issues.is_empty()) {
            return Err(e);
        }
        let roles = self.link_roles(project).await;
        let found = suggest(&issues, &kinds, &roles);
        Ok(json!({"project": project, "read": issues.len(), "unread": unread, "rules": found}))
    }

    /// The issues of the project whose links are missing or different from the rules.
    pub async fn check_links(&self, project: &str) -> Result<Value> {
        let rules = &self.s.link_rules;
        let known = self.issue_type_names(project).await;
        let mut wanted: Vec<String> = vec![];
        for t in rules.iter().flat_map(|r| &r.from) {
            if !among(&wanted, t) {
                wanted.push(t.clone());
            }
        }
        let types = if known.is_empty() {
            wanted
        } else {
            crate::types::match_types(&wanted, &known)
        };
        let issues = if types.is_empty() {
            vec![]
        } else {
            let q = format!(
                "project = \"{project}\" AND issuetype in ({}) ORDER BY created DESC",
                crate::types::jql_list(&types)
            );
            self.jira.search(&q, MAX_CHECKED).await?
        };
        let (counts, mut rows) = check(rules, &issues);
        // which of the issues named in the texts would fit
        let named: BTreeSet<String> = rows.iter().flat_map(|r| r.named.clone()).collect();
        let mut kind: HashMap<String, (String, String)> = issues
            .iter()
            .filter(|i| named.contains(&i.key))
            .map(|i| (i.key.clone(), (i.issue_type.clone(), i.summary.clone())))
            .collect();
        let unknown: Vec<&String> = named.iter().filter(|k| !kind.contains_key(*k)).collect();
        for part in unknown.iter().take(500).collect::<Vec<_>>().chunks(100) {
            let keys: Vec<&str> = part.iter().map(|k| k.as_str()).collect();
            // a key that does not exist makes the whole search fail: then nothing is offered
            if let Ok(found) = self
                .jira
                .search(&format!("key in ({})", keys.join(", ")), keys.len())
                .await
            {
                kind.extend(
                    found
                        .into_iter()
                        .map(|i| (i.key, (i.issue_type, i.summary))),
                );
            }
        }
        for r in &mut rows {
            let to = &rules[r.rule].to;
            r.named
                .retain(|k| kind.get(k).is_some_and(|(t, _)| among(to, t)));
        }
        let found = rows.len();
        rows.truncate(MAX_ROWS);
        let names: BTreeMap<&String, &(String, String)> = kind
            .iter()
            .filter(|(k, _)| rows.iter().any(|r| r.named.contains(k)))
            .collect();
        let rules: Vec<Value> = rules
            .iter()
            .zip(counts)
            .map(|(r, (asked, have))| {
                let mut v = json!(r);
                v["asked"] = json!(asked);
                v["have"] = json!(have);
                v["here"] = json!(known.is_empty() || r.from.iter().any(|t| among(&known, t)));
                v
            })
            .collect();
        Ok(json!({
            "rules": rules, "rows": rows, "found": found, "names": names,
            "read": issues.len(), "limited": issues.len() >= MAX_CHECKED,
            "link_kinds": self.jira.link_kinds().await.unwrap_or_default(),
        }))
    }

    /// Make the approved links, one after the other; one that fails does not stop the others.
    pub async fn change_links(&self, project: &str, changes: &[LinkChange]) -> Result<Value> {
        if changes.is_empty() {
            bail!("no link was selected");
        }
        if changes.len() > MAX_CHANGES {
            bail!("at most {MAX_CHANGES} links can be changed at a time");
        }
        let _writing = self.store.begin_write(project, "changing links")?;
        let mut types: HashMap<String, String> = HashMap::new();
        let keys: BTreeSet<String> = changes
            .iter()
            .flat_map(|c| [c.from.trim().to_string(), c.to.trim().to_string()])
            .collect();
        if let Some(k) = keys
            .iter()
            .find(|k| KEY.find(k).is_none_or(|m| m.as_str() != k.as_str()))
        {
            bail!("\"{k}\" is not an issue key");
        }
        let all: Vec<&String> = keys.iter().collect();
        for part in all.chunks(100) {
            let ask = |keys: &[&String]| {
                let list: Vec<&str> = keys.iter().map(|k| k.as_str()).collect();
                format!("key in ({})", list.join(", "))
            };
            match self.jira.search(&ask(part), part.len()).await {
                Ok(v) => types.extend(v.into_iter().map(|i| (i.key, i.issue_type))),
                // one that does not exist fails the search for all
                Err(_) => {
                    for k in part {
                        if let Ok(v) = self.jira.search(&ask(&[k]), 1).await {
                            types.extend(v.into_iter().map(|i| (i.key, i.issue_type)));
                        }
                    }
                }
            }
        }
        let (mut done, mut failed) = (vec![], vec![]);
        for c in changes {
            let (from, to) = (c.from.trim(), c.to.trim());
            let one = async {
                if !from.starts_with(&format!("{project}-")) {
                    bail!("{from} is not an issue of {project}");
                }
                let of = |k: &str| {
                    types
                        .get(k)
                        .cloned()
                        .with_context(|| format!("{k} was not found in Jira"))
                };
                let (a, b) = (of(from)?, of(to)?);
                if !c.types.is_empty() && !among(&c.types, &b) {
                    bail!("{to} is a {b}, not a {}", c.types.join(" / "));
                }
                let rule = self.s.link_rules.iter().find(|r| {
                    r.link.eq_ignore_ascii_case(&c.link)
                        && r.direction == c.direction
                        && among(&r.from, &a)
                        && among(&r.to, &b)
                });
                let Some(r) = rule else {
                    bail!("{to} is a {b}: no link rule fits");
                };
                if self.s.dry_run {
                    tracing::info!("[dry-run] would link {from} {} {to}", r.phrase);
                    return Ok(());
                }
                // Jira removes a link by its type: one of the same type, made the other way round,
                // goes first
                let first = c.remove.eq_ignore_ascii_case(&r.link);
                if !c.remove.is_empty() && first {
                    self.jira.unlink(from, to, &c.remove).await?;
                }
                let (a, b) = match r.direction.as_str() {
                    "inward" => (to, from),
                    _ => (from, to),
                };
                if let Err(e) = self.jira.link(a, b, &r.link).await {
                    // never leave the two without a link
                    if first && self.jira.link(b, a, &r.link).await.is_err() {
                        return Err(
                            e.context("the old link was removed, the new one was not added")
                        );
                    }
                    return Err(e);
                }
                if !c.remove.is_empty() && !first {
                    self.jira
                        .unlink(from, to, &c.remove)
                        .await
                        .context("the new link was added, the old one is still there")?;
                }
                anyhow::Ok(())
            };
            match one.await {
                Ok(()) => done.push(json!({"from": from, "to": to})),
                Err(e) => {
                    failed.push(json!({"from": from, "to": to, "error": format!("{e:#}")}));
                }
            }
        }
        Ok(json!({"done": done, "failed": failed, "dry_run": self.s.dry_run}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(ty: &str, dir: &str, key: &str, of: &str) -> Link {
        Link {
            link_type: ty.into(),
            direction: dir.into(),
            key: key.into(),
            issue_type: of.into(),
        }
    }

    fn issue(key: &str, ty: &str, links: Vec<Link>) -> Issue {
        Issue {
            key: key.into(),
            issue_type: ty.into(),
            links,
            ..Default::default()
        }
    }

    fn rule(from: &str, to: &str, link: &str, direction: &str, case: &str) -> LinkRule {
        LinkRule {
            from: vec![from.into()],
            to: to.split('|').map(String::from).collect(),
            link: link.into(),
            direction: direction.into(),
            case: case.into(),
            ..Default::default()
        }
    }

    fn kinds() -> Vec<LinkKind> {
        [
            ("Created", "is created by", "created"),
            ("Relates", "relates to", "relates to"),
            ("Tests", "is tested by", "tests"),
        ]
        .map(|(n, i, o)| LinkKind {
            name: n.into(),
            inward: i.into(),
            outward: o.into(),
        })
        .to_vec()
    }

    #[test]
    fn a_strict_rule_puts_other_links_between_its_types_aside() {
        let mut r = rule("Test", "Story", "Tests", "outward", "covers");
        let mut story = issue(
            "P-1",
            "Story",
            vec![
                link("Tests", "inward", "P-10", "Test"),
                link("Relates", "outward", "P-11", "Test"),
                // the wrong way round: the story tests the test
                link("Tests", "outward", "P-12", "Test"),
                link("Blocks", "outward", "P-2", "Story"),
            ],
        );
        sort(&[r.clone()], &mut story);
        assert_eq!((story.links.len(), story.other_links.len()), (4, 0));
        r.strict = true;
        sort(&[r.clone()], &mut story);
        let keys = |v: &[Link]| v.iter().map(|l| l.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&story.links), ["P-10", "P-2"]);
        assert_eq!(keys(&story.other_links), ["P-11", "P-12"]);
        // a second rule for the same types counts too
        let relates = rule("Story", "Test", "Relates", "both", "other");
        let l = link("Relates", "inward", "P-1", "Story");
        assert!(!counts(&[r.clone()], "Test", &l));
        assert!(counts(&[r, relates], "Test", &l));
    }

    #[test]
    fn a_new_link_goes_the_way_the_rule_says() {
        let rules = [
            LinkRule {
                phrase: "is created by".into(),
                ..rule("NCR", "Test Execution|Test", "Created", "inward", "found")
            },
            rule("Test", "Story", "Tests", "outward", "covers"),
        ];
        let way =
            |cases: &[&str], a: &str, b: &str| wording(&rules, cases, a, b, "Relates", &kinds());
        let of = |t: &str, on: bool, w: &str| (t.to_string(), on, w.to_string());
        assert_eq!(
            way(&["found"], "NCR", "Test Execution"),
            of("Created", false, "is created by")
        );
        // the same rule from the other side, in Jira's words
        assert_eq!(
            way(&["found"], "Test", "ncr"),
            of("Created", true, "created")
        );
        assert_eq!(
            way(&["covers"], "Test", "Story"),
            of("Tests", true, "tests")
        );
        assert_eq!(
            way(&["covers"], "Story", "Test"),
            of("Tests", false, "is tested by")
        );
        // no rule for these types or this case
        assert_eq!(
            way(&["covers"], "Test", "NCR"),
            of("Relates", true, "relates to")
        );
    }

    #[test]
    fn rules_are_suggested_from_the_links_of_a_project() {
        let mut v = vec![];
        for n in 0..10 {
            let k = |p: &str| format!("{p}-{n}");
            v.push(issue(
                &k("NCR"),
                "NonconformityReport",
                vec![
                    link("Created", "inward", &k("EX"), "Test Execution"),
                    link("Created", "inward", &k("T"), "Test"),
                ],
            ));
            let to = if n < 6 { "Story" } else { "Task" };
            let mut links = vec![link("Created", "outward", &k("NCR"), "NonconformityReport")];
            if n < 9 {
                links.push(link("Tests", "outward", &k("S"), to));
            }
            v.push(issue(&k("T"), "Test", links));
            v.push(issue(
                &k("S"),
                to,
                vec![link("Tests", "inward", &k("T"), "Test")],
            ));
        }
        // one single link is nobody's rule
        v[2].links.push(link("Relates", "inward", "X-1", "Epic"));
        let roles = Roles {
            tests: vec!["Test".into()],
            ncrs: vec!["NonconformityReport".into()],
            executions: vec!["Test Execution".into()],
            stories: vec!["Story".into(), "Task".into()],
            ..Default::default()
        };
        let found: Vec<String> = suggest(&v, &kinds(), &roles)
            .iter()
            .map(|s| {
                let r = &s.rule;
                format!(
                    "{} {} {} [{}] {}/{} {}",
                    r.from.join("+"),
                    r.phrase,
                    r.to.join("+"),
                    r.case,
                    s.have,
                    s.of,
                    r.expected
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                "Test tests Story+Task [covers] 9/10 true",
                "NonconformityReport is created by Test [found] 10/10 true",
                "NonconformityReport is created by Test Execution [found] 10/10 true",
            ]
        );
    }

    #[test]
    fn missing_and_different_links_are_found() {
        let mut found = rule("NCR", "Test Execution", "Created", "inward", "found");
        found.expected = true;
        let mut fixed = rule("NCR", "Story", "Fixes", "inward", "fixes");
        (fixed.expected, fixed.only_by) = (true, "status".into());
        fixed.only = vec!["Closed".into()];
        let covers = rule("Test", "Story", "Tests", "outward", "covers");
        let rules = clean(&[found, fixed, covers]).unwrap();
        let mut closed = issue("P-2", "NCR", vec![]);
        closed.status = "closed".into();
        closed.description = "Found in PR-40 with build UTF-8, see P-2.".into();
        let issues = [
            issue(
                "P-1",
                "NCR",
                vec![link("Created", "inward", "P-40", "Test Execution")],
            ),
            closed,
            issue(
                "P-3",
                "NCR",
                vec![link("Relates", "outward", "P-40", "Test Execution")],
            ),
            // the link is only listed on the test
            issue(
                "P-10",
                "Test",
                vec![link("Relates", "outward", "P-20", "Story")],
            ),
            issue("P-11", "Test", vec![]),
        ];
        let (counts, rows) = check(&rules, &issues);
        assert_eq!(counts, [(3, 1), (1, 0), (0, 0)]);
        let rows: Vec<(usize, &str, &str, usize)> = rows
            .iter()
            .map(|r| (r.rule, r.key.as_str(), r.state, r.named.len()))
            .collect();
        assert_eq!(
            rows,
            [
                (0, "P-2", "missing", 2),
                (0, "P-3", "different", 0),
                (1, "P-2", "missing", 2),
                (2, "P-10", "different", 0),
            ]
        );
    }

    #[test]
    fn a_link_to_where_it_was_found_is_not_the_fix() {
        let test = link("Created", "inward", "P-9", "Change");
        let story = link("Relates", "outward", "P-4", "Story");
        assert!(is_fix(&[], "NCR", &test));
        let found = rule("NCR", "Change", "Created", "inward", "found");
        let fixes = rule("NCR", "Story", "Fixes", "inward", "fixes");
        assert!(!is_fix(std::slice::from_ref(&found), "NCR", &test));
        assert!(is_fix(&[found], "NCR", &story));
        // the team links fixes with "fixes": a "relates to" is none
        assert!(!is_fix(std::slice::from_ref(&fixes), "NCR", &story));
        let fix = link("Fixes", "inward", "P-4", "Story");
        assert!(is_fix(&[fixes], "NCR", &fix));
    }

    #[test]
    fn unusable_rules_are_refused() {
        let ok = rule("NCR", "Test", "Created", "inward", "found");
        assert_eq!(clean(&[ok.clone(), ok.clone()]).unwrap().len(), 1);
        for wrong in [
            rule("", "Test", "Created", "inward", "found"),
            rule("NCR", "Test", " ", "inward", "found"),
            rule("NCR", "Test", "Created", "up", "found"),
            rule("NCR", "Test", "Created", "inward", "never"),
        ] {
            assert!(clean(&[wrong]).is_err());
        }
    }
}
