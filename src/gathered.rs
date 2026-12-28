//! What the pages of a project gather from several places: the drafts of specifications and
//! missing stories, beside the test drafts that have a table of their own; the questions that are
//! open; and a search in all documents.
use anyhow::Result;
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::dates::Day;
use crate::specplan::{live, ready, Plan};
use crate::standards::plain;

/// Matches of a search that are listed.
const MOST_HITS: usize = 60;

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

/// The words of a value, to search in.
fn words_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(l) => l.iter().map(words_of).collect::<Vec<_>>().join(" "),
        Value::Object(o) => o.values().map(words_of).collect::<Vec<_>>().join(" "),
        _ => String::new(),
    }
}

/// The states of a plan as the test drafts call them.
fn status(s: &str) -> &str {
    match s {
        "created" => "published",
        other => other,
    }
}

/// The written stories and tests of a specification's plan, as rows of a list.
fn plan_rows(p: &Plan) -> Vec<Value> {
    let name = |id: &str| match p.story(id) {
        Some(s) if !s.summary.is_empty() => s.summary.clone(),
        Some(s) => s.title.clone(),
        None => p.known.get(id).cloned().unwrap_or_default(),
    };
    let stories = p.stories.iter().filter(|s| s.status != "planned");
    let stories = stories.map(|s| {
        let tests = p.tests.iter().filter(|t| t.stories.contains(&s.id));
        json!({
            "id": s.id, "kind": "story", "status": status(&s.status), "title": name(&s.id),
            "reqs": s.reqs, "criteria": s.criteria.len(), "questions": s.questions.len(),
            "tests": tests.filter(|t| t.kind == "story" && p.wanted(t)).count(),
            "checks": s.checks.len(), "warnings": s.warnings.len(), "error": s.error,
            "key": s.jira_key, "text": words_of(&json!([s.user_story, s.description, s.criteria])),
        })
    });
    // the tests of a rejected story wait for nothing; one that was created is a test draft, too
    let tests = p.tests.iter().filter(|t| match t.status.as_str() {
        "rejected" => true,
        "created" => t.draft.is_none(),
        _ => p.wanted(t),
    });
    let tests = tests.map(|t| {
        let of: Vec<String> = t.stories.iter().map(|s| name(s)).collect();
        json!({
            "id": t.id, "kind": if t.kind == "e2e" { "e2e" } else { "test" },
            "status": status(&t.status), "title": t.test.title, "reqs": t.reqs, "stories": of,
            "type": t.test.test_type, "priority": t.test.priority, "steps": t.test.steps.len(),
            "similar": t.similar.is_some(), "warnings": t.warnings.len(), "error": t.error,
            "key": t.jira_key, "text": words_of(&json!([t.goal, t.test.preconditions, t.test.steps])),
        })
    });
    stories.chain(tests).collect()
}

/// A missing story that was drafted, as a row of the list.
fn gap_row(g: &Value) -> Option<Value> {
    let status = match (field(g, "status"), g["draft"].is_object()) {
        ("drafted", _) => "draft",
        ("published", _) => "published",
        ("dismissed", true) => "rejected",
        _ => return None,
    };
    let (d, keys) = (&g["draft"], g["evidence"].as_array().into_iter().flatten());
    let keys: Vec<&str> = keys.map(|e| field(e, "key")).collect();
    let title = match field(d, "summary") {
        "" => field(g, "title"),
        s => s,
    };
    Some(json!({
        "id": g["id"], "kind": "story", "status": status, "title": title, "source": g["source"],
        "category": g["category"], "keys": keys, "epic": g["epic"], "key": g["jira_key"],
        "criteria": len(&d["criteria"]), "questions": len(&d["questions"]),
        "checks": len(&d["checks"]), "text": words_of(&json!([g["title"], g["behaviour"], d])),
    }))
}

impl Analyzer {
    /// The drafts that are not in the table of test drafts: the stories and tests of the
    /// specifications, and the missing stories that were drafted.
    pub fn other_drafts(&self, project: &str) -> Result<Value> {
        let mut specs = vec![];
        for d in self.spec_docs(project)? {
            let p = self.spec_plan(project, field(&d, "id"))?;
            let items = plan_rows(&p);
            if items.is_empty() {
                continue;
            }
            let r = ready(&p, usize::MAX);
            specs.push(json!({
                "id": d["id"], "name": d["name"], "items": items,
                "ready": r.stories.len() + r.tests.len(),
            }));
        }
        let gaps = self.missing_stories(project)?.unwrap_or_default();
        let gaps = gaps["gaps"].as_array().into_iter().flatten();
        let gaps: Vec<Value> = gaps.filter_map(gap_row).collect();
        Ok(json!({ "specs": specs, "gaps": gaps }))
    }

    /// How many of them wait for a review: (stories, tests).
    pub fn other_drafts_open(&self, project: &str) -> Result<(usize, usize)> {
        let (mut stories, mut tests) = (0, 0);
        for d in self.spec_docs(project)? {
            let p = self.spec_plan(project, field(&d, "id"))?;
            stories += p.stories.iter().filter(|s| s.status == "draft").count();
            let its = p.tests.iter().filter(|t| t.status == "draft");
            tests += its.filter(|t| p.wanted(t)).count();
        }
        let gaps = self.missing_stories(project)?.unwrap_or_default();
        let gaps = gaps["gaps"].as_array().into_iter().flatten();
        stories += gaps.filter(|g| g["status"] == "drafted").count();
        Ok((stories, tests))
    }

