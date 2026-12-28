//! What the specifications and standards of a project say about one release: how many of the
//! requirements and clauses that count for it have passed, for the sign-off. How the tests of one
//! went is worked out in [`crate::steps`]; here it is only counted.
//!
//! A requirement counts for a release when one of its stories is in it (Fix Version), also a story
//! that this app created from it. One with stories in other releases only does not count; one
//! without any story is named, as nobody can say to which release it belongs. A standard has no
//! version: its clauses count for every release until it is left out of one.
use std::collections::BTreeSet;

use anyhow::Result;
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::dates::Day;
use crate::signoff::Lang;
use crate::steps::{Results, FAILED, PASSED};
use crate::store::Store;

/// Failed requirements and clauses that are named per document.
const MOST_NAMED: usize = 20;

/// How many requirements (or clauses) count for a release, and how their tests went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Verified {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    /// Requirements without any story: they are not in `total`
    pub without_story: usize,
    /// Tests about a standard as a whole that have not passed, without the failed ones
    pub whole: usize,
}

impl Verified {
    /// As kept in a report; None: no such document is in use, or the report is older than this.
    pub fn of(v: &Value) -> Option<Self> {
        let n = |k: &str| v[k].as_u64().unwrap_or(0) as usize;
        v.is_object().then(|| Verified {
            total: n("total"),
            passed: n("passed"),
            failed: n("failed"),
            without_story: n("without_story"),
            whole: n("whole"),
        })
    }
    fn add(&mut self, o: &Self) {
        self.total += o.total;
        self.passed += o.passed;
        self.failed += o.failed;
        self.without_story += o.without_story;
        self.whole += o.whole;
    }
    fn json(&self) -> Value {
        json!({"total": self.total, "passed": self.passed, "failed": self.failed,
               "open": self.open(), "without_story": self.without_story, "whole": self.whole})
    }
    /// Neither passed nor failed.
    pub fn open(&self) -> usize {
        self.total.saturating_sub(self.passed + self.failed)
    }
    pub fn all_passed(&self) -> bool {
        self.failed == 0 && self.passed == self.total && self.whole == 0
    }
}

/// The two checks of the sign-off, in a language. They are advice: what is not verified yet does
/// not prevent a release, a failed test does, as every failed test.
pub fn checks(lang: Lang, reqs: Option<Verified>, clauses: Option<Verified>) -> Vec<Value> {
    let c = |id: &str, v: &Verified, ok: bool, text: String| json!({"id": id, "ok": ok, "advisory": v.failed == 0, "text": text});
    let mut out = vec![];
    if let Some(v) = reqs {
        // nothing of the documents is in this release: only what has no story is left to say
        let ok = v.all_passed() && (v.total > 0 || v.without_story == 0);
        out.push(c("requirements", &v, ok, requirements_text(lang, &v)));
    }
    if let Some(v) = clauses {
        out.push(c("clauses", &v, v.all_passed(), clauses_text(lang, &v)));
    }
    out
}

fn requirements_text(lang: Lang, v: &Verified) -> String {
    let tr = lang == Lang::Tr;
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let mut text = if v.total == 0 && tr {
        "Bu sürümde gereksinim yok".into()
    } else if v.total == 0 {
        "No requirement is in this release".into()
    } else if v.all_passed() && tr {
        format!("{} gereksinimin hepsi doğrulandı", v.total)
    } else if v.all_passed() && v.total == 1 {
        "The only requirement is verified".into()
    } else if v.all_passed() {
        format!("All {} requirements are verified", v.total)
    } else if tr {
        format!("{} gereksinimden {} tanesi doğrulandı", v.total, v.passed)
    } else {
        format!(
            "{} of {} requirement{} verified",
            v.passed,
            v.total,
            s(v.total)
        )
    };
    if v.failed > 0 {
        text.push_str(&match tr {
            true => format!(", {} tanesinin testi başarısız", v.failed),
            false => format!(", {} failed", v.failed),
        });
    }
    if v.without_story > 0 {
        text.push_str(&match tr {
            true => format!("; hikâyesi olmayan {} gereksinim daha var", v.without_story),
            false if v.without_story == 1 => "; 1 more requirement has no story".into(),
            false => format!("; {} more requirements have no story", v.without_story),
        });
    }
    text
}

fn clauses_text(lang: Lang, v: &Verified) -> String {
    let tr = lang == Lang::Tr;
    let all = v.total > 0 && v.passed == v.total;
    let mut text = match (all, tr) {
        (true, true) => format!("Standartların {} maddesinin hepsi sağlandı", v.total),
        (true, false) if v.total == 1 => "The only clause of the standards is met".into(),
        (true, false) => format!("All {} clauses of the standards are met", v.total),
        (false, true) => format!(
            "Standartların {} maddesinden {} tanesi sağlandı",
            v.total, v.passed
        ),
        (false, false) => format!(
            "{} of {} clause{} of the standards met",
            v.passed,
            v.total,
            if v.total == 1 { "" } else { "s" }
        ),
    };
    if v.failed > 0 {
        text.push_str(&match tr {
            true => format!(", {} başarısız", v.failed),
            false => format!(", {} failed", v.failed),
        });
    }
    if v.whole > 0 {
        text.push_str(&match tr {
            true => format!(", standardın bütünü için {} kontrol açık", v.whole),
            false if v.whole == 1 => ", 1 check of a standard as a whole is open".into(),
            false => format!(", {} checks of a standard as a whole are open", v.whole),
        });
    }
    text
}

