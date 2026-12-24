//! How the statuses and versions of Jira are read, where they do not say what the team means:
//! when an NCR or bug is closed, when a release is over, which version is the newer one, and
//! which issues were cancelled.
//!
//! The rules are applied where data of Jira enters the app ([`crate::jira_cache::Cached`]): all
//! pages follow them. Without a choice everything is read as Jira says it. Nothing is changed in
//! Jira.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::models::{Issue, Version};
use crate::portfolio::near::plain;
use crate::store::Store;
use crate::types::{detect_ncr_types, jql_list, match_types};

/// A release this many days late was probably released, without Jira saying so.
const FORGOTTEN_DAYS: i64 = 60;

/// When an NCR or bug is closed: as Jira says ("" or "jira"), or in one of these statuses
/// ("status").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Closed {
    pub by: String,
    pub statuses: Vec<String>,
}

/// When a release is over: by the mark in Jira ("" or "jira") or once its date has passed
/// ("date"), and what the user said of single versions, by project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Over {
    pub by: String,
    pub single: BTreeMap<String, BTreeMap<String, bool>>,
}

/// Which version is the newer one: by release date, else by their order in Jira ("" or "jira"),
/// by the number in their names ("number"), or in the user's own order, by project, the oldest
/// first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Order {
    pub by: String,
    pub own: BTreeMap<String, Vec<String>>,
}

/// Which issues were cancelled: by the usual words ("" or "words"), or those with one of these
/// statuses or resolutions ("select").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cancelled {
    pub by: String,
    pub statuses: Vec<String>,
    pub resolutions: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub closed: Closed,
    pub released: Over,
    pub order: Order,
    pub cancelled: Cancelled,
}

fn has(list: &[String], x: &str) -> bool {
    let x = plain(x.trim());
    !x.is_empty() && list.iter().any(|l| plain(l.trim()) == x)
}

/// Without empty and repeated names.
fn names(l: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let of = l.iter().map(|n| n.trim().to_string());
    of.filter(|n| !n.is_empty() && seen.insert(plain(n)))
        .collect()
}

/// NCRs and bugs: the types of the settings, and those named like one.
pub fn is_problem(issue_type: &str, ncr_types: &[String]) -> bool {
    let of = [issue_type.to_string()];
    crate::bugs::is_bug_name(issue_type)
        || !match_types(&of, ncr_types).is_empty()
        || !detect_ncr_types(&of).is_empty()
}

impl Reading {
    pub fn clean(&self) -> Result<Reading> {
        let one_of = |by: &str, all: [&str; 3], what: &str| match all.contains(&by) {
            true => Ok(by.to_string()),
            false => bail!("unknown way to tell {what}: {by}"),
        };
        let out = Reading {
            closed: Closed {
                by: one_of(&self.closed.by, ["", "jira", "status"], "what is closed")?,
                statuses: match self.closed.by == "status" {
                    true => names(&self.closed.statuses),
                    false => vec![],
                },
            },
            released: Over {
                by: one_of(&self.released.by, ["", "jira", "date"], "what is released")?,
                single: {
                    let of = self.released.single.iter();
                    of.filter(|(_, v)| !v.is_empty())
                        .map(|(p, v)| (p.clone(), v.clone()))
                        .collect()
                },
            },
            order: Order {
                by: one_of(&self.order.by, ["", "jira", "number"], "the newer version")?,
                own: {
                    let of = self.order.own.iter().map(|(p, v)| (p.clone(), names(v)));
                    of.filter(|(_, v)| !v.is_empty()).collect()
                },
            },
            cancelled: Cancelled {
                by: one_of(
                    &self.cancelled.by,
                    ["", "words", "select"],
                    "what was cancelled",
                )?,
                ..match self.cancelled.by == "select" {
                    true => Cancelled {
                        by: String::new(),
                        statuses: names(&self.cancelled.statuses),
                        resolutions: names(&self.cancelled.resolutions),
                    },
                    false => Cancelled::default(),
                }
            },
        };
        if out.closed.by == "status" && out.closed.statuses.is_empty() {
            bail!("select at least one status in which NCRs and bugs are closed");
        }
        Ok(out)
    }

    fn closes_by_status(&self) -> bool {
        self.closed.by == "status"
    }

    /// Whether issues are read otherwise than Jira says.
    pub fn minds_issues(&self) -> bool {
        self.closes_by_status() || self.cancelled.by == "select"
    }