    /// The questions the documents of a project leave open. Those about the project itself are
    /// part of its knowledge ([`crate::knowledge`]).
    pub fn document_questions(&self, project: &str) -> Result<Value> {
        let mut out = vec![];
        for s in self.store.all_standards()? {
            let u = self.store.the_use(project, &s.id)?;
            let open = u.questions.iter().filter(|q| q.answer.is_empty());
            let open: Vec<Value> = open
                .map(|q| json!({"id": q.id, "item": q.item, "at": q.at, "text": q.text}))
                .collect();
            if u.replaced.is_empty() && !open.is_empty() {
                out.push(
                    json!({"kind": "standard", "id": s.id, "name": s.name, "questions": open}),
                );
            }
        }
        for d in self.spec_docs(project)? {
            let p = self.spec_plan(project, field(&d, "id"))?;
            let its = p.stories.iter();
            let its = its.filter(|s| live(&s.status) && s.status != "created");
            let open: Vec<Value> = its
                .flat_map(|s| {
                    let title = if s.summary.is_empty() {
                        &s.title
                    } else {
                        &s.summary
                    };
                    let of = s.questions.iter();
                    of.map(move |q| json!({"story": s.id, "at": title, "text": q}))
                })
                .collect();
            if !open.is_empty() {
                out.push(
                    json!({"kind": "spec", "id": d["id"], "name": d["name"], "questions": open}),
                );
            }
        }
        Ok(json!(out))
    }

    /// The requirements and clauses with all words of `q`, in the documents of a project.
    pub fn search_documents(&self, project: &str, q: &str, today: Day) -> Result<Value> {
        let words: Vec<String> = plain(q).split_whitespace().map(String::from).collect();
        let (mut hits, mut total) = (vec![], 0);
        if words.is_empty() {
            return Ok(json!({"hits": hits, "total": total}));
        }
        for d in self.spec_docs(project)? {
            for r in d["requirements"].as_array().into_iter().flatten() {
                let (id, text) = (field(r, "id"), field(r, "text"));
                let all = plain(&format!("{id} {} {text}", field(r, "section")));
                if !words.iter().all(|w| all.contains(w)) {
                    continue;
                }
                total += 1;
                if hits.len() < MOST_HITS {
                    hits.push(json!({"kind": "spec", "doc": d["id"], "name": d["name"], "at": id, "text": text}));
                }
            }
        }
        for s in self.standards_in_use(project, today)? {
            let found = self.store.search_standard(&s.id, q, project)?;
            total += found["total"].as_u64().unwrap_or(0) as usize;
            for h in found["hits"].as_array().into_iter().flatten() {
                if hits.len() < MOST_HITS {
                    let at = format!("{} {}", field(h, "number"), field(h, "title"));
                    hits.push(
                        json!({"kind": "standard", "doc": s.id, "name": s.name, "at": at.trim(),
                        "text": h["text"], "chapter": h["chapter"], "item": h["id"]}),
                    );
                }
            }
        }
        Ok(json!({"hits": hits, "total": total}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_is_listed_with_the_words_of_the_test_drafts() {
        let test = |id: &str, status: &str, story: &str| {
            json!({"id": id, "kind": "story", "stories": [story], "status": status, "draft": null,
                   "test": {"title": format!("Test {id}"), "covers": "", "steps": [{"action": "Open the map", "expected": "It is shown"}]}})
        };
        let mut sent = test("t3", "created", "s1");
        sent["draft"] = json!(7);
        let p: Plan = serde_json::from_value(json!({
            "stories": [
                {"id": "s1", "title": "Areas", "summary": "Show areas", "status": "approved", "questions": ["Which ones?"]},
                {"id": "s2", "title": "Lines", "status": "rejected"},
                {"id": "s3", "title": "Points", "status": "planned"},
            ],
            "tests": [test("t1", "draft", "s1"), test("t2", "draft", "s2"), sent],
        }))
        .unwrap();
        let rows = plan_rows(&p);
        let got: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|r| (field(r, "id"), field(r, "status"), field(r, "title")))
            .collect();
        // one that is not written yet, the test of a rejected story and the one that is a test
        // draft already are not listed
        assert_eq!(
            got,
            [
                ("s1", "approved", "Show areas"),
                ("s2", "rejected", "Lines"),
                ("t1", "draft", "Test t1"),
            ]
        );
        assert_eq!(
            (&rows[0]["questions"], &rows[0]["tests"]),
            (&json!(1), &json!(2))
        );
        assert_eq!(rows[2]["stories"], json!(["Show areas"]));
        assert!(field(&rows[2], "text").contains("Open the map"));
    }

    #[test]
    fn a_missing_story_is_listed_once_it_is_drafted() {
        let g = |status: &str, draft: Value| json!({"id": "g1", "title": "Undo", "status": status, "draft": draft});
        let d =
            json!({"summary": "Undo the last step", "criteria": [{"text": "a"}, {"text": "b"}]});
        assert!(gap_row(&g("open", Value::Null)).is_none());
        assert!(gap_row(&g("dismissed", Value::Null)).is_none());
        let r = gap_row(&g("drafted", d.clone())).unwrap();
        assert_eq!(
            (&r["status"], &r["title"]),
            (&json!("draft"), &json!("Undo the last step"))
        );
        assert_eq!(r["criteria"], 2);
        assert_eq!(gap_row(&g("dismissed", d)).unwrap()["status"], "rejected");
    }
}
