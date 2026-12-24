//! Baselines: how a project stood at a milestone, frozen, and what changed since. Kept by the
//! app; nothing is written to Jira.
use std::collections::HashMap;

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::views::World;
use super::{rank, CHECK, LATER, OPEN, OWN, UNFINISHED};
use crate::analyzer::Analyzer;
use crate::store::Store;

/// So many are kept of a project.
const MOST: usize = 30;
const MAX_NAME: usize = 100;

/// A requirement as it stood then.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Frozen {
    id: String,
    key: String,
    text: String,
    area: String,
    /// Its key is one of Jira
    jira: bool,
    /// Of all of its text
    hash: String,
    /// The result of the comparison, the delta, its type and how far it was
    status: String,
    delta: String,
    kind: String,
    state: String,
    verified: String,
}

/// What is shown of a baseline without opening it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Head {
    id: String,
    name: String,
    created_at: String,
    requirements: usize,
    /// The products and the versions of them that were in use
    products: Vec<(String, String)>,
}

fn list_key(item: &str) -> String {
    format!("portfolio:baselines:{item}")
}
fn key(item: &str, id: &str) -> String {
    format!("portfolio:baseline:{item}:{id}")
}

fn heads(store: &Store, item: &str) -> Result<Vec<Head>> {
    Ok(store
        .get_setting(&list_key(item))?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

impl World {
    /// The requirements of an item as they stand now.
    fn frozen(&self, id: &str) -> Result<Vec<Frozen>> {
        let hashes: HashMap<&str, &str> = self
            .needs(id)
            .iter()
            .map(|n| (n.id.as_str(), n.hash.as_str()))
            .collect();
        let v = self.needs_view(id, None)?;
        let row = |n: &Value| {
            let id = text(&n["id"]);
            Frozen {
                hash: hashes.get(id.as_str()).map_or("", |h| h).to_string(),
                id,
                key: text(&n["key"]),
                text: text(&n["text"]),
                area: text(&n["area"]),
                jira: n["jira"] == true,
                status: text(&n["status"]),
                delta: text(&n["delta"]),
                kind: text(&n["kind"]),
                state: text(&n["state"]),
                verified: text(&n["verified"]),
            }
        };
        Ok(v["needs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(row)
            .collect())
    }
}

/// 1: better, -1: worse, 0: other or the same. What only the project has, and what was not judged,
/// is neither.
fn result_moved(a: &str, b: &str) -> i8 {
    let judged = |s: &str| ![CHECK, OPEN, OWN].contains(&s);
    match judged(a) && judged(b) {
        true => (rank(b) as i8 - rank(a) as i8).signum(),
        false => 0,
    }
}
fn test_moved(a: &str, b: &str) -> i8 {
    let of = |s: &str| match s {
        "passed" => 2,
        "failed" => 0,
        _ => 1,
    };
    i8::signum(of(b) - of(a))
}

/// What became of the requirements `then`: one row for each that changed. A requirement is found
/// by its ID; one of a document that was imported again also by its text.
fn changes(then: &[Frozen], now: &[Frozen]) -> Vec<Value> {
    let by_id: HashMap<&str, usize> = now
        .iter()
        .enumerate()
        .map(|(n, x)| (x.id.as_str(), n))
        .collect();
    let mut taken = vec![false; now.len()];
    let mut of: Vec<Option<usize>> = then
        .iter()
        .map(|x| by_id.get(x.id.as_str()).copied())
        .collect();
    of.iter().flatten().for_each(|n| taken[*n] = true);
    for (x, found) in then.iter().zip(&mut of).filter(|(_, f)| f.is_none()) {
        let same = |y: &Frozen| !y.jira && !x.jira && !y.hash.is_empty() && y.hash == x.hash;
        *found = (0..now.len()).find(|n| !taken[*n] && same(&now[*n]));
        if let Some(n) = found {
            taken[*n] = true;
        }
    }
    let mut out = Vec::new();
    for (x, found) in then.iter().zip(of) {
        let row = |y: &Frozen, change: &str| {
            json!({
                "id": y.id, "key": y.key, "text": y.text, "area": y.area, "jira": y.jira,
                "change": change, "status": y.status, "delta": y.delta, "kind": y.kind,
                "verified": y.verified, "state": y.state,
            })
        };
        let Some(n) = found else {
            out.push(row(x, "removed"));
            continue;
        };
        let y = &now[n];
        let mut r = row(y, "changed");
        let mut any = false;
        let mut differs = |field: &str, a: &str, b: &str| {
            if a != b {
                any = true;
                r["was"][field] = json!(a);
            }
        };
        differs("text", &x.text, &y.text);
        // baselines made before 0.95 say "later" of what is not finished as well
        let one = x.status == LATER && y.status == UNFINISHED;
        differs("status", &x.status, if one { &x.status } else { &y.status });
        differs("verified", &x.verified, &y.verified);
        // another wording of the same delta by the AI is no change where the text is the same
        if (x.status == y.status || one) && x.hash != y.hash {
            differs("delta", &x.delta, &y.delta);
        }
        if !x.state.is_empty() && !y.state.is_empty() {
            differs("state", &x.state, &y.state);
        }
        let reworded = x.hash != y.hash;
        if any || reworded {
            r["reworded"] = json!(reworded);
            r["result"] = json!(if one {
                0
            } else {
                result_moved(&x.status, &y.status)
            });
            r["tests"] = json!(test_moved(&x.verified, &y.verified));
            out.push(r);
        }
    }
    for (y, _) in now.iter().zip(&taken).filter(|(_, t)| !**t) {
        out.push(json!({
            "id": y.id, "key": y.key, "text": y.text, "area": y.area, "jira": y.jira,
            "change": "new", "status": y.status, "delta": y.delta, "kind": y.kind,
            "verified": y.verified, "state": y.state,
        }));
    }
    out
}

/// The figures of a project at one time.
fn figures(all: &[Frozen]) -> Value {
    let n = |f: &dyn Fn(&Frozen) -> bool| all.iter().filter(|x| f(x)).count();
    let mut v = super::tally(all.iter().map(|x| x.status.as_str()));
    v["open_deltas"] = json!(n(&|x| x.state == "open" || x.state == "implemented"));
    v["passed"] = json!(n(&|x| x.verified == "passed"));
    v["failed"] = json!(n(&|x| x.verified == "failed"));
    v
}

impl Analyzer {
    /// The baselines of a project, newest first.
    pub fn baselines(&self, item: &str) -> Result<Value> {
        let mut all = heads(&self.store, item)?;
        all.reverse();
        Ok(json!(all))
    }

    /// Freeze how the project `item` stands now.
    pub fn save_baseline(&self, w: &World, item: &str, name: &str) -> Result<Value> {
        let name: String = name.trim().chars().take(MAX_NAME).collect();
        if name.is_empty() {
            bail!("a baseline needs a name");
        }
        let all = w.frozen(item)?;
        if all.is_empty() {
            bail!("the project has no requirements yet: read it from Jira first");
        }
        let before = heads(&self.store, item)?;
        if before.iter().any(|h| h.name.eq_ignore_ascii_case(&name)) {
            bail!("a baseline with this name exists already");
        }
        if before.len() >= MOST {
            bail!("a project can have {MOST} baselines: delete one first");
        }
        let last = before.iter().filter_map(|h| h.id.parse::<u64>().ok()).max();
        let uses = w.map.relations.iter().filter(|r| r.from == item);
        let named = |id: &str| w.map.item(id).map_or(id.to_string(), |i| i.name.clone());
        let head = Head {
            id: (last.unwrap_or(0) + 1).to_string(),
            name,
            created_at: crate::dates::stamp(),
            requirements: all.len(),
            products: uses.map(|r| (named(&r.to), r.version.clone())).collect(),
        };
        self.store.put_setting(&key(item, &head.id), &json!(all))?;
        self.store.change_setting(&list_key(item), |old| {
            let mut l: Vec<Head> = old
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            l.push(head.clone());
            Ok(json!(l))
        })?;
        Ok(json!(head))
    }

    pub fn delete_baseline(&self, item: &str, id: &str) -> Result<()> {
        if !heads(&self.store, item)?.iter().any(|h| h.id == id) {
            bail!("no baseline {id}");
        }
        self.store.change_setting(&list_key(item), |old| {
            let mut l: Vec<Head> = old
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            l.retain(|h| h.id != id);
            Ok(json!(l))
        })?;
        self.store.delete_setting(&key(item, id))
    }

    /// What changed in a project since a baseline.
    pub fn since_baseline(&self, w: &World, item: &str, id: &str) -> Result<Value> {
        let all = heads(&self.store, item)?;
        let head = all
            .iter()
            .find(|h| h.id == id)
            .ok_or_else(|| anyhow!("no baseline {id}"))?;
        let then: Vec<Frozen> = self
            .store
            .get_setting(&key(item, id))?
            .and_then(|v| serde_json::from_value(v).ok())
            .ok_or_else(|| anyhow!("no baseline {id}"))?;
        let now = w.frozen(item)?;
        let rows = changes(&then, &now);
        let n = |f: &dyn Fn(&Value) -> bool| rows.iter().filter(|r| f(r)).count();
        let uses = w.map.relations.iter().filter(|r| r.from == item);
        let named = |id: &str| w.map.item(id).map_or(id.to_string(), |i| i.name.clone());
        let products: Vec<(String, String)> =
            uses.map(|r| (named(&r.to), r.version.clone())).collect();
        Ok(json!({
            "baseline": head,
            "products": products,
            "then": figures(&then), "now": figures(&now),
            "counts": {
                "new": n(&|r| r["change"] == "new"),
                "removed": n(&|r| r["change"] == "removed"),
                "reworded": n(&|r| r["reworded"] == true),
                "better": n(&|r| r["result"] == 1),
                "worse": n(&|r| r["result"] == -1),
                "tests_better": n(&|r| r["tests"] == 1),
                "tests_worse": n(&|r| r["tests"] == -1),
            },
            "rows": rows,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn need(id: &str, hash: &str, status: &str, verified: &str) -> Frozen {
        Frozen {
            id: id.into(),
            key: id.into(),
            text: format!("Requirement {hash}"),
            hash: hash.into(),
            jira: !id.contains('/'),
            status: status.into(),
            verified: verified.into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_what_changed_is_listed() {
        let then = [
            need("A-1", "a", "covered", "passed"),
            need("A-2", "b", "missing", "no_test"),
            need("A-3", "c", "covered", "passed"),
            need("A-4", "d", "covered", "passed"),
            need("A-5", "e", "check", "no_test"),
        ];
        let now = [
            need("A-1", "a", "covered", "passed"),
            need("A-2", "b", "partial", "not_run"),
            need("A-3", "x", "covered", "failed"),
            need("A-5", "e", "covered", "no_test"),
            need("A-6", "f", "open", "no_test"),
        ];
        let rows = changes(&then, &now);
        let of = |id: &str| rows.iter().find(|r| r["id"] == id);
        assert!(of("A-1").is_none());
        let r = of("A-2").unwrap();
        // no test and not run are alike: nothing failed, nothing passed
        assert_eq!((&r["result"], &r["tests"]), (&json!(1), &json!(0)));
        assert_eq!(r["was"]["status"], "missing");
        let r = of("A-3").unwrap();
        assert_eq!((&r["reworded"], &r["tests"]), (&json!(true), &json!(-1)));
        assert_eq!(r["was"]["text"], "Requirement c");
        assert_eq!(of("A-4").unwrap()["change"], "removed");
        // judged only now: a result, but no better one
        assert_eq!(of("A-5").unwrap()["result"], 0);
        assert_eq!(of("A-6").unwrap()["change"], "new");
    }

    #[test]
    fn requirements_of_a_document_imported_again_are_the_same_ones() {
        let then = [need("doc1/R-1", "a", "covered", "passed")];
        let now = [
            need("doc2/R-1", "a", "covered", "passed"),
            need("doc2/R-2", "b", "open", "no_test"),
        ];
        let rows = changes(&then, &now);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (&rows[0]["id"], &rows[0]["change"]),
            (&json!("doc2/R-2"), &json!("new"))
        );
    }
}
