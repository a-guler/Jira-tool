//! What happened while you were doing something else: a long job ended, or a new critical NCR
//! appeared in Jira. The page asks for these and shows them, as a notification of the computer
//! when nobody is looking at it.
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use anyhow::Result;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::analyzer::Analyzer;
use crate::dates::time;
use crate::models::Issue;
use crate::progress::{Snapshot, State};
use crate::sync::Locked;

/// The newest notices that are kept.
const KEEP: usize = 50;
/// New critical NCRs of one project that are told one by one.
const ONE_BY_ONE: usize = 3;
/// How far back a check looks at most, in days.
const LOOK_BACK: i64 = 14;
/// NCRs remembered per project.
const REMEMBER: usize = 1000;
/// What the checks of each project have seen.
pub const WATCH_KEY: &str = "ncr_watch";

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Notice {
    pub id: i64,
    pub at: String,
    /// "job" or "ncr"
    pub kind: &'static str,
    pub project: String,
    pub title: String,
    pub text: String,
    /// The tab that shows more.
    pub tab: &'static str,
    /// The issue it is about.
    pub key: Option<String>,
    /// Something went wrong or needs somebody.
    pub urgent: bool,
}

#[derive(Default)]
pub struct Notices(Mutex<VecDeque<Notice>>);

impl Notices {
    pub fn add(&self, mut n: Notice) {
        let mut all = self.0.locked();
        // numbers go on after a restart, so a page that stayed open misses nothing
        let now = Timestamp::now().as_millisecond();
        n.id = all.back().map_or(now, |l| now.max(l.id + 1));
        n.at = crate::dates::stamp();
        all.push_back(n);
        while all.len() > KEEP {
            all.pop_front();
        }
    }

    /// The notices after the one with this number, and the number to ask with next time.
    /// None: from now on.
    pub fn after(&self, id: Option<i64>) -> (i64, Vec<Notice>) {
        let all = self.0.locked();
        let last = Timestamp::now().as_millisecond();
        let last = all.back().map_or(last, |n| n.id.max(id.unwrap_or(0)));
        let Some(id) = id else {
            return (last, vec![]);
        };
        let new = all.iter().filter(|n| n.id > id).cloned().collect();
        (if all.is_empty() { id } else { last }, new)
    }
}

/// What a kind of job is called, and the tab that shows its result.
pub fn job_name(job: &str) -> Option<(&'static str, &'static str)> {
    Some(match job {
        "analysis" => ("Analysis", "report"),
        "review" => ("Field check", "fields"),
        "verify" => ("NCR verification", "ncr"),
        "stories" => ("Search for missing stories", "stories"),
        "specs" => ("Work on the specification", "specs"),
        "standards" => ("Test design from a standard", "standards"),
        "library" => ("Import of the standard", "standards"),
        "testsets" => ("Test set grouping", "sets"),
        "portfolio" => ("Comparison of products and projects", "lead-portfolio"),
        "ai-compare" => ("Comparison of two models", "settings"),
        _ => return None,
    })
}

/// The notice for a job that ended (none when you stopped it yourself).
pub fn of_job(s: &Snapshot) -> Option<Notice> {
    let (job, project) = s
        .project
        .split_once(':')
        .unwrap_or(("analysis", &s.project));
    let (what, tab) = job_name(job)?;
    let end = match s.state {
        State::Done => "finished",
        State::LimitReached => "stopped at the token budget",
        State::Failed => "failed",
        _ => return None,
    };
    let text = s.error.as_ref().or(s.note.as_ref());
    Some(Notice {
        kind: "job",
        project: project.into(),
        title: match project {
            "" => format!("{what} {end}"),
            _ => format!("{project}: {what} {end}"),
        },
        text: text.cloned().unwrap_or_default(),
        tab,
        urgent: s.state != State::Done,
        ..Default::default()
    })
}

/// Whether an NCR is of the most severe kind: `critical` names the severities that count; when
/// it is empty, "1" and the words used for the most severe one. An NCR without a severity goes by
/// its priority.
pub fn is_critical(i: &Issue, critical: &[String]) -> bool {
    const WORDS: [&str; 5] = [
        "critical",
        "blocker",
        "showstopper",
        "kritik",
        "engelleyici",
    ];
    let s = i.severity.trim().to_lowercase();
    if !critical.is_empty() && !s.is_empty() {
        return critical.iter().any(|c| c.trim().to_lowercase() == s);
    }
    let of = |v: &str| {
        let mut words = v.split(|c: char| !c.is_alphanumeric());
        let first = words.clone().next().unwrap_or_default();
        ["1", "s1", "sev1"].contains(&first) || words.any(|w| WORDS.contains(&w))
    };
    if s.is_empty() {
        let p = i.priority.trim().to_lowercase();
        return p == "highest" || of(&p);
    }
    of(&s)
}

