//! Which clause of a standard has which tests, and how they went: the conformance matrix.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use rust_xlsxwriter::Workbook;
use serde_json::{json, Value};

use super::read::{Content, Item, Kind};
use super::{missing, whole, work, wrong, Made, Standard, Use};
use crate::analyzer::{clip, Analyzer};
use crate::release::LastRun;
use crate::steps::{state, state_now, CHECK, DRAFTS, FAILED, NONE, NOT_RUN, PARTLY, PASSED};
use crate::store::{Draft, Store};
use crate::traceability::{sheet, text, Cell};

/// Excel takes no longer text in a cell.
const CELL: usize = 32_000;

/// Whether a clause needs tests at all.
fn needs(i: &Item, u: &Use) -> bool {
    let ruled =
        i.table.is_some() || i.kind == Kind::Figure || i.rules.iter().any(|r| r.strength >= u.from);
    i.kind != Kind::Definition && i.content != Content::Info && ruled
}

/// The drafts and Jira tests of a project with their last results.
struct Known<'a> {
    drafts: HashMap<i64, &'a Draft>,
    last: &'a BTreeMap<String, LastRun>,
}

impl Known<'_> {
    /// A designed test with its result. None: its draft was deleted or rejected.
    fn test(&self, k: &str, m: &Made) -> Option<Value> {
        let d = self
            .drafts
            .get(&m.draft)
            .filter(|d| d.status != "rejected")?;
        let run = d.jira_key.as_ref().and_then(|k| self.last.get(k));
        Some(
            json!({"draft": d.id, "title": d.test.title, "status": d.status, "key": d.jira_key,
            "kind": work::kind_name(k), "by_ai": m.by_ai, "result": run.map(|r| &r.status), "execution": run.map(|r| &r.execution)}),
        )
    }
}

/// What the tests across clauses show, each with its tests.
fn whole_rows(s: &Standard, u: &Use, items: &[Item], known: &Known) -> Vec<Value> {
    let now: HashMap<u32, (String, String)> = items
        .iter()
        .map(|i| (i.id, (work::said(i), s.number_of(i))))
        .collect();
    let same = |m: &Made| {
        let of = m.items.iter().filter_map(|i| now.get(i));
        of.map(|x| x.0.as_str()).collect::<Vec<_>>().join(" ") == m.of
    };
    let row = |start: &str, title: &str, kind: &str, why: &str, its: &[u32]| {
        let made = u.tests.iter().filter(|(k, _)| k.starts_with(start));
        let made: Vec<(Value, bool)> = made
            .filter_map(|(k, m)| Some((known.test(k, m)?, same(m))))
            .collect();
        let changed = made.iter().any(|t| !t.1);
        let tests: Vec<Value> = made.into_iter().map(|t| t.0).collect();
        let mut at: Vec<&str> = its
            .iter()
            .filter_map(|i| now.get(i))
            .map(|x| x.1.as_str())
            .collect();
        at.dedup();
        json!({"title": title, "kind": kind, "text": why, "clauses": at, "state": state(&tests), "tests": tests, "changed": changed})
    };
    let mut out = vec![];
    for (kind, title) in whole::FIXED {
        let start = format!("{}{kind}", whole::ALL);
        let r = row(&start, title, kind, "", &[]);
        if r["state"] != NONE {
            out.push(r);
        }
    }
    for a in u.overview.iter().flat_map(|o| &o.aspects) {
        let r = row(
            &format!("{}aspect|{}|", whole::ALL, a.id),
            &a.title,
            &a.kind,
            &a.why,
            &a.items,
        );
        // the AI was asked, and there is nothing to test
        if r["state"] != NONE || !a.asked {
            out.push(r);
        }
    }
    out
}