    /// The statuses in which NCRs and bugs are closed, where they were chosen.
    pub fn closing(&self) -> Option<&[String]> {
        self.closes_by_status().then_some(&self.closed.statuses[..])
    }

    /// Whether an NCR or bug is closed. `done`: what Jira says. A cancelled one is not open.
    fn is_closed(&self, status: &str, resolution: &str, done: bool) -> bool {
        let closed = match self.closing() {
            Some(l) => has(l, status),
            None => done,
        };
        closed || self.cancelled.by == "select" && self.is_cancelled(status, resolution, done, true)
    }

    fn is_cancelled(&self, status: &str, resolution: &str, done: bool, problem: bool) -> bool {
        if self.cancelled.by == "select" {
            // an issue that was opened again can still have its last resolution
            return has(&self.cancelled.statuses, status)
                || done && has(&self.cancelled.resolutions, resolution);
        }
        sounds_cancelled(status, resolution, done, problem)
    }

    /// Whether an issue was closed without being done: nothing that a product can do or a project
    /// needs, and no problem.
    pub fn cancelled(&self, i: &Issue, problem: bool) -> bool {
        let done = i.done || i.done_in_jira.unwrap_or(false);
        self.is_cancelled(&i.status, &i.resolution, done, problem)
    }

    /// Read an issue by the rules. Stories stay as Jira says: when they are finished is chosen by
    /// product (`portfolio::ready`).
    pub fn issue(&self, i: &mut Issue, ncr_types: &[String]) {
        let done = i.done_in_jira.unwrap_or(i.done);
        i.done = match is_problem(&i.issue_type, ncr_types) {
            true => self.is_closed(&i.status, &i.resolution, done),
            false => done,
        };
        i.done_in_jira = (i.done != done).then_some(done);
    }

    /// The part of a search that leaves out what is done. Issues of the types `problems` are found
    /// too where Jira does not know which of them are closed; they are told apart once read.
    pub fn not_done(&self, problems: &[String]) -> String {
        const OPEN: &str = "statusCategory != Done";
        match self.closes_by_status() && !problems.is_empty() {
            true => format!("({OPEN} OR issuetype in ({}))", jql_list(problems)),
            false => OPEN.to_string(),
        }
    }

    /// Read the versions of a project by the rules, on this day (YYYY-MM-DD).
    pub fn versions(&self, project: &str, all: &mut [Version], today: &str) {
        let single = self.released.single.get(project);
        for v in all.iter_mut() {
            let mark = v.marked.unwrap_or(v.released);
            let usual = match self.released.by == "date" && !v.release_date.is_empty() {
                true => v.release_date.as_str() < today,
                false => mark,
            };
            let said = single.and_then(|s| s.get(&v.name)).copied();
            v.released = said.unwrap_or(usual);
            v.marked = (v.released != mark).then_some(mark);
            v.place = None;
        }
        if let Some(own) = self.order.own.get(project) {
            // versions that came after the order was made are the newest
            let place = |n: &str| own.iter().position(|o| o == n);
            for (at, v) in all.iter_mut().enumerate() {
                v.place = Some(place(&v.name).unwrap_or(own.len() + at));
            }
        } else if self.order.by == "number" {
            let of: Vec<Option<Number>> = all.iter().map(|v| number(&v.name)).collect();
            let sorted: BTreeSet<&Number> = of.iter().flatten().collect();
            let sorted: Vec<&Number> = sorted.into_iter().collect();
            for (v, n) in all.iter_mut().zip(&of) {
                v.place = n.as_ref().and_then(|n| sorted.binary_search(&n).ok());
            }
        }
    }
}

/// `v` came after `used`: in the order that was chosen, else by release date where both have one,
/// else by their order in Jira.
pub fn is_later(versions: &[Version], used: &str, v: &str) -> bool {
    let at = |n: &str| versions.iter().position(|x| x.name == n);
    let (Some(a), Some(b)) = (at(used), at(v)) else {
        return false;
    };
    let (x, y) = (&versions[a], &versions[b]);
    if let (Some(p), Some(q)) = (x.place, y.place) {
        if p != q {
            return q > p;
        }
    }
    let (p, q) = (&x.release_date, &y.release_date);
    if !p.is_empty() && !q.is_empty() && p != q {
        return q > p;
    }
    b > a
}

/// The names of the versions, the oldest first.
pub fn in_order(versions: &[Version]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in versions {
        let at = out.iter().position(|o| is_later(versions, &v.name, o));
        out.insert(at.unwrap_or(out.len()), v.name.clone());
    }
    out
}