/// What the checks of a project have seen so far.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watched {
    /// When the last check began.
    pub last: String,
    /// The NCRs seen, and whether they were critical then.
    pub seen: BTreeMap<String, bool>,
}

impl Watched {
    /// Take in the open NCRs changed lately. Returns those that are new and critical, or became
    /// critical. The first check only learns what is there.
    pub fn check(&mut self, ncrs: &[Issue], critical: &[String], now: Timestamp) -> Vec<Issue> {
        let last = time(&self.last);
        // Jira's clock may be a little behind
        let since = last.map(|t| t - SignedDuration::from_mins(5));
        let mut new = vec![];
        for i in ncrs.iter().filter(|i| !i.done) {
            let is = is_critical(i, critical);
            let was = self.seen.insert(i.key.clone(), is);
            let made_since = || Some(time(&i.created)? >= since?);
            if is && (was == Some(false) || (was.is_none() && made_since() == Some(true))) {
                new.push(i.clone());
            }
        }
        if self.seen.len() > REMEMBER {
            let here: Vec<&String> = ncrs.iter().map(|i| &i.key).collect();
            self.seen.retain(|k, _| here.contains(&k));
        }
        self.last = now.to_string();
        new
    }

    /// How many days back the next check has to look.
    pub fn days(&self, now: Timestamp) -> i64 {
        let gone = time(&self.last).map_or(0, |t| now.duration_since(t).as_hours() / 24);
        (gone + 2).clamp(2, LOOK_BACK)
    }
}

/// The notices for new critical NCRs of a project.
pub fn of_ncrs(project: &str, ncrs: &[Issue]) -> Vec<Notice> {
    let base = Notice {
        kind: "ncr",
        project: project.into(),
        tab: "ncrs",
        urgent: true,
        ..Default::default()
    };
    if ncrs.len() > ONE_BY_ONE {
        let keys: Vec<&str> = ncrs.iter().take(5).map(|i| i.key.as_str()).collect();
        let more = if ncrs.len() > 5 { ", …" } else { "" };
        return vec![Notice {
            title: format!("{project}: {} new critical NCRs", ncrs.len()),
            text: format!("{}{more}", keys.join(", ")),
            ..base
        }];
    }
    ncrs.iter()
        .map(|i| Notice {
            title: format!("{project}: new critical NCR"),
            text: i.summary.clone(),
            key: Some(i.key.clone()),
            ..base.clone()
        })
        .collect()
}