/// A clause with its tests. `last`: the last result of each test in Jira.
fn row(s: &Standard, u: &Use, i: &Item, known: &Known) -> Value {
    let last = known.last;
    let now = work::said(i);
    let mut tests: Vec<Value> = vec![];
    let mut changed = false;
    let mut seen: HashSet<String> = HashSet::new();
    // a test across clauses touches this one, and does not check what it says
    let own = u.tests.iter().filter(|(k, _)| !k.starts_with(whole::ALL));
    for (k, m) in own.filter(|(_, m)| m.items.contains(&i.id)) {
        let Some(t) = known.test(k, m) else {
            continue;
        };
        changed |= !m.of.split(' ').any(|of| of == now);
        seen.extend(t["key"].as_str().map(String::from));
        tests.push(t);
    }
    for k in u
        .also
        .get(&i.id)
        .into_iter()
        .flatten()
        .filter(|k| !seen.contains(*k))
    {
        let run = last.get(k);
        tests.push(json!({"title": "", "status": "linked", "key": k, "result": run.map(|r| &r.status), "execution": run.map(|r| &r.execution)}));
    }
    let state = state_now(&tests, !changed);
    let strongest = i.rules.iter().map(|r| r.strength).max();
    json!({
        "item": i.id, "chapter": i.chapter, "clause": s.number_of(i), "kind": i.kind, "content": i.content,
        "title": i.title, "page": i.page, "strength": strongest, "rules": i.rules.len(),
        "rows": i.table.as_ref().map(|t| t.rows.len()),
        "text": clip(&i.text, 600), "tests": tests, "state": state, "changed": changed,
    })
}

impl Store {
    pub(crate) fn matrix(
        &self,
        project: &str,
        id: &str,
        last: &BTreeMap<String, LastRun>,
    ) -> Result<Value> {
        let s = self.the_standard(id)?;
        let u = self.the_use(project, id)?;
        let all = self.list_drafts(project, None)?;
        let known = Known {
            drafts: all.iter().map(|d| (d.id, d)).collect(),
            last,
        };
        let items = self.items_of(id, None)?;
        let rows: Vec<Value> = items
            .iter()
            .filter(|i| u.has(i) && needs(i, &u))
            .map(|i| row(&s, &u, i, &known))
            .collect();
        let mut totals: BTreeMap<&str, usize> = BTreeMap::new();
        for r in &rows {
            *totals
                .entry(r["state"].as_str().unwrap_or(NONE))
                .or_default() += 1;
        }
        let open = u.questions.iter().filter(|q| q.answer.is_empty()).count();
        Ok(json!({
            "standard": {"id": s.id, "name": s.name, "title": s.title, "edition": s.edition},
            "rows": rows, "whole": whole_rows(&s, &u, &items, &known), "totals": totals, "changed": rows.iter().filter(|r| r["changed"] == true).count(),
            "questions": u.questions, "open_questions": open, "link": u.link, "from": u.from,
        }))
    }

    /// Say that a test in Jira checks a clause (`on`: false, that it does not any more).
    pub fn link_to_clause(
        &self,
        project: &str,
        id: &str,
        item: u32,
        key: &str,
        on: bool,
    ) -> Result<()> {
        self.the_item(id, item)?;
        let key = key.trim().to_uppercase();
        if !super::is_key(&key) {
            return Err(wrong("This is not a Jira issue key."));
        }
        self.change_use(project, id, |u| {
            let its = u.also.entry(item).or_default();
            let done = if on {
                its.insert(key.clone())
            } else {
                its.remove(&key)
            };
            if its.is_empty() {
                u.also.remove(&item);
            }
            match done || on {
                true => Ok(()),
                false => Err(missing("this test is not linked to the clause")),
            }
        })
    }

