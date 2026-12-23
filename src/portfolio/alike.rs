//! Which other projects resemble one, to take over their tests and solutions. Two requirements
//! correspond when they were matched with the same capability of a product, or when no product
//! provides them and the comparison found that they say the same. Neither Jira nor the AI is
//! asked.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::read::Ability;
use super::requests::ALL;
use super::views::{delta_state, verified_need, World};
use super::{pair, CHECK, MISSING, OPEN, OWN, PARTIAL};
use crate::stories::words;

/// Projects that share less than this part of the requirements (%) do not resemble each other.
const LEAST: u64 = 10;
const MOST: usize = 12;

type Words = BTreeSet<String>;

/// A need, and what it can correspond by.
struct Entry<'a> {
    need: &'a Ability,
    status: &'static str,
    delta: &'a str,
    /// "item>capability" of the products, or "#n": a group of the same needs
    marks: Vec<String>,
    words: Words,
}

/// The needs of an item that were compared.
fn entries<'a>(w: &'a World, id: &'a str, groups: &HashMap<&str, usize>) -> Vec<Entry<'a>> {
    let mut out = Vec::new();
    for need in w.needs(id) {
        let mut stands = w.stands(id, need, None);
        stands.retain(|s| !s.relation.makes());
        let whole = w.whole(id, need, &stands);
        if [OPEN, OWN, CHECK].contains(&whole.status) {
            continue;
        }
        let (delta, _) = World::delta(&whole, &stands);
        let caps = stands.iter().flat_map(|s| {
            let to = &s.relation.to;
            s.used().iter().map(move |c| pair(to, &c.id))
        });
        let mut marks: Vec<String> = caps.collect();
        marks.extend(
            groups
                .get(pair(id, &need.id).as_str())
                .map(|n| format!("#{n}")),
        );
        out.push(Entry {
            need,
            status: whole.status,
            delta,
            marks,
            words: words(&format!("{} {delta}", need.text)),
        });
    }
    out
}

fn likeness(a: &Words, b: &Words) -> f32 {
    2.0 * a.intersection(b).count() as f32 / (a.len() + b.len()).max(1) as f32
}

/// For each need of `mine` the one of `theirs` that corresponds: of several, the most similar
/// text, then one with a test.
fn matches<'m, 't, 'a>(
    mine: &'m [Entry<'a>],
    theirs: &'t [Entry<'a>],
) -> Vec<(&'m Entry<'a>, &'t Entry<'a>)> {
    let mut by: HashMap<&str, Vec<&Entry>> = HashMap::new();
    for e in theirs {
        for m in &e.marks {
            by.entry(m).or_default().push(e);
        }
    }
    let best = |e: &'m Entry<'a>| {
        let all = e.marks.iter().filter_map(|m| by.get(m.as_str())).flatten();
        let rated = all.map(|t| (likeness(&e.words, &t.words), !t.need.tests.is_empty(), *t));
        let best = rated.max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        best.map(|(_, _, t)| (e, t))
    };
    mine.iter().filter_map(best).collect()
}

fn differs(e: &Entry) -> bool {
    e.status == PARTIAL || e.status == MISSING
}

impl World {
    fn same_needs(&self) -> HashMap<&str, usize> {
        let all = self.asks.get(ALL).into_iter().flatten().enumerate();
        all.flat_map(|(n, g)| g.iter().map(move |p| (p.as_str(), n)))
            .collect()
    }

    fn state_of(&self, id: &str, n: &Ability) -> (&'static str, &'static str) {
        let none = Default::default();
        let mine = self.side(id).unwrap_or(&none);
        let how = verified_need(n, &self.stands(id, n, None), mine);
        (how, delta_state(n, how))
    }

    /// The projects that resemble `id`, the most similar first.
    pub fn alike(&self, id: &str) -> Result<Value> {
        let item = self.map.item(id).ok_or_else(|| anyhow!("no item {id}"))?;
        let groups = self.same_needs();
        let mine = entries(self, id, &groups);
        let related = |o: &str| {
            let mut all = self.map.relations.iter();
            all.any(|r| (r.from == id && r.to == o) || (r.from == o && r.to == id))
        };
        let mut out: Vec<Value> = Vec::new();
        for o in &self.map.items {
            if o.id == id || related(&o.id) || mine.is_empty() {
                continue;
            }
            let theirs = entries(self, &o.id, &groups);
            let same = matches(&mine, &theirs);
            let pct = (100 * same.len() / mine.len()) as u64;
            if pct < LEAST {
                continue;
            }
            let tests: BTreeSet<&String> = same
                .iter()
                .filter(|(m, _)| m.need.tests.is_empty())
                .flat_map(|(_, t)| &t.need.tests)
                .collect();
            let solved = same.iter().filter(|(m, t)| {
                differs(m)
                    && differs(t)
                    && self.state_of(id, m.need).1 == "open"
                    && self.state_of(&o.id, t.need).1 != "open"
            });
            let needs = self.needs(&o.id);
            let passed = |n: &&Ability| self.state_of(&o.id, n).0 == "passed";
            let passed = needs.iter().filter(passed).count();
            out.push(json!({
                "id": o.id, "name": o.name, "kind": o.kind, "customer": o.customer,
                "variant": !o.family.is_empty() && o.family.to_lowercase() == item.family.to_lowercase(),
                "same": same.len(), "of": mine.len(), "pct": pct,
                "tests": tests.len(), "solved": solved.count(),
                "passed": 100 * passed / needs.len().max(1),
            }));
        }
        out.sort_by_key(|v| std::cmp::Reverse((v["pct"].as_u64(), v["tests"].as_u64())));
        out.truncate(MOST);
        Ok(json!({"id": id, "name": item.name, "of": mine.len(), "items": out}))
    }

