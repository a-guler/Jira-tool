//! Families: products or projects of the same kind in several variants (web and desktop). What
//! all of them can do, what differs, what only one of them has, and which tests and problems of
//! one variant concern the others as well.
//!
//! The variants are compared with the first one (by id, so that the order on the page does not
//! matter), and what that one does not have is matched among the others. The view shows all
//! variants alike.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::compare::Match;
use super::read::{Ability, Side, Trouble};
use super::views::{verified, World};
use super::{pair, Item, Map, Relation, CHECK, COVERED, LATER, OPEN, OWN, PARTIAL};
use crate::release::failed;

/// Words that tell variants apart: names that are the same without them may be a family.
const VARIANT_WORDS: [&str; 34] = [
    "web",
    "desktop",
    "mobile",
    "android",
    "ios",
    "iphone",
    "ipad",
    "tablet",
    "windows",
    "linux",
    "macos",
    "mac",
    "server",
    "client",
    "cloud",
    "embedded",
    "lite",
    "pro",
    "app",
    "application",
    "version",
    "edition",
    "variant",
    "online",
    "offline",
    "masaüstü",
    "mobil",
    "sunucu",
    "istemci",
    "bulut",
    "gömülü",
    "uygulaması",
    "sürümü",
    "uygulama",
];

/// A name that several items have in common.
#[derive(Clone, Debug, PartialEq)]
pub struct Family {
    pub name: String,
    /// At least two, by id
    pub items: Vec<Item>,
}

impl Family {
    /// What is kept of it, next to the products': "~name".
    pub fn key(&self) -> String {
        format!("~{}", self.name.to_lowercase())
    }

    /// The variants with the one they are compared with.
    pub fn relations(&self) -> Vec<Relation> {
        let to = &self.items[0].id;
        let variant = |i: &Item| Relation {
            from: i.id.clone(),
            to: to.clone(),
            kind: "variant".into(),
            version: String::new(),
        };
        self.items.iter().skip(1).map(variant).collect()
    }
}

impl Map {
    /// The families with at least two variants.
    pub fn families(&self) -> Vec<Family> {
        let mut by: BTreeMap<String, Family> = BTreeMap::new();
        for i in self.items.iter().filter(|i| !i.family.is_empty()) {
            let f = by.entry(i.family.to_lowercase()).or_insert_with(|| Family {
                name: i.family.clone(),
                items: vec![],
            });
            f.items.push(i.clone());
        }
        let mut out: Vec<Family> = by.into_values().filter(|f| f.items.len() > 1).collect();
        for f in &mut out {
            f.items.sort_by(|a, b| a.id.cmp(&b.id));
        }
        out
    }

    pub fn family(&self, name: &str) -> Option<Family> {
        let name = name.trim().to_lowercase();
        let all = self.families();
        all.into_iter().find(|f| f.name.to_lowercase() == name)
    }

    pub(crate) fn variants(&self) -> Vec<Relation> {
        self.families().iter().flat_map(Family::relations).collect()
    }
}

/// The name without the words that tell variants apart; none when nothing else is left.
fn common_name(name: &str) -> Option<String> {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let kept: Vec<&str> = words
        .iter()
        .copied()
        .filter(|w| !VARIANT_WORDS.contains(&w.to_lowercase().as_str()))
        .collect();
    (!kept.is_empty()).then(|| kept.join(" "))
}

/// A story of a variant in a row of the family.
struct Has<'a> {
    of: &'a Ability,
    /// covered: the same as the others', partial: it differs, own: it is about the platform of
    /// this variant, open: not compared
    status: &'static str,
    delta: &'a str,
    manual: bool,
}

/// The same capability in the variants, in their order.
struct Row<'a> {
    cells: Vec<Vec<Has<'a>>>,
}