    /// Say that the tests of a clause that has another text now still check it.
    pub fn tests_fit(&self, project: &str, id: &str, item: u32) -> Result<usize> {
        self.the_item(id, item)?;
        let items = self.items_of(id, None)?;
        let now: HashMap<u32, String> = items.iter().map(|i| (i.id, work::said(i))).collect();
        let fitted = std::cell::Cell::new(0);
        self.change_use(project, id, |u| {
            let mut n = 0;
            for m in u.tests.values_mut().filter(|m| m.items.contains(&item)) {
                let said: Vec<&str> = m
                    .items
                    .iter()
                    .filter_map(|i| now.get(i))
                    .map(String::as_str)
                    .collect();
                m.of = said.join(" ");
                n += 1;
            }
            match n {
                0 => Err(missing("this clause has no tests")),
                n => {
                    fitted.set(n);
                    Ok(())
                }
            }
        })?;
        Ok(fitted.get())
    }

    /// The tables of cases of the designed tests, for automated tests.
    pub fn standard_cases(&self, project: &str, id: &str) -> Result<Value> {
        let s = self.the_standard(id)?;
        let u = self.the_use(project, id)?;
        let mut tests = vec![];
        for (k, m) in &u.tests {
            let Some(d) = self.get_draft(m.draft)?.filter(|d| d.status != "rejected") else {
                continue;
            };
            let of = d.test.source.clone().unwrap_or_default();
            tests.push(json!({"id": k, "title": d.test.title, "key": d.jira_key, "clause": of.clause, "page": of.page,
                "type": d.test.test_type, "kind": work::kind_name(k), "columns": d.test.cases.as_ref().map(|c| &c.columns),
                "cases": d.test.cases.as_ref().map(|c| &c.rows)}));
        }
        Ok(
            json!({"standard": s.name, "edition": s.edition, "title": s.title, "project": project, "tests": tests}),
        )
    }
}

/// How a state is called in the Excel file.
fn state_name(s: &str) -> &'static str {
    match s {
        FAILED => "Failed",
        PASSED => "Passed",
        PARTLY => "Partly run",
        NOT_RUN => "Not run",
        CHECK => "To check",
        DRAFTS => "Drafts only",
        _ => "No test",
    }
}

fn strength_name(v: &Value) -> &'static str {
    match v.as_str() {
        Some("must") => "Mandatory",
        Some("should") => "Recommended",
        Some("may") => "Optional",
        _ => "",
    }
}

impl Analyzer {
    /// The clauses that apply, with their tests and last results from Jira.
    pub async fn standard_matrix(&self, project: &str, id: &str) -> Result<Value> {
        let first = self.store.matrix(project, id, &BTreeMap::new())?;
        // without a test in Jira there is no result to look for
        let list = ["rows", "whole"]
            .into_iter()
            .filter_map(|k| first[k].as_array());
        let list = list.flatten();
        let keys: Vec<String> = list
            .flat_map(|r| r["tests"].as_array())
            .flatten()
            .filter_map(|t| t["key"].as_str().map(String::from))
            .collect();
        if keys.is_empty() {
            return Ok(first);
        }
        let (last, note) = self.last_results(project, &keys).await;
        let mut out = self.store.matrix(project, id, &last)?;
        out["note"] = json!(note);
        Ok(out)
    }