/// What failed, by its number, with the tests that failed.
fn named<'a>(rows: impl Iterator<Item = &'a Value>, id: &str) -> Vec<Value> {
    let bad = rows.filter(|r| r["state"] == FAILED).take(MOST_NAMED);
    let one = |r: &Value| {
        let tests = r["tests"].as_array().into_iter().flatten();
        let failed = tests.filter(|t| t["result"].as_str().is_some_and(crate::release::failed));
        let failed: Vec<Value> = failed
            .map(|t| json!({"key": t["key"], "execution": t["execution"]}))
            .collect();
        json!({"id": r[id].as_str().filter(|s| !s.is_empty()).or(r["title"].as_str()), "tests": failed})
    };
    bad.map(one).collect()
}

fn count<'a>(rows: impl Iterator<Item = &'a Value>) -> Verified {
    let mut v = Verified::default();
    for r in rows {
        v.total += 1;
        v.passed += usize::from(r["state"] == PASSED);
        v.failed += usize::from(r["state"] == FAILED);
    }
    v
}

fn setting(project: &str) -> String {
    format!("release_docs:{project}")
}

impl Store {
    /// The standards that do not count for a release.
    pub fn standards_left_out(&self, project: &str, version: &str) -> Result<BTreeSet<String>> {
        let all = self.get_setting(&setting(project))?.unwrap_or_default();
        let ids = all[version].as_array().into_iter().flatten();
        Ok(ids.filter_map(|i| i.as_str().map(String::from)).collect())
    }

    /// Leave a standard out of a release, or count it again. Only this app keeps it.
    pub fn leave_standard_out(
        &self,
        project: &str,
        version: &str,
        id: &str,
        out: bool,
    ) -> Result<()> {
        self.change_setting(&setting(project), |old| {
            let mut all = old.filter(Value::is_object).unwrap_or_else(|| json!({}));
            let ids = all[version].as_array().into_iter().flatten();
            let mut ids: BTreeSet<String> =
                ids.filter_map(|i| i.as_str().map(String::from)).collect();
            match out {
                true => ids.insert(id.to_string()),
                false => ids.remove(id),
            };
            all[version] = json!(ids);
            Ok(all)
        })?;
        Ok(())
    }
}