/// The number in the name of a version: its parts, what comes before the final one (alpha, beta,
/// release candidate; 3: final), and the number of that.
type Number = (Vec<u64>, u8, Vec<u64>);

/// "SHOP 2.10" is 2.10, "v2.4-rc1" comes before "2.4", and "2.4.0" is "2.4".
fn number(name: &str) -> Option<Number> {
    let name = name.to_lowercase();
    let from = name.find(|c: char| c.is_ascii_digit())?;
    let rest = &name[from..];
    let words = rest.split(|c: char| !c.is_alphabetic());
    let before = |w: &str| match w {
        "alpha" | "dev" | "snapshot" | "preview" | "pre" => Some(0),
        "beta" => Some(1),
        "rc" | "cr" => Some(2),
        _ => None,
    };
    let word = words.into_iter().find_map(|w| before(w).map(|r| (w, r)));
    let digits = |t: &str| -> Vec<u64> {
        t.split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .map(|p| p.parse().unwrap_or(u64::MAX))
            .collect()
    };
    let (main, stage, of) = match word.and_then(|(w, r)| Some((rest.find(w)?, r))) {
        Some((at, r)) => (&rest[..at], r, digits(&rest[at..])),
        None => (rest, 3, vec![]),
    };
    let mut main = digits(main);
    while main.len() > 1 && main.last() == Some(&0) {
        main.pop();
    }
    Some((main, stage, of))
}

/// Closed without being done, by the usual words in the status or in how it was closed. A problem
/// that will not be fixed is still one.
fn sounds_cancelled(status: &str, resolution: &str, done: bool, problem: bool) -> bool {
    const CANCELLED: [&str; 3] = ["cancelled", "canceled", "iptal"];
    const DROPPED: [&str; 18] = [
        "reject",
        "declined",
        "withdrawn",
        "obsolete",
        "duplicate",
        "invalid",
        "abandoned",
        "discarded",
        "not a bug",
        "not an issue",
        "not a defect",
        "cannot reproduce",
        "not required",
        "out of scope",
        "reddedildi",
        "gecersiz",
        "mukerrer",
        "vazgecildi",
    ];
    let word = |t: &str| {
        let t = plain(t).replace(['\'', '’'], "");
        t.replace('ç', "c").replace('ü', "u")
    };
    let (status, closed) = (word(status), word(resolution));
    let one_of = |t: &str, words: &[&str]| words.iter().any(|w| t.contains(w));
    if one_of(&status, &CANCELLED) {
        return true;
    }
    let wont = |t: &str| t.starts_with("wont") || t.starts_with("will not");
    let dropped = |t: &str| one_of(t, &CANCELLED) || one_of(t, &DROPPED) || (!problem && wont(t));
    done && (dropped(&status) || dropped(&closed))
}

/// How many issues of a kind ("story", "ncr", "bug") have a status and resolution.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub kind: String,
    pub status: String,
    pub resolution: String,
    /// For Jira it is done
    pub done: bool,
    pub issues: usize,
    /// Of them without the day on which they were closed
    pub undated: usize,
}

/// What a Jira project has of statuses, resolutions and versions, to show what a rule changes
/// without asking Jira again.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tally {
    pub read_at: String,
    pub rows: Vec<Row>,
    pub versions: Vec<Version>,
}

fn tally_key(project: &str) -> String {
    format!("reading_tally:{project}")
}

pub fn tally(store: &Store, project: &str) -> Result<Option<Tally>> {
    let v = store.get_setting(&tally_key(project))?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// What the rules make of a project.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Figures {
    pub open_ncrs: usize,
    pub open_bugs: usize,
    /// Closed NCRs and bugs without a closing date: no trend can show them
    pub undated: usize,
    pub stories: usize,
    pub cancelled: usize,
    /// Releases that are not over, and those of them whose date has passed
    pub ahead: usize,
    pub overdue: usize,
    /// The versions, the oldest first
    pub order: Vec<String>,
}

