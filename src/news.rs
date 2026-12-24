//! The personal dashboard: what others added or changed in Jira in the last days, and for each
//! issue what a tester does next ("its text changed: 3 tests may need an update").
//!
//! Nothing is lost by not looking: an issue stays until it is marked as done, and comes back when
//! somebody changes it again. The next action comes from rules, not from the AI, so the page is
//! there as fast as Jira answers.
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use jiff::{SignedDuration, Timestamp};
use serde_json::{json, Map, Value};

use crate::analyzer::Analyzer;
use crate::dates::{time, Day};
use crate::models::{Issue, IssueNews, JiraUser};
use crate::store::Store;
use crate::types::{jql_list, match_types};

/// Changed issues read per project, newest first.
pub const LIMIT: usize = 200;
/// How far back the page can look, in days.
pub const MAX_DAYS: i64 = 30;
/// Changes listed per issue.
const EVENTS: usize = 10;
/// Longest value or comment sent to the page, in characters.
const TEXT: usize = 400;
/// Open issues of yours that are listed.
const MINE: usize = 50;
/// What was marked as done: issue -> time of the last change that was seen.
const DONE_KEY: &str = "news_done";

/// Fields whose history says nothing to a tester.
const NOISE: &[&str] = &[
    "rank",
    "global rank",
    "workflow",
    "timespent",
    "timeestimate",
    "timeoriginalestimate",
    "worklogid",
    "remoteissuelink",
    "remoteworkitemlink",
    "epic child",
    "attachment",
    "issueparentassociation",
    "watchers",
    "votes",
    "epic color",
    "epic colour",
    "epic status",
    "story points",
];

/// What an issue is to a tester.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Story,
    Bug,
    Ncr,
    Epic,
    Test,
    Execution,
    Plan,
    Other,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Story => "story",
            Kind::Bug => "bug",
            Kind::Ncr => "ncr",
            Kind::Epic => "epic",
            Kind::Test => "test",
            Kind::Execution => "execution",
            Kind::Plan => "plan",
            Kind::Other => "other",
        }
    }
}

/// The issue types of a project by what they are.
#[derive(Clone, Debug, Default)]
pub struct Kinds {
    pub stories: Vec<String>,
    pub ncrs: Vec<String>,
    pub tests: Vec<String>,
    pub executions: Vec<String>,
    pub plans: Vec<String>,
    pub epics: Vec<String>,
    pub bugs: Vec<String>,
    /// The statuses in which NCRs and bugs are closed, where the team chose them
    pub closing: Option<Vec<String>>,
}

impl Kinds {
    /// The chosen statuses for an NCR or bug.
    fn closing(&self, i: &Issue) -> Option<&[String]> {
        let problem = matches!(self.of(i), Kind::Ncr | Kind::Bug);
        self.closing.as_deref().filter(|_| problem)
    }

    pub fn of(&self, i: &Issue) -> Kind {
        let is = |v: &[String]| v.iter().any(|t| t.eq_ignore_ascii_case(&i.issue_type));
        if is(&self.ncrs) {
            Kind::Ncr
        } else if is(&self.executions) {
            Kind::Execution
        } else if is(&self.plans) {
            Kind::Plan
        } else if is(&self.tests) {
            Kind::Test
        } else if is(&self.epics) {
            Kind::Epic
        } else if !crate::bugs::bug_types(std::slice::from_ref(&i.issue_type)).is_empty() {
            Kind::Bug
        } else if is(&self.stories) {
            Kind::Story
        } else {
            Kind::Other
        }
    }

    /// Whether the analysis reads issues of this type.
    fn analysed(&self, i: &Issue) -> bool {
        self.stories
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&i.issue_type))
    }

    fn all(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for v in [
            &self.stories,
            &self.ncrs,
            &self.tests,
            &self.executions,
            &self.plans,
            &self.epics,
            &self.bugs,
        ] {
            for t in v {
                if !out.contains(t) {
                    out.push(t.clone());
                }
            }
        }
        out
    }
}