impl Row<'_> {
    fn variants(&self) -> usize {
        self.cells.iter().filter(|c| !c.is_empty()).count()
    }

    fn state(&self, compared: bool) -> &'static str {
        let mut all = self.cells.iter().flatten();
        let n = self.variants();
        match () {
            _ if all.clone().any(|h| h.status == OPEN) || (n == 1 && !compared) => OPEN,
            _ if n == 1 && all.any(|h| h.status == OWN) => OWN,
            _ if n == 1 => "only",
            _ if n < self.cells.len() => "some",
            _ if all.any(|h| h.status == PARTIAL) => "differs",
            _ => "common",
        }
    }
}

/// The same capability in other variants: by item and story.
pub(super) type Twins<'a> = HashMap<(String, &'a str), Vec<(String, &'a Ability)>>;

impl World {
    fn rows_of(&self, f: &Family) -> Vec<Row<'_>> {
        let count = f.items.len();
        let empty = || (0..count).map(|_| Vec::new()).collect::<Vec<_>>();
        let mut rows: Vec<Row> = Vec::new();
        let mut place: HashMap<&str, usize> = HashMap::new();
        for c in self.offers(&f.items[0].id) {
            let mut cells = empty();
            cells[0].push(Has {
                of: c,
                status: COVERED,
                delta: "",
                manual: false,
            });
            place.insert(&c.id, rows.len());
            rows.push(Row { cells });
        }
        // what the first one does not have: a row of its own, or one of several variants
        let mut rest: HashMap<String, (usize, Has)> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for (k, r) in f.relations().iter().enumerate() {
            let known = self.fit(r);
            for n in self.offers(&r.from) {
                let hit = known.and_then(|x| x.needs.get(&n.id));
                let check = hit.is_some_and(|m| m.standing() == CHECK);
                let has = |status| Has {
                    of: n,
                    status,
                    delta: hit.map_or("", |m| m.delta.as_str()),
                    manual: hit.is_some_and(|m| m.how == "manual"),
                };
                let caps = hit.into_iter().filter(|_| !check);
                let caps = caps.flat_map(|m| m.caps.keys());
                let at: BTreeSet<usize> = caps
                    .filter_map(|c| place.get(c.as_str()).copied())
                    .collect();
                let status = match hit.map(Match::standing) {
                    Some(CHECK) => OPEN,
                    Some(COVERED | LATER) => COVERED,
                    Some(PARTIAL) => PARTIAL,
                    Some(OWN) => OWN,
                    Some(_) => COVERED,
                    None => OPEN,
                };
                for i in &at {
                    rows[*i].cells[k + 1].push(has(status));
                }
                if at.is_empty() {
                    let id = pair(&r.from, &n.id);
                    // it differed from a story that is gone: there is nothing to differ from
                    let status = if status == PARTIAL { COVERED } else { status };
                    order.push(id.clone());
                    rest.insert(id, (k + 1, has(status)));
                }
            }
        }
        let groups = self.asks.get(&f.key());
        let group_of: HashMap<&str, usize> = groups
            .into_iter()
            .flatten()
            .enumerate()
            .flat_map(|(n, g)| g.iter().map(move |id| (id.as_str(), n)))
            .collect();
        let mut of_group: HashMap<usize, usize> = HashMap::new();
        for id in &order {
            let Some((k, has)) = rest.remove(id) else {
                continue;
            };
            let group = group_of.get(id.as_str()).copied();
            let row = match group.and_then(|g| of_group.get(&g)) {
                Some(row) => *row,
                None => {
                    rows.push(Row { cells: empty() });
                    if let Some(g) = group {
                        of_group.insert(g, rows.len() - 1);
                    }
                    rows.len() - 1
                }
            };
            rows[row].cells[k].push(has);
        }
        rows
    }

    /// Every variant was compared with the first one.
    fn compared(&self, f: &Family) -> bool {
        f.relations().iter().all(|r| self.fit(r).is_some())
    }

    pub fn family_view(&self, name: &str) -> Result<Value> {
        let f = self.map.family(name);
        let f = f.ok_or_else(|| anyhow!("no item in several variants is named {name}"))?;
        let (none, compared) = (Side::default(), self.compared(&f));
        let sides: Vec<&Side> = f
            .items
            .iter()
            .map(|i| self.sides.get(&i.id).unwrap_or(&none))
            .collect();
        let mut counts: BTreeMap<&str, usize> = [
            "common", "differs", "some", "only", OWN, OPEN, "total", "take", "issues",
        ]
        .into_iter()
        .map(|s| (s, 0))
        .collect();
        let mut summaries: BTreeMap<&str, &str> = BTreeMap::new();
        let mut take_of: Vec<BTreeSet<&str>> = vec![BTreeSet::new(); f.items.len()];
        let mut own: Vec<usize> = vec![0; f.items.len()];
        let rows = self.rows_of(&f);
        let mut out: Vec<Value> = Vec::new();
        for row in &rows {
            let state = row.state(compared);
            *counts.entry(state).or_default() += 1;
            *counts.entry("total").or_default() += 1;
            let shared = row.variants() > 1;
            let tests: Vec<BTreeSet<&String>> = row
                .cells
                .iter()
                .map(|c| c.iter().flat_map(|h| &h.of.tests).collect())
                .collect();
            let mut cells = Vec::new();
            let (mut to_take, mut found) = (false, Vec::new());
            for (k, cell) in row.cells.iter().enumerate() {
                if cell.is_empty() {
                    cells.push(Value::Null);
                    continue;
                }
                if state == "only" {
                    own[k] += 1;
                }
                let others: BTreeSet<&String> = tests
                    .iter()
                    .enumerate()
                    .filter(|(o, _)| *o != k)
                    .flat_map(|(_, t)| t.iter().copied())
                    .collect();
                // tests of other variants that were run in this one's test executions
                let here: Vec<&String> = others
                    .iter()
                    .copied()
                    .filter(|t| sides[k].ran_here(t).is_some())
                    .collect();
                let take: Vec<&String> = match tests[k].is_empty() && here.is_empty() {
                    true => others.iter().copied().collect(),
                    false => vec![],
                };
                to_take |= !take.is_empty();
                for t in &take {
                    let summary = sides.iter().find_map(|s| s.tests.get(*t));
                    summaries.insert(t, summary.map_or("", String::as_str));
                    take_of[k].insert(t);
                }
                let open: BTreeMap<&str, &Trouble> = cell
                    .iter()
                    .flat_map(|h| &h.of.issues)
                    .filter(|t| t.open)
                    .map(|t| (t.key.as_str(), t))
                    .collect();
                let bad: Vec<&&String> = tests[k]
                    .iter()
                    .filter(|t| sides[k].results.get(**t).is_some_and(|r| failed(&r.status)))
                    .collect();
                for t in open.values() {
                    found.push(
                        json!({"of": k, "key": t.key, "text": t.summary, "kind": t.kind,
                        "severity": t.severity}),
                    );
                }
                for t in bad {
                    found.push(json!({"of": k, "key": t, "text": sides[k].tests.get(*t),
                        "kind": "failed"}));
                }
                cells.push(json!({
                    "differs": cell.iter().any(|h| h.status == PARTIAL),
                    "items": cell.iter().map(|h| json!({
                        "id": h.of.id, "key": h.of.key, "text": h.of.text, "jira": h.of.doc.is_empty(),
                        "status": h.status, "delta": h.delta, "manual": h.manual,
                    })).collect::<Vec<_>>(),
                    "tests": tests[k].len(), "others_run": here.len(), "take": take,
                    "verified": verified(tests[k].iter().copied().chain(here.iter().copied()), sides[k]),
                }));
            }
            if to_take {
                *counts.entry("take").or_default() += 1;
            }
            let concerns_others = shared && !found.is_empty();
            if concerns_others {
                *counts.entry("issues").or_default() += 1;
            }
            let first = row.cells.iter().flatten().next();
            out.push(json!({
                "text": first.map(|h| h.of.text.clone()),
                "area": first.map(|h| h.of.area.clone()),
                "state": state, "cells": cells, "take": to_take,
                "issues": found, "concerns_others": concerns_others,
            }));
        }
        let relations = f.relations();
        let variants: Vec<Value> = f
            .items
            .iter()
            .enumerate()
            .map(|(k, i)| {
                json!({
                    "id": i.id, "name": i.name, "kind": i.kind, "customer": i.customer,
                    "project": i.project, "stories": self.offers(&i.id).len(),
                    "only": own[k], "take": take_of[k],
                })
            })
            .collect();
        Ok(json!({
            "name": f.name, "variants": variants, "rows": out, "counts": counts, "tests": summaries,
            "to_compare": relations.iter().map(|r| self.variants_to_compare(r)).sum::<usize>(),
            "checked_at": relations.iter().filter_map(|r| self.fit(r)).map(|x| x.checked_at.clone()).min(),
        }))
    }

    /// The families for the overview: how much their variants have in common.
    pub(super) fn families(&self) -> Vec<Value> {
        let all = self.map.families();
        all.iter()
            .filter_map(|f| self.family_view(&f.name).ok())
            .map(|mut v| {
                let ids = v["variants"].as_array().into_iter().flatten();
                let ids: Vec<Value> = ids.map(|i| i["id"].clone()).collect();
                json!({"name": v["name"].take(), "items": ids, "counts": v["counts"].take(),
                    "to_compare": v["to_compare"].take(), "checked_at": v["checked_at"].take()})
            })
            .collect()
    }

    /// Items whose names differ only in the words for a variant, and that are in no family yet.
    pub(super) fn family_suggestions(&self) -> Vec<Value> {
        let mut by: BTreeMap<String, (String, Vec<&Item>)> = BTreeMap::new();
        for i in self.map.items.iter().filter(|i| i.family.is_empty()) {
            if let Some(name) = common_name(&i.name) {
                let e = by.entry(name.to_lowercase());
                e.or_insert_with(|| (name, vec![])).1.push(i);
            }
        }
        let known = self.map.families();
        by.into_values()
            .filter(|(name, items)| {
                let more = known.iter().any(|f| f.name.eq_ignore_ascii_case(name));
                (items.len() > 1 || more) && !self.map.dismissed.contains(&pair("~family", name))
            })
            .map(|(name, items)| {
                let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
                json!({"name": name, "items": ids})
            })
            .collect()
    }

    pub(super) fn twins(&self) -> Twins<'_> {
        let mut out: Twins = HashMap::new();
        for f in self.map.families() {
            for row in self.rows_of(&f) {
                if row.variants() < 2 {
                    continue;
                }
                for (k, cell) in row.cells.iter().enumerate() {
                    let others = || {
                        let not_mine = row.cells.iter().enumerate().filter(|(o, _)| *o != k);
                        not_mine.flat_map(|(o, c)| {
                            let id = &f.items[o].id;
                            c.iter().map(|h| (id.clone(), h.of))
                        })
                    };
                    for h in cell {
                        let key = (f.items[k].id.clone(), h.of.id.as_str());
                        out.entry(key).or_default().extend(others());
                    }
                }
            }
        }
        out
    }

    /// Where the variants of an item have the same capability.
    pub(super) fn variants_of(&self, twins: &Twins, id: &str, ability: &str) -> Vec<Value> {
        let mut by: BTreeMap<&str, BTreeMap<&str, &Ability>> = BTreeMap::new();
        for (item, a) in twins.get(&(id.to_string(), ability)).into_iter().flatten() {
            by.entry(item).or_default().insert(&a.id, a);
        }
        let named = |(id, all): (&str, BTreeMap<&str, &Ability>)| {
            let i = self.map.item(id);
            json!({
                "id": id, "name": i.map(|i| i.name.clone()), "customer": i.map(|i| i.customer.clone()),
                "items": all.values().map(|a| json!({
                    "key": a.key, "text": a.text, "jira": a.doc.is_empty(),
                })).collect::<Vec<_>>(),
            })
        };
        by.into_iter().map(named).collect()
    }
}