impl Tally {
    pub fn of(stories: &[Issue], ncrs: &[Issue], bugs: &[Issue], versions: &[Version]) -> Tally {
        let mut rows: BTreeMap<(&str, &str, &str, bool), (usize, usize)> = BTreeMap::new();
        for (kind, l) in [("story", stories), ("ncr", ncrs), ("bug", bugs)] {
            for i in l {
                let done = i.done_in_jira.unwrap_or(i.done);
                let key = (kind, i.status.as_str(), i.resolution.as_str(), done);
                let n = rows.entry(key).or_default();
                n.0 += 1;
                n.1 += usize::from(i.resolved.is_empty());
            }
        }
        let row = |((kind, status, resolution, done), (issues, undated))| Row {
            kind: String::from(kind),
            status: String::from(status),
            resolution: String::from(resolution),
            done,
            issues,
            undated,
        };
        Tally {
            read_at: crate::dates::stamp_exact(),
            rows: rows.into_iter().map(row).collect(),
            versions: versions.to_vec(),
        }
    }

    pub fn save(&self, store: &Store, project: &str) -> Result<()> {
        store.put_setting(&tally_key(project), &json!(self))
    }

    pub fn figures(&self, rules: &Reading, project: &str, today: &str) -> Figures {
        let mut out = Figures::default();
        for r in &self.rows {
            let problem = r.kind != "story";
            if rules.is_cancelled(&r.status, &r.resolution, r.done, problem) {
                out.cancelled += r.issues;
            } else if !problem {
                out.stories += r.issues;
            } else if rules.is_closed(&r.status, &r.resolution, r.done) {
                out.undated += r.undated;
            } else if r.kind == "ncr" {
                out.open_ncrs += r.issues;
            } else {
                out.open_bugs += r.issues;
            }
        }
        let mut versions = self.versions.clone();
        rules.versions(project, &mut versions, today);
        let past = |v: &&Version| !v.release_date.is_empty() && v.release_date.as_str() < today;
        let ahead = versions.iter().filter(|v| !v.released);
        out.ahead = ahead.clone().count();
        out.overdue = ahead.filter(past).count();
        out.order = in_order(&versions);
        out
    }

    /// The statuses, resolutions and versions to choose from.
    fn view(&self) -> Value {
        let versions = self.versions.iter().map(|v| {
            json!({"name": v.name, "day": v.release_date,
                   "released": v.marked.unwrap_or(v.released)})
        });
        json!({"read_at": self.read_at, "rows": self.rows,
               "versions": versions.collect::<Vec<_>>()})
    }
}

/// The figures of these projects with some rules, by project.
fn figures(all: &BTreeMap<String, Tally>, rules: &Reading, today: &str) -> BTreeMap<String, Value> {
    let of = |(p, t): (&String, &Tally)| (p.clone(), json!(t.figures(rules, p, today)));
    all.iter().map(of).collect()
}

/// What would be read differently by a rule, where nobody chose one: NCRs and bugs in a status
/// that sounds finished, and releases long past their date.
pub fn hints(store: &Store, rules: &Reading, projects: &[String]) -> Result<Value> {
    let today = crate::dates::today();
    let (mut finished, mut forgotten) = (vec![], vec![]);
    for p in projects {
        let Some(t) = tally(store, p)? else {
            continue;
        };
        if rules.closed.by.is_empty() {
            let mut of: BTreeMap<&str, usize> = BTreeMap::new();
            let open = t.rows.iter().filter(|r| r.kind != "story" && !r.done);
            for r in open.filter(|r| {
                sounds_finished(&r.status)
                    && !rules.is_cancelled(&r.status, &r.resolution, r.done, true)
            }) {
                *of.entry(&r.status).or_default() += r.issues;
            }
            if !of.is_empty() {
                finished.push(json!({"project": p, "issues": of.values().sum::<usize>(),
                                     "statuses": of.keys().collect::<Vec<_>>()}));
            }
        }
        if rules.released.by.is_empty() {
            let mut versions = t.versions.clone();
            rules.versions(p, &mut versions, &today.to_string());
            let late = |v: &&Version| {
                let left = crate::dates::day(&v.release_date)
                    .map(|d| crate::dates::days_between(d, today));
                !v.released && left.is_some_and(|d| d > FORGOTTEN_DAYS)
            };
            let late: Vec<&String> = versions.iter().filter(late).map(|v| &v.name).collect();
            if !late.is_empty() {
                forgotten.push(json!({"project": p, "versions": late}));
            }
        }
    }
    Ok(json!({"finished": finished, "forgotten": forgotten}))
}