/// What the app knows about a project, to say what comes next.
#[derive(Default)]
pub struct Known {
    /// When the last analysis ended
    pub analysed_at: Option<Timestamp>,
    /// story -> (linked tests, tests that may need an update)
    pub stories: HashMap<String, (usize, usize)>,
    /// story -> test drafts to review
    pub drafts: HashMap<String, usize>,
    /// NCRs marked as verified
    pub verified: HashSet<String>,
    /// Severities that count as critical (empty: the usual words)
    pub critical: Vec<String>,
}

/// Whose news, and since when.
pub struct View<'a> {
    pub me: Option<&'a JiraUser>,
    pub since: Timestamp,
    /// Your own changes too
    pub own: bool,
}

impl View<'_> {
    fn is_me(&self, name: &str, id: &str) -> bool {
        self.me.is_some_and(|m| {
            if id.is_empty() || m.id.is_empty() {
                !name.is_empty() && m.name == name
            } else {
                m.id == id
            }
        })
    }
    fn wanted(&self, name: &str, id: &str) -> bool {
        self.own || !self.is_me(name, id)
    }
}

fn clip(t: &str) -> String {
    crate::analyzer::clip(t.trim(), TEXT)
}

fn is_text(field: &str) -> bool {
    matches!(field, "summary" | "description" | "acceptance criteria")
}

