//! Which clause of a standard has which tests, and how they went: the conformance matrix.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use rust_xlsxwriter::Workbook;
use serde_json::{json, Value};

use super::read::{Content, Item, Kind};
use super::{missing, work, wrong, Standard, Use};
use crate::analyzer::{clip, Analyzer};
use crate::release::{self, LastRun};
use crate::store::{Draft, Store};
use crate::traceability::{sheet, text, Cell};

/// What the tests of a clause say, the worst first.
const FAILED: &str = "failed";
const PASSED: &str = "passed";
/// Some tests of it have a result, others have none
const PARTLY: &str = "partly";
/// Its tests are in Jira, without a result
const NOT_RUN: &str = "not_run";
/// Its tests are drafts
const DRAFTS: &str = "drafts";
const NONE: &str = "none";

/// Excel takes no longer text in a cell.
const CELL: usize = 32_000;

/// Whether a clause needs tests at all.
fn needs(i: &Item, u: &Use) -> bool {
    let ruled =
        i.table.is_some() || i.kind == Kind::Figure || i.rules.iter().any(|r| r.strength >= u.from);
    i.kind != Kind::Definition && i.content != Content::Info && ruled
}

/// A clause with its tests. `last`: the last result of each test in Jira.
fn row(
    s: &Standard,
    u: &Use,
    i: &Item,
    drafts: &HashMap<i64, &Draft>,
    last: &BTreeMap<String, LastRun>,
) -> Value {
    let now = work::said(i);
    let mut tests: Vec<Value> = vec![];
    let mut changed = false;
    let mut seen: HashSet<String> = HashSet::new();
    for (k, m) in u.tests.iter().filter(|(_, m)| m.items.contains(&i.id)) {
        let Some(d) = drafts.get(&m.draft) else {
            continue;
        };
        if d.status == "rejected" {
            continue;
        }
        let run = d.jira_key.as_ref().and_then(|k| last.get(k));
        changed |= !m.of.split(' ').any(|of| of == now);
        seen.extend(d.jira_key.clone());
        tests.push(json!({"draft": d.id, "title": d.test.title, "status": d.status, "key": d.jira_key,
            "kind": work::kind_name(k), "by_ai": m.by_ai, "result": run.map(|r| &r.status), "execution": run.map(|r| &r.execution)}));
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
    let results: Vec<Option<&str>> = tests.iter().map(|t| t["result"].as_str()).collect();
    let in_jira = tests.iter().filter(|t| t["key"].is_string()).count();
    let state = if tests.is_empty() {
        NONE
    } else if results.iter().flatten().any(|r| release::failed(r)) {
        FAILED
    } else if results.iter().all(Option::is_some) {
        PASSED
    } else if results.iter().any(Option::is_some) {
        PARTLY
    } else if in_jira > 0 {
        NOT_RUN
    } else {
        DRAFTS
    };
    let strongest = i.rules.iter().map(|r| r.strength).max();
    json!({
        "item": i.id, "chapter": i.chapter, "clause": s.number_of(i), "kind": i.kind, "content": i.content,
        "title": i.title, "page": i.page, "strength": strongest, "rules": i.rules.len(),
        "rows": i.table.as_ref().map(|t| t.rows.len()),
        "text": clip(&i.text, 600), "tests": tests, "state": state, "changed": changed,
    })
}

impl Store {
    fn matrix(&self, project: &str, id: &str, last: &BTreeMap<String, LastRun>) -> Result<Value> {
        let s = self.the_standard(id)?;
        let u = self.the_use(project, id)?;
        let all = self.list_drafts(project, None)?;
        let drafts: HashMap<i64, &Draft> = all.iter().map(|d| (d.id, d)).collect();
        let items = self.items_of(id, None)?;
        let rows: Vec<Value> = items
            .iter()
            .filter(|i| u.has(i) && needs(i, &u))
            .map(|i| row(&s, &u, i, &drafts, last))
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
            "rows": rows, "totals": totals, "changed": rows.iter().filter(|r| r["changed"] == true).count(),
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
        let list = first["rows"].as_array().into_iter().flatten();
        let any = list
            .flat_map(|r| r["tests"].as_array())
            .flatten()
            .any(|t| t["key"].is_string());
        if !any {
            return Ok(first);
        }
        let runs = self.recent_execution_runs(project, "").await;
        let mut out = self
            .store
            .matrix(project, id, &release::last_runs(&runs.runs))?;
        out["note"] = json!(runs.note);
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
        let rows: Vec<&Value> = m["rows"].as_array().into_iter().flatten().collect();
        let mut wb = Workbook::new();
        let clauses: Vec<Vec<Cell>> = rows
            .iter()
            .map(|r| {
                let tests: Vec<&Value> = r["tests"].as_array().into_iter().flatten().collect();
                let keys: Vec<&str> = tests.iter().filter_map(|t| t["key"].as_str()).collect();
                vec![
                    t(&r["clause"]),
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
                    t(&r["clause"]),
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