    /// The requirements of `id` next to those of the project `other` that correspond to them.
    pub fn alike_with(&self, id: &str, other: &str) -> Result<Value> {
        for i in [id, other] {
            self.map.item(i).ok_or_else(|| anyhow!("no item {i}"))?;
        }
        let groups = self.same_needs();
        let (mine, theirs) = (entries(self, id, &groups), entries(self, other, &groups));
        let row = |item: &str, e: &Entry, with_tests: bool| {
            let (verified, state) = self.state_of(item, e.need);
            let n = e.need;
            let mut v = json!({
                "id": n.id, "key": n.key, "text": n.text, "area": n.area, "jira": n.doc.is_empty(),
                "status": e.status, "delta": e.delta, "verified": verified,
                "state": if differs(e) { state } else { "" }, "tests": n.tests.len(),
            });
            if with_tests {
                let of = n.tests.iter().map(|t| self.test_row(item, id, t));
                v["tests"] = json!(of.collect::<Vec<_>>());
            }
            v
        };
        let rows: Vec<Value> = matches(&mine, &theirs)
            .into_iter()
            .map(|(m, t)| {
                let shared = m.marks.iter().filter(|x| t.marks.contains(x));
                let caps: BTreeMap<&str, Value> = shared
                    .filter_map(|x| {
                        let (to, cap) = x.split_once('>')?;
                        let c = self.side(to)?.ability(cap)?;
                        let v = json!({"key": c.key, "text": c.text, "jira": c.doc.is_empty(), "name": self.name(to)});
                        Some((x.as_str(), v))
                    })
                    .collect();
                json!({"mine": row(id, m, false), "theirs": row(other, t, true),
                    "caps": caps.into_values().collect::<Vec<_>>()})
            })
            .collect();
        Ok(json!({
            "id": id, "with": other, "name": self.name(other), "of": mine.len(), "rows": rows,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::views::tests::{ability, chain, item, matched, relation, side_of};
    use super::super::COVERED;
    use super::*;

    /// KIOSK (K-1 as it is, K-2 in part, K-3 not compared) and APP, which uses the same product.
    fn world() -> World {
        let mut w = chain();
        w.map.items.push(item("APP", "project"));
        w.map.relations.push(relation("APP", "SHOP", "uses", ""));
        let app = side_of(vec![
            ability("A-1", &["T-1"]),
            ability("A-2", &["T-2"]),
            ability("A-3", &[]),
        ]);
        w.sides.insert("APP".into(), app);
        w.fits.insert(
            "APP>SHOP".into(),
            matched(&[
                ("A-1", COVERED, &["S-1"]),
                ("A-2", PARTIAL, &["S-2"]),
                ("A-3", MISSING, &[]),
            ]),
        );
        w
    }

    #[test]
    fn projects_that_use_the_same_capabilities_resemble_each_other() {
        let w = world();
        let v = w.alike("APP").unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
        let k = &v["items"][0];
        assert_eq!(
            (&k["id"], &k["same"], &k["of"]),
            (&json!("KIOSK"), &json!(2), &json!(3))
        );
        assert_eq!(k["pct"], 66);
        // the products themselves are no similar project
        let v = w.alike("KIOSK").unwrap();
        assert_eq!(v["items"][0]["id"], "APP");
        assert!(w.alike("NOPE").is_err());
    }

    #[test]
    fn requirements_side_by_side_with_the_tests_to_take_over() {
        let w = world();
        let v = w.alike_with("KIOSK", "APP").unwrap();
        let r = &v["rows"][1];
        assert_eq!(r["mine"]["key"], "K-2");
        assert_eq!(r["theirs"]["key"], "A-2");
        assert_eq!(r["theirs"]["tests"][0]["key"], "T-2");
        assert_eq!(r["theirs"]["state"], "implemented");
        assert_eq!(r["caps"][0]["key"], "S-2");
    }

    #[test]
    fn needs_that_no_product_has_correspond_when_they_say_the_same() {
        let mut w = world();
        let f = w.fits.get_mut("KIOSK>SHOP").unwrap();
        f.needs.insert(
            "K-3".into(),
            matched(&[("K-3", MISSING, &[])]).needs["K-3"].clone(),
        );
        assert_eq!(w.alike("KIOSK").unwrap()["items"][0]["same"], 2);
        w.asks
            .insert(ALL.into(), vec![vec!["KIOSK>K-3".into(), "APP>A-3".into()]]);
        assert_eq!(w.alike("KIOSK").unwrap()["items"][0]["same"], 3);
    }

    #[test]
    fn of_several_the_most_similar_text_counts() {
        let mut w = world();
        let f = w.fits.get_mut("APP>SHOP").unwrap();
        f.needs.get_mut("A-1").unwrap().caps = [("S-2".to_string(), "h-S-2".to_string())].into();
        let side = w.sides.get_mut("APP").unwrap();
        side.abilities[0].text = "Scan a barcode at the counter".into();
        w.sides.get_mut("KIOSK").unwrap().abilities[1].text = "Scan a barcode".into();
        let v = w.alike_with("KIOSK", "APP").unwrap();
        let hit = v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["mine"]["key"] == "K-2");
        assert_eq!(hit.unwrap()["theirs"]["key"], "A-1");
    }
}