/// Statuses that mean "done" in this project, by the issues that are done, and the usual names.
pub fn done_statuses(all: &[IssueNews], kinds: &Kinds) -> HashSet<String> {
    let mut out: HashSet<String> = [
        "done",
        "closed",
        "resolved",
        "kapandı",
        "kapatıldı",
        "çözüldü",
        "tamamlandı",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for n in all.iter().filter(|n| kinds.closing(&n.issue).is_none()) {
        let s = n.issue.status.to_lowercase();
        if n.issue.done {
            out.insert(s);
        } else {
            out.remove(&s);
        }
    }
    out
}

/// One thing to do about an issue. `level`: 3 now, 2 to do, 1 when there is time.
struct Act {
    act: &'static str,
    level: u8,
    why: String,
}

/// What happened to an issue, in a few flags.
#[derive(Default)]
struct Seen {
    created: bool,
    text: bool,
    closed: bool,
    reopened: bool,
    moved: bool,
    to_me: bool,
    severity: bool,
    release: Option<(String, String)>,
    comment: bool,
    mention: bool,
    /// The last change of its text (or when it was created)
    text_at: Option<Timestamp>,
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn actions(n: &IssueNews, kind: Kind, analysed: bool, s: &Seen, k: &Known, mine: bool) -> Vec<Act> {
    let i = &n.issue;
    let mut out: Vec<Act> = vec![];
    let mut add = |act, level, why: String| out.push(Act { act, level, why });
    if s.mention {
        add("open", 3, "You are mentioned in a comment".into());
    }
    let critical = crate::notices::is_critical(i, &k.critical);
    match kind {
        Kind::Ncr | Kind::Bug if s.reopened => {
            let act = if kind == Kind::Ncr { "ncrs" } else { "open" };
            add(act, 3, "Reopened: the fix did not hold".into());
        }
        Kind::Ncr if s.closed && !k.verified.contains(&i.key) => {
            add("verify", 2, "Closed: check that the fix holds".into());
        }
        Kind::Ncr if (s.created || s.severity) && !i.done => {
            let (level, why) = match (critical, s.created) {
                (true, true) => (3, "New critical NCR"),
                (true, false) => (3, "Now critical"),
                (false, true) => (2, "New NCR"),
                _ => (1, "Its severity or priority changed"),
            };
            add("ncrs", level, why.into());
        }
        Kind::Bug if s.closed => add("open", 2, "Fixed: test it again".into()),
        Kind::Execution if !i.done && mine && (s.to_me || s.created) => {
            add("run", 3, "Assigned to you: run it".into());
        }
        Kind::Execution if s.closed => add("run", 2, "Finished: look at the results".into()),
        Kind::Execution if s.created && !i.done && i.assignee.is_empty() => {
            add("run", 1, "New: nobody has it yet".into());
        }
        Kind::Epic if (s.created || s.text) && !i.done => {
            add("stories", 1, "Do its stories still cover it?".into());
        }
        _ => {}
    }
    if analysed && kind != Kind::Ncr {
        let (tests, stale) = k.stories.get(&i.key).copied().unwrap_or_default();
        let drafts = k.drafts.get(&i.key).copied().unwrap_or_default();
        let known = k.stories.contains_key(&i.key);
        // what the last analysis did not see yet
        let newer = s
            .text_at
            .is_some_and(|t| k.analysed_at.is_none_or(|a| t > a));
        let touched = s.created || s.text || s.moved || s.reopened;
        if !i.done && (s.created || s.text) && (newer || !known) {
            let why = if !known {
                "New: not analysed yet".to_string()
            } else if tests > 0 {
                let t = count(tests, "test", "tests");
                format!("Its text changed: {t} may need an update")
            } else {
                "Its text changed since the last analysis".into()
            };
            add("analyse", 2, why);
        } else if touched && stale > 0 {
            let t = count(stale, "test", "tests");
            add("stale", 2, format!("{t} may need an update"));
        } else if touched && drafts > 0 {
            let t = count(drafts, "test draft", "test drafts");
            add("drafts", 2, format!("{t} to review"));
        } else if known && tests == 0 && s.closed {
            add("report", 2, "Done without a test".into());
        } else if known && tests == 0 && touched && !i.done {
            add("report", 1, "No test yet".into());
        }
        if let Some((from, to)) = s.release.as_ref().filter(|(_, to)| !to.is_empty()) {
            let why = if from.is_empty() {
                format!("Now in release {to}")
            } else {
                format!("Moved from release {from} to {to}")
            };
            add("release", 1, why);
        }
    }
    if s.to_me && kind != Kind::Execution && !i.done {
        add("open", 2, "Assigned to you".into());
    }
    if s.comment && !s.mention && mine {
        add("open", 2, "Comment on your issue".into());
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.level));
    let mut seen = HashSet::new();
    out.retain(|a| seen.insert(a.act));
    out
}

/// The news about one issue. None: nothing new in this view.
pub fn item(
    n: &IssueNews,
    kinds: &Kinds,
    k: &Known,
    v: &View,
    done: &HashSet<String>,
) -> Option<Value> {
    let i = &n.issue;
    let kind = kinds.of(i);
    let new = |at: &str| time(at).filter(|t| *t > v.since);
    let mine = v.is_me(&i.assignee, &i.assignee_id);
    let mut s = Seen::default();
    // (time, who, event)
    let mut events: Vec<(Timestamp, String, Value)> = vec![];
    if let Some(t) = new(&i.created).filter(|_| v.wanted(&n.creator, &n.creator_id)) {
        s.created = true;
        s.text_at = Some(t);
        s.to_me = mine;
        events.push((t, n.creator.clone(), json!({"what": "created"})));
    }
    // changes of one field are one change: from its first value to its last one
    let mut edits: Vec<(Timestamp, &crate::models::FieldEdit)> = n
        .edits
        .iter()
        .filter(|e| !NOISE.contains(&e.field.as_str()) && v.wanted(&e.by, &e.by_id))
        .filter_map(|e| Some((new(&e.at)?, e)))
        .collect();
    edits.sort_by_key(|(t, _)| *t);
    // versions, labels and components are listed one by one in the history
    let several = |f: &str| matches!(f, "fix version" | "version" | "component" | "link" | "test");
    let mut fields: Vec<&str> = vec![];
    for (_, e) in &edits {
        if !fields.contains(&e.field.as_str()) {
            fields.push(&e.field);
        }
    }
    for f in fields {
        let of: Vec<_> = edits.iter().filter(|(_, e)| e.field == f).collect();
        let (first, (at, last)) = (of[0].1, of[of.len() - 1]);
        let (from, to) = if several(f) {
            let join = |pick: fn(&crate::models::FieldEdit) -> &str,
                        not: fn(&crate::models::FieldEdit) -> &str| {
                let gone: HashSet<&str> = of.iter().map(|(_, e)| not(e)).collect();
                let v: Vec<&str> = of
                    .iter()
                    .map(|(_, e)| pick(e))
                    .filter(|x| !x.is_empty() && !gone.contains(x))
                    .collect();
                v.join(", ")
            };
            (join(|e| &e.from, |e| &e.to), join(|e| &e.to, |e| &e.from))
        } else {
            (first.from.clone(), last.to.clone())
        };
        if from.trim() == to.trim() {
            continue;
        }
        let was_done = |x: &str| match kinds.closing(i) {
            Some(l) => l.iter().any(|s| s.to_lowercase() == x.to_lowercase()),
            None => done.contains(&x.to_lowercase()),
        };
        match f {
            "status" => {
                s.moved = true;
                s.closed = i.done && !was_done(&from);
                s.reopened = !i.done && of.iter().any(|(_, e)| was_done(&e.from));
            }
            "assignee" => s.to_me = mine && !v.is_me(&last.by, &last.by_id),
            "severity" | "priority" => s.severity = true,
            "fix version" => s.release = Some((from.clone(), to.clone())),
            f if is_text(f) => {
                s.text = true;
                s.text_at = s.text_at.max(Some(*at));
            }
            _ => {}
        }
        let mut e = json!({"what": "field", "field": f});
        if matches!(f, "description" | "acceptance criteria") {
            let (added, removed) = crate::stale::line_diff(&from, &to);
            let short = |v: Vec<String>| v.iter().take(6).map(|l| clip(l)).collect::<Vec<_>>();
            e["added"] = json!(short(added));
            e["removed"] = json!(short(removed));
        } else {
            e["from"] = json!(clip(&from));
            e["to"] = json!(clip(&to));
        }
        events.push((*at, last.by.clone(), e));
    }
    // the resolution says the same as the status
    if s.moved {
        events.retain(|(_, _, e)| e["field"] != "resolution");
    }
    for c in &n.comments {
        let Some(t) = new(&c.at).filter(|_| v.wanted(&c.by, &c.by_id)) else {
            continue;
        };
        s.comment = true;
        if let Some(m) = v.me.filter(|m| !m.id.is_empty()) {
            s.mention |= c.text.contains(&format!("[~{}]", m.id))
                || c.text.contains(&format!("[~accountid:{}]", m.id));
        }
        events.push((
            t,
            c.by.clone(),
            json!({"what": "comment", "text": clip(&c.text)}),
        ));
    }
    events.sort_by_key(|e| std::cmp::Reverse(e.0));
    let (last, by) = events.first().map(|(t, by, _)| (*t, by.clone()))?;
    let acts = actions(n, kind, kinds.analysed(i), &s, k, mine);
    let more = events.len().saturating_sub(EVENTS);
    let events: Vec<Value> = events
        .into_iter()
        .take(EVENTS)
        .map(|(t, by, mut e)| {
            e["at"] = json!(crate::dates::seconds(t));
            e["by"] = json!(by);
            e
        })
        .collect();
    Some(json!({
        "key": i.key, "kind": kind.name(), "type": i.issue_type, "summary": i.summary,
        "status": i.status, "done": i.done, "priority": i.priority, "severity": i.severity,
        "assignee": i.assignee, "mine": mine, "created": s.created,
        // the exact time: marking it as done hides everything up to here
        "at": last.to_string(), "by": by, "events": events, "more": more,
        "acts": acts.iter().map(|a| json!({"act": a.act, "level": a.level, "why": a.why})).collect::<Vec<_>>(),
        "level": acts.first().map_or(0, |a| a.level),
        "fix_versions": i.fix_versions,
    }))
}

/// An open issue of yours.
fn my_issue(i: &Issue, kind: Kind, today: Day) -> Value {
    let due = [&i.end_date, &i.due_date]
        .into_iter()
        .find(|d| !d.is_empty());
    let days = due.and_then(|d| crate::lead::days_until(d, today));
    json!({
        "key": i.key, "kind": kind.name(), "type": i.issue_type, "summary": i.summary,
        "status": i.status, "priority": i.priority, "severity": i.severity,
        "due": due, "days": days, "updated": i.updated,
    })
}

/// What was marked as done.
pub fn done_marks(store: &Store) -> Result<HashMap<String, String>> {
    let v = store.get_setting(DONE_KEY)?.unwrap_or_default();
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// Mark issues as done up to a time, or take the mark back (an empty time).
pub fn mark_done(store: &Store, marks: &BTreeMap<String, String>, now: Timestamp) -> Result<()> {
    store.change_setting(DONE_KEY, |old| {
        let mut all: Map<String, Value> = match old {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        for (key, at) in marks {
            if at.is_empty() {
                all.remove(key);
            } else {
                all.insert(key.clone(), json!(at));
            }
        }
        // older ones are out of every view
        let old = now - SignedDuration::from_hours(24 * (MAX_DAYS + 5));
        all.retain(|_, at| at.as_str().and_then(time).is_some_and(|t| t > old));
        Ok(Value::Object(all))
    })?;
    Ok(())
}

impl Analyzer {
    /// The issue types of the project by what they are to a tester.
    async fn kinds_for(&self, project: &str) -> Kinds {
        let known = self.issue_type_names(project).await;
        let (stories, (ncrs, _), (plans, executions)) = tokio::join!(
            self.requirement_types_for(project),
            self.ncr_types_for(project),
            self.plan_types_for(project)
        );
        let test = vec![self.s.test_issue_type.clone()];
        let epic = |t: &&String| {
            let t = t.to_lowercase();
            t.contains("epic") || t.contains("epik")
        };
        Kinds {
            tests: if known.is_empty() {
                test
            } else {
                match_types(&test, &known)
            },
            epics: known.iter().filter(epic).cloned().collect(),
            // bugs are news even where the analysis leaves them out
            bugs: crate::bugs::bug_types(&known),
            stories,
            ncrs,
            plans,
            executions,
            closing: self.s.reading.closing().map(<[String]>::to_vec),
        }
    }

    /// What the app already knows about the project.
    fn known_for(&self, project: &str) -> Result<Known> {
        let mut k = Known {
            critical: self.s.critical_severities.clone(),
            verified: self.store.ncr_marks(project)?.into_keys().collect(),
            ..Default::default()
        };
        for d in self.store.list_drafts(project, Some("draft"))? {
            *k.drafts.entry(d.covers).or_default() += 1;
        }
        let Some(r) = self.store.latest_report(project)? else {
            return Ok(k);
        };
        k.analysed_at = r["generated_at"].as_str().and_then(time);
        let len = |v: &Value| {
            v.as_array()
                .map_or(v.as_u64().unwrap_or(0) as usize, Vec::len)
        };
        for row in r["requirements"].as_array().into_iter().flatten() {
            if let Some(key) = row["key"].as_str() {
                let n = (len(&row["linked_tests"]), len(&row["tests_to_review"]));
                k.stories.insert(key.to_string(), n);
            }
        }
        Ok(k)
    }

    /// The news of a project: issues others added or changed in the last `days`, without those
    /// marked as done since. The most important first, then the newest.
    pub async fn project_news(
        &self,
        project: &str,
        days: i64,
        own: bool,
        me: Option<&JiraUser>,
        marks: &HashMap<String, String>,
        now: Timestamp,
    ) -> Result<Vec<Value>> {
        let kinds = self.kinds_for(project).await;
        let types = kinds.all();
        // of other types only what is yours
        let which = if types.is_empty() {
            String::new()
        } else {
            let types = jql_list(&types);
            format!(" AND (issuetype in ({types}) OR assignee = currentUser())")
        };
        let jql =
            format!("project = \"{project}\" AND updated >= -{days}d{which} ORDER BY updated DESC");
        let found = self.jira.news(&jql, LIMIT).await?;
        let known = self.known_for(project)?;
        let done = done_statuses(&found, &kinds);
        let from = now - SignedDuration::from_hours(24 * days);
        let mut out = vec![];
        for n in &found {
            // what the app made itself (tests, bugs, stories) is no news, whoever asked for it
            let mark = marks.get(&n.issue.key).and_then(|m| time(m));
            let v = View {
                me,
                since: mark.map_or(from, |m| m.max(from)),
                own,
            };
            if let Some(mut x) = item(n, &kinds, &known, &v, &done) {
                x["project"] = json!(project);
                let alone = x["events"].as_array().is_some_and(|e| e.len() == 1);
                if x["created"] == true && alone && self.store.created_by_app(&n.issue.key)? {
                    continue;
                }
                out.push(x);
            }
        }
        sort(&mut out);
        Ok(out)
    }

    /// Your open issues in these projects, the first due first.
    pub async fn my_open_issues(&self, projects: &[String], today: Day) -> Result<Vec<Value>> {
        let mut types = vec![];
        if self.s.reading.minds_issues() {
            for p in projects {
                let kinds = self.kinds_for(p).await;
                types.extend(kinds.ncrs.into_iter().chain(kinds.bugs));
            }
            types.sort();
            types.dedup();
        }
        let open = self.s.reading.not_done(&types);
        let jql = format!(
            "project in ({}) AND assignee = currentUser() AND {open} ORDER BY updated DESC",
            jql_list(projects)
        );
        // closed ones can be among them, and are left out here
        let most = if types.is_empty() { MINE } else { 10 * MINE };
        let mut found = self.jira.search(&jql, most).await?;
        found.retain(|i| !i.done);
        found.truncate(MINE);
        let mut out = vec![];
        for p in projects {
            let here = |i: &&Issue| i.key.rsplit_once('-').is_some_and(|(x, _)| x == p);
            let of: Vec<&Issue> = found.iter().filter(here).collect();
            if of.is_empty() {
                continue;
            }
            let kinds = self.kinds_for(p).await;
            out.extend(of.iter().map(|i| {
                let mut v = my_issue(i, kinds.of(i), today);
                v["project"] = json!(p);
                v
            }));
        }
        out.sort_by_key(|v| v["days"].as_i64().unwrap_or(i64::MAX));
        Ok(out)
    }
}

/// The most important first, then the newest.
pub fn sort(items: &mut [Value]) {
    let at = |v: &Value| v["at"].as_str().and_then(time);
    items.sort_by_key(|v| {
        (
            std::cmp::Reverse(v["level"].as_u64()),
            std::cmp::Reverse(at(v)),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{FieldEdit, IssueComment};

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }
    fn me() -> JiraUser {
        JiraUser {
            id: "me".into(),
            name: "Me Myself".into(),
            email: String::new(),
        }
    }
    fn kinds() -> Kinds {
        let v = |x: &str| vec![x.to_string()];
        Kinds {
            stories: vec!["Story".into(), "Bug".into()],
            ncrs: v("NCR"),
            tests: v("Test"),
            executions: v("Test Execution"),
            plans: v("Test Plan"),
            epics: v("Epic"),
            bugs: v("Bug"),
            closing: None,
        }
    }
    fn news(kind: &str, edits: Vec<FieldEdit>) -> IssueNews {
        IssueNews {
            issue: Issue {
                key: "P-1".into(),
                issue_type: kind.into(),
                created: "2026-11-01T10:00:00.000+0300".into(),
                ..Default::default()
            },
            creator: "Ali".into(),
            creator_id: "ali".into(),
            edits,
            comments: vec![],
        }
    }
    fn edit(when: &str, by: &str, field: &str, from: &str, to: &str) -> FieldEdit {
        FieldEdit {
            at: when.into(),
            by: by.to_uppercase(),
            by_id: by.into(),
            field: field.into(),
            from: from.into(),
            to: to.into(),
            to_id: String::new(),
        }
    }
    const T1: &str = "2026-12-20T10:00:00.000+0300";
    const T2: &str = "2026-12-21T10:00:00.000+0300";

    fn see(n: &IssueNews, k: &Known, own: bool) -> Option<Value> {
        let me = me();
        let v = View {
            me: Some(&me),
            since: at("2026-12-15T00:00:00Z"),
            own,
        };
        item(
            n,
            &kinds(),
            k,
            &v,
            &done_statuses(std::slice::from_ref(n), &kinds()),
        )
    }
    fn acts(v: &Value) -> Vec<String> {
        let a = v["acts"].as_array().unwrap();
        a.iter()
            .map(|a| {
                format!(
                    "{}: {}",
                    a["act"].as_str().unwrap(),
                    a["why"].as_str().unwrap()
                )
            })
            .collect()
    }

    #[test]
    fn only_what_others_did_lately_is_news() {
        let k = Known::default();
        assert!(see(&news("Story", vec![]), &k, false).is_none(), "old");
        let old = edit("2026-12-01T10:00:00.000+0300", "ali", "summary", "a", "b");
        assert!(see(&news("Story", vec![old]), &k, false).is_none());
        let mine = news("Story", vec![edit(T1, "me", "summary", "a", "b")]);
        assert!(see(&mine, &k, false).is_none(), "my own change");
        assert!(see(&mine, &k, true).is_some(), "unless I want to see them");
        // moving cards around on the board is no news; neither is a value that came back
        let noise = vec![
            edit(T1, "ali", "rank", "", "Ranked higher"),
            edit(T1, "ali", "status", "To Do", "In Progress"),
            edit(T2, "ali", "status", "In Progress", "To Do"),
        ];
        assert!(see(&news("Story", noise), &k, false).is_none());
    }

    #[test]
    fn changes_of_one_field_are_one_change() {
        let n = news(
            "Test",
            vec![
                edit(T2, "ali", "status", "In Progress", "In Review"),
                edit(T1, "eda", "status", "To Do", "In Progress"),
                edit(T1, "ali", "fix version", "", "2.4"),
                edit(T2, "ali", "fix version", "2.4", ""),
                edit(T2, "ali", "fix version", "", "2.5"),
                edit(T2, "ali", "description", "one\ntwo", "one\nthree"),
            ],
        );
        let v = see(&n, &Known::default(), false).unwrap();
        let e = v["events"].as_array().unwrap();
        assert_eq!(e.len(), 3);
        let of = |f: &str| e.iter().find(|e| e["field"] == f).unwrap();
        assert_eq!(of("status")["from"], "To Do");
        assert_eq!(of("status")["to"], "In Review");
        assert_eq!(of("fix version")["to"], "2.5");
        assert_eq!(of("description")["added"], json!(["three"]));
        assert_eq!(v["by"], "ALI");
        assert_eq!(v["at"], "2026-12-21T07:00:00Z");
        assert!(acts(&v).is_empty());
    }

    #[test]
    fn a_story_goes_from_analysis_to_its_drafts() {
        let mut n = news("Story", vec![edit(T1, "ali", "description", "a", "b")]);
        let mut k = Known::default();
        assert_eq!(
            acts(&see(&n, &k, false).unwrap()),
            ["analyse: New: not analysed yet"]
        );
        k.stories.insert("P-1".into(), (2, 1));
        k.analysed_at = Some(at("2026-12-19T00:00:00Z"));
        let text = "analyse: Its text changed: 2 tests may need an update";
        assert_eq!(acts(&see(&n, &k, false).unwrap()), [text]);
        // analysed since: what the analysis found
        k.analysed_at = Some(at("2026-12-21T00:00:00Z"));
        assert_eq!(
            acts(&see(&n, &k, false).unwrap()),
            ["stale: 1 test may need an update"]
        );
        k.stories.insert("P-1".into(), (0, 0));
        assert_eq!(acts(&see(&n, &k, false).unwrap()), ["report: No test yet"]);
        k.drafts.insert("P-1".into(), 3);
        assert_eq!(
            acts(&see(&n, &k, false).unwrap()),
            ["drafts: 3 test drafts to review"]
        );
        // a comment alone does not bring the drafts up again
        n.edits.clear();
        n.comments.push(IssueComment {
            at: T1.into(),
            by: "Ali".into(),
            by_id: "ali".into(),
            text: "fine".into(),
        });
        assert!(acts(&see(&n, &k, false).unwrap()).is_empty());
        // closed without a test
        k.drafts.clear();
        n.issue.done = true;
        n.issue.status = "Done".into();
        n.edits.push(edit(T1, "ali", "status", "To Do", "Done"));
        assert_eq!(
            acts(&see(&n, &k, false).unwrap()),
            ["report: Done without a test"]
        );
    }

    #[test]
    fn ncrs_are_opened_fixed_and_opened_again() {
        let k = Known::default();
        let mut n = news("NCR", vec![]);
        n.issue.created = T1.into();
        n.issue.severity = "3".into();
        let v = see(&n, &k, false).unwrap();
        assert_eq!(
            (acts(&v), &v["level"]),
            (vec!["ncrs: New NCR".to_string()], &json!(2))
        );
        n.issue.severity = "1".into();
        let v = see(&n, &k, false).unwrap();
        assert_eq!(acts(&v), ["ncrs: New critical NCR"]);
        assert_eq!(v["level"], 3);
        n.issue.created = "2026-11-01T10:00:00.000+0300".into();
        n.issue.status = "Verified".into();
        n.issue.done = true;
        n.edits = vec![edit(T1, "ali", "status", "Open", "Verified")];
        let fixed = "verify: Closed: check that the fix holds";
        assert_eq!(acts(&see(&n, &k, false).unwrap()), [fixed]);
        let k2 = Known {
            verified: ["P-1".to_string()].into(),
            ..Default::default()
        };
        assert!(acts(&see(&n, &k2, false).unwrap()).is_empty());
        n.issue.done = false;
        n.issue.status = "Open".into();
        n.edits = vec![edit(T1, "ali", "status", "Closed", "Open")];
        let v = see(&n, &k, false).unwrap();
        assert_eq!(acts(&v), ["ncrs: Reopened: the fix did not hold"]);
        // with a status of their own for closed NCRs, "Closed" does not mean it
        let chosen = Kinds {
            closing: Some(vec!["Verified".into()]),
            ..kinds()
        };
        let done = done_statuses(&[], &chosen);
        let me = me();
        let view = View {
            me: Some(&me),
            since: at("2026-12-01T00:00:00Z"),
            own: false,
        };
        let v = item(&n, &chosen, &k, &view, &done).unwrap();
        assert!(acts(&v).is_empty(), "{v}");
        n.edits = vec![edit(T1, "ali", "status", "verified", "Open")];
        let v = item(&n, &chosen, &k, &view, &done).unwrap();
        assert_eq!(acts(&v), ["ncrs: Reopened: the fix did not hold"]);
    }

    #[test]
    fn what_is_for_me_comes_first() {
        let mut n = news(
            "Test Execution",
            vec![edit(T1, "ali", "assignee", "", "Me Myself")],
        );
        n.issue.assignee = "Me Myself".into();
        n.issue.assignee_id = "me".into();
        let v = see(&n, &Known::default(), false).unwrap();
        assert_eq!(acts(&v), ["run: Assigned to you: run it"]);
        assert_eq!(v["mine"], true);
        let comment = |text: &str| IssueComment {
            at: T2.into(),
            by: "Ali".into(),
            by_id: "ali".into(),
            text: text.into(),
        };
        let mut n = news("Story", vec![]);
        n.comments = vec![comment("[~me] can you look?")];
        let v = see(&n, &Known::default(), false).unwrap();
        assert_eq!(acts(&v), ["open: You are mentioned in a comment"]);
        n.comments = vec![comment("[~mehmet] can you look?")];
        assert!(acts(&see(&n, &Known::default(), false).unwrap()).is_empty());
    }

    #[test]
    fn done_stays_done_until_the_next_change() {
        let store = Store::open(":memory:").unwrap();
        let now = at("2026-12-22T00:00:00Z");
        let mark = |k: &str, t: &str| BTreeMap::from([(k.to_string(), t.to_string())]);
        mark_done(&store, &mark("P-1", "2026-12-21T07:00:00Z"), now).unwrap();
        mark_done(&store, &mark("P-2", "2026-10-01T07:00:00Z"), now).unwrap();
        let all = done_marks(&store).unwrap();
        assert_eq!(all.len(), 1, "marks out of every view are forgotten");
        mark_done(&store, &mark("P-1", ""), now).unwrap();
        assert!(done_marks(&store).unwrap().is_empty());
    }
}
