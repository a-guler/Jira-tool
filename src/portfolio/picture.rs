//! The general picture: figures per product, project and capability group. Single issues are
//! counted here, not listed.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::views::{verified, verified_need, Index, World};
use super::Item;
use crate::lead::Facts;
use crate::release::failed;

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

impl World {
    /// How the tests of what an item needs (`needs`; the tests of the products count too) or of
    /// what it offers went: by result.
    pub(super) fn tested(&self, i: &Item, needs: bool) -> Value {
        let mut n: BTreeMap<&str, usize> = ["passed", "failed", "repeat", "not_run", "no_test"]
            .map(|s| (s, 0))
            .into();
        let Some(side) = self.side(&i.id) else {
            return json!(n);
        };
        let all = if needs {
            self.needs(&i.id)
        } else {
            self.offers(&i.id)
        };
        for a in all {
            let how = match needs {
                true => verified_need(a, &self.stands(&i.id, a, None), side),
                false => verified(a.tests.iter(), side),
            };
            *n.entry(how).or_default() += 1;
        }
        json!(n)
    }

    /// What was read of an item that says how it stands; none before it was read.
    pub fn facts(&self, id: &str) -> Option<Facts> {
        let side = self.side(id)?;
        let open = |kind: &str| {
            let all = side.abilities.iter().flat_map(|a| &a.issues);
            let of = all.chain(&side.loose).filter(|t| t.open && t.kind == kind);
            of.map(|t| &t.key).collect::<BTreeSet<_>>().len()
        };
        // the executions of a Jira project hold the tests of all its parts: only those of this one
        let part = self.map.item(id).is_some_and(|i| !i.components.is_empty());
        let mine: BTreeSet<&String> = side.abilities.iter().flat_map(|a| &a.tests).collect();
        let ran = side
            .results
            .iter()
            .filter(|(t, _)| !part || mine.contains(t));
        let ran: Vec<_> = ran.map(|(_, r)| r).collect();
        Some(Facts {
            stories: side.abilities.len(),
            with_test: side
                .abilities
                .iter()
                .filter(|a| !a.tests.is_empty())
                .count(),
            ran: ran.len(),
            failed: ran.iter().filter(|r| failed(&r.status)).count(),
            open_ncrs: open("ncr"),
            open_bugs: open("bug"),
            critical: {
                let all = side.abilities.iter().flat_map(|a| &a.issues);
                let of = all.chain(&side.loose).filter(|t| t.open && t.critical);
                of.map(|t| &t.key).collect::<BTreeSet<_>>().len()
            },
            read_at: side.read_at.clone(),
        })
    }

    /// The capability groups of an item that others use, with the number of projects per group.
    pub(super) fn groups_in_short(&self, i: &Item, index: &Index) -> Vec<Value> {
        let all = self.product_groups(i, index);
        let short = |g: &Value| {
            let by = g["by"].as_object();
            json!({
                "name": g["name"], "what": g["what"], "total": g["total"], "used": g["used"],
                "coming": g["coming"],
                "tested": g["tested"], "failed": g["failed"], "open": g["open"],
                "troubled": g["troubled"],
                "users": by.map_or(0, |b| b.len()),
            })
        };
        list(&all["groups"]).map(short).collect()
    }
}

#[derive(Default)]
struct Reach<'a> {
    name: &'a str,
    capabilities: usize,
    ncrs: BTreeSet<&'a str>,
    bugs: BTreeSet<&'a str>,
    failed: BTreeSet<&'a str>,
    changed: usize,
    no_fix: usize,
    /// How many of these capabilities are in a group, and used by a project
    groups: BTreeMap<&'a str, usize>,
    projects: BTreeMap<&'a str, usize>,
}

/// Of the rows of `World::impact`: per product how much of it has problems, of which kind, and
/// which projects they reach. The ones that reach most come first.
pub(super) fn reach(rows: &[Value]) -> Vec<Value> {
    let mut by: BTreeMap<&str, Reach> = BTreeMap::new();
    for r in rows {
        let p = by.entry(text(&r["item"])).or_default();
        p.name = text(&r["name"]);
        p.capabilities += 1;
        for t in list(&r["issues"]) {
            match text(&t["kind"]) {
                "ncr" => p.ncrs.insert(text(&t["key"])),
                _ => p.bugs.insert(text(&t["key"])),
            };
        }
        p.failed.extend(list(&r["failed"]).map(|t| text(&t["key"])));
        p.changed += usize::from(r["changed"] == true);
        let late = |a: &Value| list(&a["without_fix"]).next().is_some();
        p.no_fix += usize::from(list(&r["affected"]).any(late));
        *p.groups.entry(text(&r["area"])).or_default() += 1;
        for a in list(&r["affected"]) {
            *p.projects.entry(text(&a["id"])).or_default() += 1;
        }
    }
    let mut out: Vec<(&str, Reach)> = by.into_iter().collect();
    out.sort_by_key(|(_, p)| std::cmp::Reverse((p.projects.len(), p.capabilities)));
    out.into_iter()
        .map(|(id, p)| {
            let mut groups: Vec<(&str, usize)> = p.groups.into_iter().collect();
            // what is in no group comes last
            groups.sort_by_key(|(name, n)| (name.is_empty(), std::cmp::Reverse(*n)));
            json!({
                "item": id, "name": p.name, "capabilities": p.capabilities,
                "ncrs": p.ncrs.len(), "bugs": p.bugs.len(), "failed": p.failed.len(),
                "changed": p.changed, "no_fix": p.no_fix, "projects": p.projects,
                "groups": groups.iter().map(|(name, n)| json!({"name": name, "capabilities": n}))
                    .collect::<Vec<_>>(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problems_are_added_up_per_product() {
        let row = |item: &str, area: &str, issues: Value, failed: Value, who: &[&str]| {
            let who: Vec<Value> = who
                .iter()
                .map(|w| json!({"id": w, "without_fix": []}))
                .collect();
            json!({"item": item, "name": format!("{item} name"), "area": area, "issues": issues,
                "failed": failed, "changed": false, "affected": who})
        };
        let ncr = json!({"key": "N-1", "kind": "ncr"});
        let rows = [
            row("LIB", "Routing", json!([ncr]), json!([]), &["A"]),
            // the same NCR on a second capability is one NCR
            row(
                "MAP",
                "",
                json!([ncr]),
                json!([{"key": "T-1"}]),
                &["A", "B"],
            ),
            row(
                "MAP",
                "Layers",
                json!([ncr, {"key": "B-1", "kind": "bug"}]),
                json!([]),
                &["B"],
            ),
        ];
        let out = reach(&rows);
        assert_eq!(out.len(), 2);
        let map = &out[0];
        assert_eq!(map["name"], "MAP name");
        assert_eq!(map["capabilities"], 2);
        assert_eq!(
            (&map["ncrs"], &map["bugs"], &map["failed"]),
            (&json!(1), &json!(1), &json!(1))
        );
        assert_eq!(map["projects"], json!({"A": 1, "B": 2}));
        // named groups first
        assert_eq!(map["groups"][0]["name"], "Layers");
        assert_eq!(out[1]["item"], "LIB");
    }
}