    /// The matrix as an Excel file: clauses, tests, open questions and what does not apply.
    pub async fn standard_matrix_xlsx(
        &self,
        project: &str,
        id: &str,
        browse: Option<&str>,
    ) -> Result<Vec<u8>> {
        let m = self.standard_matrix(project, id).await?;
        let s = self.store.the_standard(id)?;
        let u = self.store.the_use(project, id)?;
        let t = |v: &Value| text(clip(v.as_str().unwrap_or_default(), CELL));
        let n = |v: &Value| v.as_f64().map_or_else(|| text(""), Cell::Num);
        let key = |v: &Value| v.as_str().map_or_else(|| text(""), |k| Cell::Key(k.into()));
        let whole = m["whole"].as_array().into_iter().flatten();
        let mut rows: Vec<&Value> = whole.collect();
        rows.extend(m["rows"].as_array().into_iter().flatten());
        // what goes across clauses names all of them
        let at = |r: &Value| match r["clauses"].as_array() {
            None => t(&r["clause"]),
            Some(all) => {
                let all: Vec<&str> = all.iter().filter_map(Value::as_str).collect();
                text(match all.is_empty() {
                    true => "The whole standard".to_string(),
                    false => all.join(", "),
                })
            }
        };
        let mut wb = Workbook::new();
        let clauses: Vec<Vec<Cell>> = rows
            .iter()
            .map(|r| {
                let tests: Vec<&Value> = r["tests"].as_array().into_iter().flatten().collect();
                let keys: Vec<&str> = tests.iter().filter_map(|t| t["key"].as_str()).collect();
                vec![
                    at(r),
                    t(&r["title"]),
                    n(&r["page"]),
                    text(strength_name(&r["strength"])),
                    t(&r["text"]),
                    text(state_name(r["state"].as_str().unwrap_or(NONE))),
                    Cell::Num(tests.len() as f64),
                    text(keys.join(", ")),
                    text(if r["changed"] == true { "Yes" } else { "" }),
                ]
            })
            .collect();
        sheet(
            &mut wb,
            "Conformance",
            &[
                ("Clause", 16.0),
                ("Title", 36.0),
                ("Page", 7.0),
                ("Strength", 13.0),
                ("Text", 70.0),
                ("Result", 13.0),
                ("Tests", 7.0),
                ("In Jira", 24.0),
                ("Changed since designed", 14.0),
            ],
            &clauses,
            browse,
        )?;
        let mut tests = vec![];
        for r in &rows {
            for x in r["tests"].as_array().into_iter().flatten() {
                let status = x["status"].as_str().unwrap_or_default();
                tests.push(vec![
                    at(r),
                    t(&x["title"]),
                    text(status),
                    key(&x["key"]),
                    t(&x["result"]),
                    key(&x["execution"]),
                ]);
            }
        }
        sheet(
            &mut wb,
            "Tests",
            &[
                ("Clause", 16.0),
                ("Test", 70.0),
                ("Status", 11.0),
                ("Jira key", 12.0),
                ("Last result", 12.0),
                ("Test execution", 14.0),
            ],
            &tests,
            browse,
        )?;
        let questions: Vec<Vec<Cell>> = u
            .questions
            .iter()
            .map(|q| vec![text(&q.at), text(&q.text), text(&q.answer)])
            .collect();
        sheet(
            &mut wb,
            "Open questions",
            &[("Clause", 16.0), ("Question", 70.0), ("Answer", 60.0)],
            &questions,
            browse,
        )?;
        let used: BTreeSet<&str> = rows.iter().filter_map(|r| r["chapter"].as_str()).collect();
        let without: Vec<Vec<Cell>> = s
            .chapters
            .iter()
            .filter(|c| {
                super::testable(c) && !u.chapters.contains(&c.id) && !used.contains(c.id.as_str())
            })
            .map(|c| vec![text(&c.number), text(&c.title), Cell::Num(c.page as f64)])
            .collect();
        sheet(
            &mut wb,
            "Does not apply",
            &[("Chapter", 16.0), ("Title", 60.0), ("Page", 7.0)],
            &without,
            browse,
        )?;
        Ok(wb.save_to_buffer()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clause_is_passed_when_every_test_of_it_passed() {
        let of = |results: &[Value]| {
            let test = |r: &Value| json!({"key": "T-1", "result": r});
            state(&results.iter().map(test).collect::<Vec<_>>())
        };
        assert_eq!(of(&[json!("PASS"), json!("PASSED")]), PASSED);
        assert_eq!(of(&[json!("PASS"), json!("BLOCKED")]), PARTLY);
        assert_eq!(of(&[json!("PASS"), json!("FAIL")]), FAILED);
        assert_eq!(of(&[json!("PASS"), Value::Null]), PARTLY);
        assert_eq!(of(&[Value::Null]), NOT_RUN);
    }
}