impl Analyzer {
    /// Count the statuses, resolutions and versions of a project in Jira, and keep the figures.
    pub async fn read_tally(&self, project: &str) -> Result<()> {
        let (stories, ncrs, bugs, versions) = tokio::join!(
            self.all_stories(project),
            self.fetch_ncrs_noted(project),
            self.bugs_of(project),
            self.jira.versions(project),
        );
        let what = |w: &str| format!("{w} of {project} could not be read");
        let (ncrs, _) = ncrs.with_context(|| what("NCRs"))?;
        let mut bugs = bugs.with_context(|| what("Bugs"))?;
        let mut stories = stories.with_context(|| what("Stories"))?;
        let versions = versions.with_context(|| what("Versions"))?;
        let is_ncr: HashSet<&str> = ncrs.iter().map(|n| n.key.as_str()).collect();
        bugs.retain(|b| !is_ncr.contains(b.key.as_str()));
        let is_bug: HashSet<&str> = bugs.iter().map(|b| b.key.as_str()).collect();
        stories.retain(|s| {
            let k = s.key.as_str();
            !is_ncr.contains(k) && !is_bug.contains(k) && is_work(&s.issue_type)
        });
        Tally::of(&stories, &ncrs, &bugs, &versions).save(&self.store, project)
    }

    fn tallies(&self, projects: &[String]) -> Result<BTreeMap<String, Tally>> {
        let mut out = BTreeMap::new();
        for p in projects {
            if let Some(t) = tally(&self.store, p)? {
                out.insert(p.clone(), t);
            }
        }
        Ok(out)
    }

    /// The rules, what they can be chosen from in these projects, and the result of today.
    pub fn reading_view(&self, projects: &[String]) -> Result<Value> {
        let all = self.tallies(projects)?;
        let rows = || all.values().flat_map(|t| &t.rows);
        let some = |f: &dyn Fn(&Row) -> Option<&str>| -> BTreeSet<String> {
            rows().filter_map(f).map(String::from).collect()
        };
        // what a choice starts with
        let closed = |r: &Row| r.kind != "story" && (r.done || sounds_finished(&r.status));
        let named = |s: &str, r: &str| sounds_cancelled(s, r, true, false);
        let usual = json!({
            "closed": some(&|r| closed(r).then_some(r.status.as_str())),
            "statuses": some(&|r| named(&r.status, "").then_some(r.status.as_str())),
            "resolutions": some(&|r| named("", &r.resolution).then_some(r.resolution.as_str())),
        });
        let missing: Vec<&String> = projects.iter().filter(|p| !all.contains_key(*p)).collect();
        Ok(json!({
            "rules": self.s.reading,
            "projects": all.iter().map(|(p, t)| (p, t.view())).collect::<BTreeMap<_, _>>(),
            "missing": missing,
            "usual": usual,
            "now": figures(&all, &self.s.reading, &crate::dates::today().to_string()),
        }))
    }

    /// What other rules would give, by project. Nothing is kept.
    pub fn try_reading(&self, rules: &Reading, projects: &[String]) -> Result<Value> {
        let today = crate::dates::today().to_string();
        Ok(json!(figures(
            &self.tallies(projects)?,
            &rules.clean()?,
            &today
        )))
    }
}

/// Stories and requirements; not bugs and epics.
pub fn is_work(issue_type: &str) -> bool {
    !matches!(
        issue_type.to_lowercase().as_str(),
        "bug" | "defect" | "epic"
    )
}