impl Analyzer {
    /// The requirements and clauses that count for a release. `stories`: the stories of the
    /// release; `r`: the last results of the tests of the documents. Null: no document is in use.
    pub(crate) fn release_documents(
        &self,
        project: &str,
        version: &str,
        stories: &BTreeSet<String>,
        r: &Results,
        today: Day,
    ) -> Result<Value> {
        let (mut reqs, mut clauses) = (None::<Verified>, None::<Verified>);
        let mut list = vec![];
        let docs = self.spec_docs(project)?;
        let linked = self.tests_by_story(project, !docs.is_empty())?;
        for d in docs {
            let (_, rows) = self.spec_way(project, &d, &linked, r)?;
            if rows.is_empty() {
                continue;
            }
            let its = |r: &Value| -> Vec<String> {
                let l = r["stories"].as_array().into_iter().flatten();
                let mut l: Vec<String> = l.filter_map(|s| s.as_str().map(String::from)).collect();
                // a story written for it under Missing stories
                let gap = r["gap"].as_str().and_then(|g| self.gap(project, g).ok());
                let made = gap.and_then(|g| g["jira_key"].as_str().map(String::from));
                l.extend(made.filter(|k| !k.is_empty()));
                l
            };
            let here = rows
                .iter()
                .filter(|r| its(r).iter().any(|s| stories.contains(s)));
            let here: Vec<&Value> = here.collect();
            let mut v = count(here.iter().copied());
            v.without_story = rows.iter().filter(|r| its(r).is_empty()).count();
            reqs.get_or_insert_default().add(&v);
            let mut one = v.json();
            one["kind"] = json!("spec");
            one["id"] = d["id"].clone();
            one["name"] = d["name"].clone();
            one["elsewhere"] = json!(rows.len() - v.total - v.without_story);
            one["bad"] = json!(named(here.into_iter(), "id"));
            list.push(one);
        }
        let without = self.store.standards_left_out(project, version)?;
        for s in self.standards_in_use(project, today)? {
            let m = self.store.matrix(project, &s.id, &r.last)?;
            let of = |k: &str| m[k].as_array().cloned().unwrap_or_default();
            let (rows, whole) = (of("rows"), of("whole"));
            if rows.is_empty() {
                continue;
            }
            let out = without.contains(&s.id);
            let (mut v, w) = (count(rows.iter()), count(whole.iter()));
            v.failed += w.failed;
            v.whole = w.open();
            if !out {
                clauses.get_or_insert_default().add(&v);
            }
            let mut one = v.json();
            one["kind"] = json!("standard");
            one["id"] = json!(s.id);
            one["name"] = json!(s.name);
            one["title"] = json!(s.title);
            one["out"] = json!(out);
            one["bad"] = json!(named(rows.iter().chain(&whole), "clause"));
            list.push(one);
        }
        if list.is_empty() {
            return Ok(Value::Null);
        }
        Ok(json!({
            "requirements": reqs.map(|v| v.json()), "clauses": clauses.map(|v| v.json()),
            "list": list, "note": r.note,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signoff::decide;

    fn v(total: usize, passed: usize, failed: usize, without_story: usize) -> Option<Verified> {
        Some(Verified {
            total,
            passed,
            failed,
            without_story,
            whole: 0,
        })
    }

    /// (ok, advisory, text) of the first check.
    fn first(lang: Lang, r: Option<Verified>, c: Option<Verified>) -> (bool, bool, String) {
        let l = checks(lang, r, c);
        assert_eq!(l.len(), 1);
        let text = l[0]["text"].as_str().unwrap().to_string();
        (l[0]["ok"] == true, l[0]["advisory"] == true, text)
    }

    #[test]
    fn a_requirement_is_verified_when_its_tests_passed() {
        let en = |r| first(Lang::En, r, None);
        let say = |ok, advisory, t: &str| (ok, advisory, t.to_string());
        assert!(checks(Lang::En, None, None).is_empty(), "no document");
        let all = say(true, true, "All 3 requirements are verified");
        assert_eq!(en(v(3, 3, 0, 0)), all);
        let some = say(false, true, "1 of 3 requirements verified");
        assert_eq!(en(v(3, 1, 0, 0)), some);
        let bad = say(false, false, "1 of 3 requirements verified, 1 failed");
        assert_eq!(en(v(3, 1, 1, 0)), bad);
        // those without a story are named and not counted
        let more = "All 3 requirements are verified; 2 more requirements have no story";
        assert_eq!(en(v(3, 3, 0, 2)), say(true, true, more));
        let none = "No requirement is in this release; 1 more requirement has no story";
        assert_eq!(en(v(0, 0, 0, 1)), say(false, true, none));
        let elsewhere = say(true, true, "No requirement is in this release");
        assert_eq!(en(v(0, 0, 0, 0)), elsewhere);
        let tr = first(Lang::Tr, v(3, 1, 1, 2), None).2;
        assert_eq!(tr, "3 gereksinimden 1 tanesi doğrulandı, 1 tanesinin testi başarısız; hikâyesi olmayan 2 gereksinim daha var");
    }

    #[test]
    fn a_standard_is_met_when_every_clause_and_the_whole_passed() {
        let en = |c| first(Lang::En, None, c);
        assert_eq!(en(v(4, 4, 0, 0)).0, true);
        let mut open = v(4, 4, 0, 0).unwrap();
        open.whole = 1;
        let (ok, advisory, text) = en(Some(open));
        assert!(!ok && advisory);
        let say =
            "All 4 clauses of the standards are met, 1 check of a standard as a whole is open";
        assert_eq!(text, say);
        let (ok, advisory, text) = en(v(4, 2, 1, 0));
        assert!(!ok && !advisory);
        assert_eq!(text, "2 of 4 clauses of the standards met, 1 failed");
        let tr = first(Lang::Tr, None, v(4, 2, 1, 0)).2;
        assert_eq!(
            tr,
            "Standartların 4 maddesinden 2 tanesi sağlandı, 1 başarısız"
        );
    }

    #[test]
    fn only_a_failed_one_changes_the_decision() {
        let mut met = vec![json!({"id": "critical_bugs", "ok": true, "advisory": false})];
        assert_eq!(decide(&met, 10, 10, 1), "go");
        met.extend(checks(Lang::En, v(3, 1, 0, 2), v(4, 0, 0, 0)));
        assert_eq!(decide(&met, 10, 10, 1), "go", "not verified yet");
        met.truncate(1);
        met.extend(checks(Lang::En, v(3, 1, 1, 0), None));
        assert_eq!(decide(&met, 10, 10, 1), "go_with_risks", "one failed");
    }

    #[test]
    fn a_standard_is_left_out_of_one_release_only() {
        let s = Store::open(":memory:").unwrap();
        s.leave_standard_out("P", "1.0", "std", true).unwrap();
        s.leave_standard_out("P", "1.0", "b", true).unwrap();
        assert!(s.standards_left_out("P", "1.0").unwrap().contains("std"));
        assert!(s.standards_left_out("P", "2.0").unwrap().is_empty());
        assert!(s.standards_left_out("Q", "1.0").unwrap().is_empty());
        s.leave_standard_out("P", "1.0", "std", false).unwrap();
        let left: Vec<String> = s
            .standards_left_out("P", "1.0")
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(left, ["b"]);
    }
}
