//! What is to do now, for the start page: the open test executions that are assigned to you and
//! still have tests to run, and your failed tests that can be run again because their NCR or bug
//! is fixed. It goes by the executions that were read already.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::last_results::project_of;
use crate::models::JiraUser;
use crate::story_state::Failed;

/// Failed tests that are looked at.
const MOST_FAILED: usize = 200;

fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

/// The test execution is yours.
fn mine(i: &Value, me: &JiraUser) -> bool {
    let (id, name) = (&i["assignee_id"], &i["assignee"]);
    let id = id.as_str().unwrap_or_default();
    match id.is_empty() || me.id.is_empty() {
        true => !me.name.is_empty() && *name == me.name.as_str(),
        false => id == me.id,
    }
}

/// Your open executions with tests to run: the first due first, those without a date last.
pub fn to_run(items: &[Value], me: &JiraUser) -> Vec<Value> {
    let open = |i: &&Value| i["kind"] == "execution" && i["done"] != true && mine(i, me);
    let mut out: Vec<Value> = items
        .iter()
        .filter(open)
        .filter_map(|i| {
            let r = &i["runs"];
            let left = n(&r["todo"]) + n(&r["executing"]);
            (left > 0).then(|| {
                json!({"project": i["project"], "key": i["key"], "summary": i["summary"],
                    "todo": left, "total": r["total"], "for": i["for"],
                    "days_to_due": i["days_to_due"], "overdue": i["overdue"]})
            })
        })
        .collect();
    out.sort_by_key(|i| i["days_to_due"].as_i64().unwrap_or(i64::MAX));
    out
}

/// Your failed tests that are not to be run again in an open execution yet.
fn failed(items: &[Value], me: &JiraUser) -> Vec<Failed> {
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    let mine = |i: &&Value| i["kind"] == "execution" && mine(i, me);
    // the newest execution first
    for i in items.iter().filter(mine) {
        let l = i["runs"]["failed_tests"].as_array().into_iter().flatten();
        for t in l.filter_map(Value::as_str) {
            let again = !i["runs"]["again_in"][t].is_null();
            if !again && seen.insert(t.to_string()) {
                out.push(Failed {
                    test: t.to_string(),
                    execution: i["key"].as_str().unwrap_or_default().to_string(),
                    created: i["created"].as_str().unwrap_or_default().to_string(),
                });
            }
        }
    }
    out.truncate(MOST_FAILED);
    out
}

impl Analyzer {
    /// Your executions to run, and your tests to run again. `items`: the test plans and executions
    /// of your projects. Jira is asked for the tests that failed and their NCRs and bugs only.
    pub async fn my_work(&self, items: &Value, me: &JiraUser) -> Result<Value> {
        let none = vec![];
        let items = items.as_array().unwrap_or(&none);
        let failed = failed(items, me);
        let mut issues = BTreeMap::new();
        let needs = self.after_failures(&failed, &mut issues).await;
        // one entry per NCR or bug, with the tests that wait for it
        let mut by: BTreeMap<String, Value> = BTreeMap::new();
        for f in &failed {
            let need = needs.get(&f.test).filter(|n| n.act == "retest");
            let Some(p) = need.and_then(|n| n.problems.first()) else {
                continue;
            };
            let e = by.entry(p.key.clone()).or_insert_with(|| {
                json!({"project": project_of(&f.execution), "problem": p, "tests": [],
                    "execution": f.execution})
            });
            let summary = issues.get(&f.test).map(|t| &t.summary);
            if let Some(l) = e["tests"].as_array_mut() {
                l.push(json!({"key": f.test, "summary": summary}));
            }
        }
        Ok(json!({
            "runs": to_run(items, me),
            "again": by.into_values().collect::<Vec<_>>(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> JiraUser {
        JiraUser {
            id: "ayse".into(),
            name: "Ayşe".into(),
            email: String::new(),
        }
    }
    fn exec(key: &str, who: &str, runs: Value, days: Value) -> Value {
        json!({"project": "P", "key": key, "kind": "execution", "summary": key, "done": false,
            "assignee_id": who, "assignee": who, "runs": runs, "days_to_due": days})
    }

    #[test]
    fn your_open_executions_with_tests_to_run() {
        let left = json!({"todo": 2, "executing": 1, "total": 9});
        let none = json!({"todo": 0, "executing": 0, "total": 9});
        let mut done = exec("E-5", "ayse", left.clone(), json!(1));
        done["done"] = json!(true);
        let mut plan = exec("E-6", "ayse", left.clone(), json!(1));
        plan["kind"] = json!("plan");
        let l = to_run(
            &[
                exec("E-1", "ayse", left.clone(), Value::Null),
                exec("E-2", "ayse", left.clone(), json!(4)),
                exec("E-3", "ayse", none, json!(1)),
                exec("E-4", "mehmet", left, json!(1)),
                done,
                plan,
            ],
            &me(),
        );
        let keys: Vec<&str> = l.iter().filter_map(|i| i["key"].as_str()).collect();
        assert_eq!(keys, ["E-2", "E-1"], "the first due first, no date last");
        assert_eq!((&l[0]["todo"], &l[0]["total"]), (&json!(3), &json!(9)));
    }

    #[test]
    fn your_failed_tests_that_wait_in_no_open_execution() {
        let runs = json!({"failed_tests": ["T-1", "T-2"], "again_in": {"T-2": "E-9"}});
        let l = failed(
            &[
                exec("E-2", "ayse", runs.clone(), Value::Null),
                exec(
                    "E-1",
                    "ayse",
                    json!({"failed_tests": ["T-1", "T-3"]}),
                    Value::Null,
                ),
                exec(
                    "E-0",
                    "mehmet",
                    json!({"failed_tests": ["T-4"]}),
                    Value::Null,
                ),
            ],
            &me(),
        );
        let l: Vec<(&str, &str)> = l
            .iter()
            .map(|f| (f.test.as_str(), f.execution.as_str()))
            .collect();
        assert_eq!(l, [("T-1", "E-2"), ("T-3", "E-1")]);
    }
}