/// Whether the name of a status says that the work is finished, though Jira may not count it so:
/// "Resolved", but not "To be verified".
pub fn sounds_finished(status: &str) -> bool {
    const DONE: [&str; 22] = [
        "resolved",
        "closed",
        "done",
        "verified",
        "completed",
        "finished",
        "released",
        "delivered",
        "deployed",
        "validated",
        "cozuldu",
        "cozumlendi",
        "kapali",
        "kapatildi",
        "kapandi",
        "tamamlandi",
        "bitti",
        "bitirildi",
        "dogrulandi",
        "yayinlandi",
        "yayimlandi",
        "teslim",
    ];
    const NOT_YET: [&str; 14] = [
        "not",
        "to",
        "be",
        "ready",
        "waiting",
        "awaiting",
        "pending",
        "in",
        "for",
        "partially",
        "partly",
        "bekliyor",
        "bekleniyor",
        "edilecek",
    ];
    let name: String = (plain(status).chars())
        .map(|c| match c {
            'ç' => 'c',
            'ğ' => 'g',
            'ö' => 'o',
            'ş' => 's',
            'ü' => 'u',
            c => c,
        })
        .collect();
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| DONE.contains(w)) && !words.iter().any(|w| NOT_YET.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }
    fn issue(kind: &str, status: &str, resolution: &str, done: bool) -> Issue {
        Issue {
            issue_type: kind.into(),
            status: status.into(),
            resolution: resolution.into(),
            done,
            ..Default::default()
        }
    }
    fn version(name: &str, day: &str, released: bool) -> Version {
        Version {
            name: name.into(),
            released,
            release_date: day.into(),
            ..Default::default()
        }
    }
    fn closed_in(statuses: &[&str]) -> Reading {
        let mut r = Reading::default();
        r.closed.by = "status".into();
        r.closed.statuses = l(statuses);
        r
    }

    #[test]
    fn what_was_cancelled_is_nothing_a_product_can_do() {
        let i = |status: &str, resolution: &str, done: bool| Issue {
            status: status.into(),
            resolution: resolution.into(),
            done,
            ..Default::default()
        };
        let usual = Reading::default();
        for (status, how, done, dropped) in [
            ("Done", "Done", true, false),
            ("Closed", "Fixed", true, false),
            ("Closed", "Duplicate", true, true),
            ("Closed", "Won't Do", true, true),
            ("Closed", "Won’t Fix", true, true),
            ("Rejected", "", true, true),
            // sent back to development, or opened again
            ("Rejected", "", false, false),
            ("In Progress", "Duplicate", false, false),
            ("Cancelled", "", false, true),
            ("İptal Edildi", "", true, true),
            ("Kapalı", "Geçersiz", true, true),
        ] {
            assert_eq!(
                usual.cancelled(&i(status, how, done), false),
                dropped,
                "{status} {how}"
            );
        }
        assert!(
            !usual.cancelled(&i("Closed", "Won't Fix", true), true),
            "the problem is still there"
        );
        assert!(usual.cancelled(&i("Closed", "Duplicate", true), true));
    }

    #[test]
    fn a_status_that_sounds_finished() {
        for s in [
            "Resolved",
            "Closed - verified",
            "Çözüldü",
            "KAPALI",
            "Tamamlandı",
        ] {
            assert!(sounds_finished(s), "{s}");
        }
        for s in [
            "To be verified",
            "In progress",
            "Ready for release",
            "Not resolved",
            "Open",
        ] {
            assert!(!sounds_finished(s), "{s}");
        }
    }

    #[test]
    fn ncrs_and_bugs_are_closed_in_the_statuses_that_were_chosen() {
        let r = closed_in(&["Resolved", "Kapalı"]);
        let ncr = l(&["Finding"]);
        let read = |kind: &str, status: &str, done: bool| {
            let mut i = issue(kind, status, "", done);
            r.issue(&mut i, &ncr);
            // reading it again changes nothing
            let once = i.clone();
            r.issue(&mut i, &ncr);
            assert_eq!(i, once);
            (i.done, i.done_in_jira)
        };
        assert_eq!(
            read("NonconformityReport", "resolved", false),
            (true, Some(false))
        );
        assert_eq!(read("Finding", "KAPALI", false), (true, Some(false)));
        assert_eq!(read("Bug", "Done", true), (false, Some(true)));
        assert_eq!(read("Bug", "Resolved", true), (true, None));
        // a story is as Jira says
        assert_eq!(read("Story", "Resolved", false), (false, None));
        // and without a rule everything is
        let mut i = issue("Bug", "Resolved", "", false);
        Reading::default().issue(&mut i, &ncr);
        assert!(!i.done && i.done_in_jira.is_none());
    }

    #[test]
    fn a_search_finds_what_only_the_rule_knows_to_be_open() {
        let bug = l(&["Bug"]);
        let usual = Reading::default();
        assert_eq!(usual.not_done(&bug), "statusCategory != Done");
        let r = closed_in(&["Verified"]);
        assert_eq!(
            r.not_done(&bug),
            "(statusCategory != Done OR issuetype in (\"Bug\"))"
        );
        assert_eq!(r.not_done(&[]), "statusCategory != Done");
    }

    #[test]
    fn what_was_cancelled_can_be_chosen() {
        let r = Reading {
            cancelled: Cancelled {
                by: "select".into(),
                statuses: l(&["Parked"]),
                resolutions: l(&["Superseded"]),
            },
            ..Default::default()
        };
        let r = r.clean().unwrap();
        assert!(r.cancelled(&issue("Story", "Parked", "", false), false));
        assert!(r.cancelled(&issue("Story", "Closed", "superseded", true), false));
        // opened again, with the resolution of the first time
        assert!(!r.cancelled(&issue("Story", "Open", "Superseded", false), false));
        // the usual words count no more
        assert!(!r.cancelled(&issue("Story", "Closed", "Duplicate", true), false));
        // a cancelled NCR is not open, whatever Jira says of the status
        let mut i = issue("NCR", "Parked", "", false);
        r.issue(&mut i, &[]);
        assert_eq!((i.done, i.done_in_jira), (true, Some(false)));
        // closed by its resolution in Jira, though its status was not chosen as a closing one
        let mut both = closed_in(&["Verified"]);
        both.cancelled = r.cancelled.clone();
        let mut i = issue("NCR", "Closed", "Superseded", true);
        both.issue(&mut i, &[]);
        assert!(i.done && both.cancelled(&i, true));
        // nothing is cancelled: that can be meant, too
        let none = Reading {
            cancelled: Cancelled {
                by: "select".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!none
            .clean()
            .unwrap()
            .cancelled(&issue("Story", "Cancelled", "", true), false));
    }

    #[test]
    fn a_release_is_over_by_its_date_or_as_it_was_said() {
        let list = || {
            vec![
                version("1.0", "2026-01-10", false),
                version("1.1", "2026-06-10", true),
                version("1.2", "", false),
                version("1.3", "2027-01-10", true),
            ]
        };
        let over = |r: &Reading| -> Vec<bool> {
            let mut v = list();
            r.versions("P", &mut v, "2026-06-10");
            let once = v.clone();
            r.versions("P", &mut v, "2026-06-10");
            assert_eq!(v, once, "reading them again changes nothing");
            v.iter().map(|v| v.released).collect()
        };
        assert_eq!(over(&Reading::default()), [false, true, false, true]);
        let mut r = Reading::default();
        r.released.by = "date".into();
        // not on the day itself; without a date the mark in Jira counts
        assert_eq!(over(&r), [true, false, false, false]);
        r.released.single = BTreeMap::from([
            (
                "P".into(),
                BTreeMap::from([("1.2".into(), true), ("1.0".into(), false)]),
            ),
            ("Q".into(), BTreeMap::from([("1.3".into(), true)])),
        ]);
        assert_eq!(over(&r), [false, false, true, false]);
        r.released.by = String::new();
        assert_eq!(over(&r), [false, true, true, true]);
        let mut v = list();
        r.versions("P", &mut v, "2026-06-10");
        assert_eq!((v[2].marked, v[3].marked), (Some(false), None));
        // back to what Jira says
        Reading::default().versions("P", &mut v, "2026-06-10");
        assert_eq!(v, list());
    }

    #[test]
    fn versions_are_compared_by_their_number() {
        let newer = |a: &str, b: &str| number(a) > number(b);
        for (a, b) in [
            ("SHOP 2.10", "SHOP 2.9"),
            ("v2.4", "2.4-rc2"),
            ("2.4-rc2", "2.4 RC1"),
            ("2.4 rc1", "2.4-beta"),
            ("2.4-beta.2", "2.4-alpha.7"),
            ("2.4.1", "2.4"),
            ("2.4 HF2", "2.4 HF1"),
            ("2026.1", "2025.12"),
            ("Sürüm 3", "Release 2.9.9"),
        ] {
            assert!(newer(a, b) && !newer(b, a), "{a} is newer than {b}");
        }
        assert_eq!(number("2.4.0"), number("Release 2.4"));
        assert_eq!(number("Backlog"), None);
    }

    #[test]
    fn the_newer_version_by_date_by_number_and_in_the_own_order() {
        // Jira's order and the dates say something else than the numbers
        let list = || {
            vec![
                version("2.10", "", false),
                version("2.9", "2026-03-01", true),
                version("2.11", "2026-02-01", false),
                version("Next", "", false),
            ]
        };
        let ordered = |r: &Reading| {
            let mut v = list();
            r.versions("P", &mut v, "2026-06-10");
            in_order(&v)
        };
        let v = list();
        assert!(is_later(&v, "2.11", "2.9") && !is_later(&v, "2.9", "2.11"));
        assert!(!is_later(&v, "2.9", "gone"));
        let mut r = Reading::default();
        assert_eq!(ordered(&r), ["2.10", "2.11", "2.9", "Next"]);
        r.order.by = "number".into();
        // the one without a number stays where Jira has it
        assert_eq!(ordered(&r), ["2.9", "2.10", "2.11", "Next"]);
        r.order.own = BTreeMap::from([("P".into(), l(&["2.11", "2.9"]))]);
        // versions the order does not know are the newest
        assert_eq!(ordered(&r), ["2.11", "2.9", "2.10", "Next"]);
    }

    #[test]
    fn a_choice_is_checked_and_kept_short() {
        assert_eq!(Reading::default().clean().unwrap(), Reading::default());
        let e = closed_in(&[" ", ""]).clean().unwrap_err().to_string();
        assert!(e.starts_with("select at least one status"), "{e}");
        let mut r = closed_in(&["Closed", "closed ", "Verified"]);
        r.order.own.insert("P".into(), vec![]);
        r.released.single.insert("P".into(), BTreeMap::new());
        let r = r.clean().unwrap();
        assert_eq!(r.closed.statuses, ["Closed", "Verified"]);
        assert!(r.order.own.is_empty() && r.released.single.is_empty());
        // what is not used is not kept
        let mut r = closed_in(&["Closed"]);
        r.closed.by = "jira".into();
        assert!(r.clean().unwrap().closed.statuses.is_empty());
        r.order.by = "alphabet".into();
        assert!(r.clean().is_err());
    }

    #[test]
    fn figures_follow_the_rules() {
        let many = |i: Issue, n: usize| vec![i; n];
        let mut stories = many(issue("Story", "Done", "Done", true), 3);
        stories.extend(many(issue("Story", "Cancelled", "", true), 2));
        let mut ncrs = many(issue("NCR", "Resolved", "", false), 4);
        ncrs.extend(many(issue("NCR", "Open", "", false), 1));
        ncrs.extend(many(issue("NCR", "Closed", "Duplicate", true), 1));
        let bugs = many(issue("Bug", "Resolved", "", false), 2);
        let versions = [
            version("1.9", "2026-01-10", false),
            version("1.10", "", false),
        ];
        let t = Tally::of(&stories, &ncrs, &bugs, &versions);
        assert_eq!(t.rows.len(), 6);
        let today = "2026-06-10";
        let f = t.figures(&Reading::default(), "P", today);
        assert_eq!((f.open_ncrs, f.open_bugs, f.undated), (5, 2, 0));
        assert_eq!((f.stories, f.cancelled), (3, 3));
        assert_eq!((f.ahead, f.overdue), (2, 1));
        let mut r = closed_in(&["Resolved", "Closed"]);
        r.released.by = "date".into();
        let f = t.figures(&r, "P", today);
        assert_eq!((f.open_ncrs, f.open_bugs, f.undated), (1, 0, 6));
        assert_eq!((f.ahead, f.overdue), (1, 0));
        // the same after it was read by another rule
        let read = |l: &[Issue]| -> Vec<Issue> {
            let mut l = l.to_vec();
            l.iter_mut().for_each(|i| r.issue(i, &[]));
            l
        };
        let again = Tally::of(&stories, &read(&ncrs), &read(&bugs), &versions);
        assert_eq!(again.rows, t.rows);
    }

    #[test]
    fn a_choice_is_suggested_until_one_is_made() {
        let store = Store::open(":memory:").unwrap();
        let ncrs = [
            issue("NCR", "Resolved", "", false),
            issue("NCR", "Open", "", false),
        ];
        let old = [
            version("1.0", "2020-01-10", false),
            version("2.0", "", false),
        ];
        Tally::of(&[], &ncrs, &[], &old).save(&store, "P").unwrap();
        let of = l(&["P", "Q"]);
        let v = hints(&store, &Reading::default(), &of).unwrap();
        assert_eq!(
            v["finished"],
            json!([{"project": "P", "issues": 1, "statuses": ["Resolved"]}])
        );
        assert_eq!(
            v["forgotten"],
            json!([{"project": "P", "versions": ["1.0"]}])
        );
        // as it is, but chosen
        let mut r = Reading::default();
        r.closed.by = "jira".into();
        r.released.by = "jira".into();
        let v = hints(&store, &r, &of).unwrap();
        assert_eq!(v, json!({"finished": [], "forgotten": []}));
        // or said of the one version
        let mut r = Reading::default();
        let said = BTreeMap::from([("1.0".into(), true)]);
        r.released.single.insert("P".into(), said);
        assert_eq!(hints(&store, &r, &of).unwrap()["forgotten"], json!([]));
    }
}