impl Analyzer {
    /// The open NCRs of a project changed in the last days.
    pub async fn open_ncrs_since(&self, project: &str, days: i64) -> Result<Vec<Issue>> {
        let (types, _) = self.ncr_types_for(project).await;
        if types.is_empty() {
            return Ok(vec![]);
        }
        let jql = format!(
            "project = \"{project}\" AND issuetype in ({}) AND {} AND updated >= -{days}d ORDER BY created DESC",
            crate::types::jql_list(&types),
            self.s.reading.not_done(&types)
        );
        let mut found = self.jira.search(&jql, 500).await?;
        found.retain(|i| !i.done);
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of an object of the page: "name: …" at its first level.
    fn names(page: &str, start: &str) -> Vec<String> {
        let from = page.split_once(start).expect(start).1;
        let (mut depth, mut out, mut word) = (0, vec![], String::new());
        let mut text = false;
        for c in from.chars() {
            match c {
                '"' => text = !text,
                '{' | '[' | '(' if !text => depth += 1,
                '}' if !text && depth == 0 => break,
                '}' | ']' | ')' if !text => depth -= 1,
                ':' if !text && depth == 0 => out.push(std::mem::take(&mut word)),
                ',' | '\n' | ' ' if depth == 0 => word.clear(),
                _ if depth == 0 => word.push(c),
                _ => {}
            }
        }
        out
    }

    /// Links, notifications, the way back and saved places name pages. A page that became a part
    /// of another one keeps its name, and one place in the page knows them all.
    #[test]
    fn every_name_a_page_had_is_known() {
        let page = include_str!("../static/index.html");
        let mut known = names(page, "const TAB_LOAD = {");
        known.extend(names(page, "const MOVED = {"));
        let has = |n: &str| known.iter().any(|k| k == n);
        // the pages of a project until 1.9, and the names that were older then
        let old =
            "project specs standards stories knowledge report drafts suite sprint tracking ncrs \
            release signoff epics compare fields links ncr sets automation lead-status";
        for name in old
            .split_whitespace()
            .chain(["overview", "jlog", "settings"])
        {
            assert!(has(name), "{name} is not in {known:?}");
        }
        let jobs = "analysis review verify stories specs standards library testsets portfolio";
        for job in jobs.split_whitespace().chain(["ai-compare"]) {
            let (what, tab) = job_name(job).unwrap();
            assert!(has(tab), "{what}: {tab}");
        }
        // the pages of the Portfolio until 1.10
        let old = "portfolio needs caps family customers requests impact releases plans report";
        for name in old.split_whitespace() {
            assert!(has(&format!("lead-{name}")), "{name} is not in {known:?}");
        }
        // nine pages in the menu of a project and five in that of the Portfolio, and every view
        // belongs to one of them
        let menu = page.split_once("  project: [\"Project\", [").unwrap().1;
        let menu = menu.split_once("  jlog: [").unwrap().0;
        let (own, all) = menu.split_once("  portfolio: [\"Portfolio\", [").unwrap();
        assert_eq!(own.matches("[\"").count() - 3, 9, "{own}");
        assert_eq!(all.matches("[\"").count() - 1, 5, "{all}");
        let views = page.split_once("const VIEWS = {").unwrap().1;
        let views = views.split_once("};").unwrap().0.replace('"', "");
        for v in names(page, "const VIEWS = {") {
            let of = views.split_once(&format!("{v}: [")).unwrap().1;
            let of = of.split_once(',').unwrap().0;
            // a view of the Portfolio is on one of its pages, a view of a project on one of its own
            let menu = if v.starts_with("lead-") { all } else { own };
            assert!(menu.contains(&format!("[\"{of}\", \"")), "{v}: {of}");
        }
    }

    fn ncr(key: &str, severity: &str, created: &str) -> Issue {
        Issue {
            key: key.into(),
            severity: severity.into(),
            created: created.into(),
            ..Default::default()
        }
    }

    #[test]
    fn what_is_critical() {
        let is = |s: &str, p: &str, c: &[&str]| {
            let c: Vec<String> = c.iter().map(|c| c.to_string()).collect();
            let i = Issue {
                severity: s.into(),
                priority: p.into(),
                ..Default::default()
            };
            is_critical(&i, &c)
        };
        for s in ["1", "1 - Critical", "Critical", "Blocker", "S1", "Kritik"] {
            assert!(is(s, "Low", &[]), "{s}");
        }
        for s in ["2", "10", "3 - Minor", "Major", "S2", "Not critic"] {
            assert!(!is(s, "Highest", &[]), "{s}");
        }
        // your own choice
        assert!(is("2", "", &["1", "2"]) && !is("Critical", "", &["1", "2"]));
        // no severity: its priority
        assert!(is("", "Highest", &[]) && is("", "Blocker", &["1"]) && !is("", "High", &[]));
    }

    #[test]
    fn only_new_critical_ncrs_are_told() {
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        let mut w = Watched::default();
        let old = "2026-12-01T10:00:00.000+0000";
        let now = at("2026-12-20T10:00:00Z");
        assert_eq!(w.days(now), 2);
        let keys = |v: Vec<Issue>| v.into_iter().map(|i| i.key).collect::<Vec<_>>();
        // the first check only learns
        let all = [ncr("A-1", "1", old), ncr("A-2", "3", old)];
        assert!(w.check(&all, &[], now).is_empty());
        // an old one that somebody commented on, one made since, one raised to critical
        let made = "2026-12-20T13:05:00.000+0300";
        let all = [
            ncr("A-0", "1", old),
            ncr("A-1", "1", old),
            ncr("A-2", "1", old),
            ncr("A-3", "1", made),
            ncr("A-4", "2", made),
        ];
        let next = at("2026-12-20T10:15:00Z");
        assert_eq!(keys(w.check(&all, &[], next)), ["A-2", "A-3"]);
        assert!(w.check(&all, &[], next).is_empty(), "told once");
        // closed ones are no news
        let mut closed = ncr("A-5", "1", "2026-12-20T10:16:00.000+0000");
        closed.done = true;
        assert!(w.check(&[closed], &[], next).is_empty());
        // the app was off for a week, or for a very long time
        assert_eq!(w.days(at("2026-12-27T11:00:00Z")), 9);
        assert_eq!(w.days(at("2027-12-27T11:00:00Z")), LOOK_BACK);
    }

    #[test]
    fn notices_are_given_once() {
        let n = Notices::default();
        let (from, none) = n.after(None);
        assert!(none.is_empty());
        assert_eq!(n.after(Some(from)).0, from);
        for t in ["a", "b"] {
            n.add(Notice {
                title: t.into(),
                ..Default::default()
            });
        }
        let (last, new) = n.after(Some(from - 1));
        assert_eq!(new.len(), 2);
        assert!(new[0].id < new[1].id);
        assert!(n.after(Some(last)).1.is_empty());
        // a page opened later starts from here
        assert_eq!(n.after(None), (last, vec![]));
    }

    #[test]
    fn many_ncrs_are_one_notice() {
        let v: Vec<Issue> = (1..=6).map(|n| ncr(&format!("A-{n}"), "1", "")).collect();
        assert_eq!(of_ncrs("A", &v[..2]).len(), 2);
        let one = of_ncrs("A", &v);
        assert_eq!(one[0].title, "A: 6 new critical NCRs");
        assert_eq!(one[0].text, "A-1, A-2, A-3, A-4, A-5, …");
    }
}
