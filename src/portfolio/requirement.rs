//! All there is about one requirement: why it has its result, what of the products does it, the
//! tests with their results, the NCRs and bugs, and which other projects use the same.
use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::read::{Ability, Side, Trouble};
use super::ready::waits_for;
use super::views::{since, Stand, World};
use super::{is_whole, pair, requests::ALL, MISSING};

impl World {
    /// The requirement `need` of an item.
    pub fn requirement(&self, id: &str, need: &str) -> Result<Value> {
        let item = self.map.item(id);
        let item = item.ok_or_else(|| anyhow!("no item {id}"))?.clone();
        let n = self.needs(id).iter().find(|n| n.id == need);
        let n = n.ok_or_else(|| anyhow!("no requirement {need}"))?;
        let none = Side::default();
        let mine = self.side(id).unwrap_or(&none);
        let stands = self.stands(id, n, None);
        let whole = self.whole(id, n, &stands);
        let products: Vec<Value> = stands.iter().map(|s| self.part_of(id, s)).collect();
        let mut tests: Vec<Value> = n.tests.iter().map(|t| self.test_row(id, id, t)).collect();
        for t in &mut tests {
            self.repeat(t, id, since(&stands));
        }
        // whose tests tell whether it works in the project, see `verified_need`
        let by_product = stands
            .first()
            .is_some_and(|s| whole.joint.is_none() && is_whole(s.status));
        let decides = match (n.tests.is_empty(), by_product) {
            (false, _) => "own",
            (true, true) => "product",
            (true, false) => "none",
        };
        Ok(json!({
            "id": id, "name": item.name, "project": item.project,
            "need": self.need_row(&item, mine, n, None),
            "joint": whole.joint.map(|j| json!({"how": j.how, "delta": j.delta})),
            "products": products,
            "tests": tests, "decides": decides,
            "issues": issues(n),
            "drafts": self.drafts_of(&item.project, id, n),
            "also": self.also(id, n, &stands),
        }))
    }

    /// What a product has for the requirement, and what the result is based on.
    fn part_of(&self, id: &str, s: &Stand) -> Value {
        let to = &s.relation.to;
        let caps = s.caps.iter().map(|c| {
            let mut tests: Vec<Value> = c.tests.iter().map(|t| self.test_row(to, id, t)).collect();
            for t in &mut tests {
                self.repeat(t, id, &s.relation.since);
            }
            json!({
                "key": c.key, "text": c.text, "area": c.area, "status_jira": c.status,
                "waits": self.side(to).and_then(|to| waits_for(to, c)), "versions": c.versions,
                "from_version": s.coming.contains(c.id.as_str()).then(|| self.first_with(s.relation, c)).flatten(),
                "tests": tests, "issues": issues(c),
            })
        });
        // of a missing one: what the AI was shown, so that the user can tell whether it is right
        let side = self.side(to);
        let seen = s.hit.into_iter().filter(|_| s.status == MISSING);
        let seen = seen
            .flat_map(|m| &m.seen)
            .filter_map(|id| side?.ability(id));
        let seen = seen.map(|c| json!({"id": c.id, "key": c.key, "text": c.text, "area": c.area}));
        json!({
            "to": to, "name": self.name(to), "via": self.via(s.relation), "version": s.relation.version,
            "seen": seen.collect::<Vec<_>>(),
            "alike": s.hit.filter(|_| s.status == MISSING).map(|m| m.alike.as_str()),
            "status": s.status,
            "how": s.hit.map(|m| m.how.as_str()), "quote": s.hit.map(|m| m.quote.as_str()),
            "terms": s.hit.map(|m| &m.terms),
            "delta": s.hit.map(|m| m.delta.as_str()),
            "from_version": s.from_version,
            "need_changed": s.need_changed, "cap_changed": s.cap_changed,
            // when the user decided, else when it was last compared
            "at": s.hit.map(|m| m.at.as_str()).filter(|at| !at.is_empty())
                .or(self.fit(s.relation).map(|f| f.checked_at.as_str())),
            "caps": caps.collect::<Vec<_>>(),
        })
    }

    /// Test drafts that are not in Jira yet.
    pub(super) fn drafts_of(&self, project: &str, id: &str, n: &Ability) -> Vec<Value> {
        let Some(story) = self.story_of(id, &n.id) else {
            return vec![];
        };
        let of = self.drafts.get(&(project.to_string(), story));
        let row = |d: &(i64, String, String)| json!({"id": d.0, "title": d.1, "status": d.2});
        of.into_iter().flatten().map(row).collect()
    }

    /// Requirements of other items that ask for the same, or that the same capabilities provide.
    fn also(&self, id: &str, n: &Ability, stands: &[Stand]) -> Vec<Value> {
        let mut found: BTreeMap<(&str, &str), (&Ability, &str)> = BTreeMap::new();
        let me = pair(id, &n.id);
        let same = self.asks.get(ALL).into_iter().flatten();
        let same: Vec<&String> = (same.filter(|g| g.contains(&me)).flatten()).collect();
        if !same.is_empty() {
            for i in self.map.items.iter().filter(|i| i.id != id) {
                for x in self.needs(&i.id) {
                    if same.contains(&&pair(&i.id, &x.id)) {
                        found.insert((&i.id, &x.id), (x, "same"));
                    }
                }
            }
        }
        let index = self.index();
        for s in stands {
            for c in s.used() {
                let of = index.get(&(s.relation.to.as_str(), c.id.as_str()));
                for (r, x) in of.into_iter().flatten().filter(|(r, _)| r.from != id) {
                    let at = (r.from.as_str(), x.id.as_str());
                    found.entry(at).or_insert((*x, "capability"));
                }
            }
        }
        let row = |((item, _), (x, by)): ((&str, &str), (&Ability, &str))| {
            let stands = self.stands(item, x, None);
            let none = Side::default();
            let mine = self.side(item).unwrap_or(&none);
            json!({
                "item": item, "name": self.name(item), "id": x.id, "key": x.key, "text": x.text,
                "jira": x.doc.is_empty(), "by": by,
                "status": self.whole(item, x, &stands).status,
                "verified": super::views::verified_need(x, &stands, mine),
            })
        };
        found.into_iter().map(row).collect()
    }
}

fn issues(a: &Ability) -> Vec<&Trouble> {
    let mut all: Vec<&Trouble> = a.issues.iter().collect();
    // what is open first, and of that what is critical
    all.sort_by_key(|t| (!t.open, !t.critical));
    all
}

#[cfg(test)]
mod tests {
    use super::super::views::tests::chain;

    #[test]
    fn a_requirement_comes_with_what_it_is_based_on() {
        let mut w = chain();
        let v = w.requirement("KIOSK", "K-1").unwrap();
        assert_eq!(v["need"]["status"], "covered");
        assert_eq!(v["decides"], "product", "it has no test of its own");
        assert_eq!(v["products"][0]["to"], "SHOP");
        assert_eq!(v["products"][0]["caps"][0]["key"], "S-1");
        assert_eq!(v["products"][0]["caps"][0]["tests"][0]["key"], "S-10");
        assert_eq!(v["also"], serde_json::json!([]));
        let v = w.requirement("KIOSK", "K-2").unwrap();
        assert_eq!(v["decides"], "own");
        assert_eq!(v["tests"][0]["key"], "K-10");
        // what a test draft was written for
        let draft = (7, "Search with 50 letters".to_string(), "draft".to_string());
        w.drafts.insert(("KIOSK".into(), "K-2".into()), vec![draft]);
        let v = w.requirement("KIOSK", "K-2").unwrap();
        assert_eq!(v["drafts"][0]["id"], 7);
        assert_eq!(v["need"]["drafts"], 1);
        assert!(w.requirement("KIOSK", "K-99").is_err());
        // the product's own requirement: the story of the project uses the same capability
        let v = w.requirement("SHOP", "S-1").unwrap();
        assert_eq!(v["products"][0]["caps"][0]["issues"][0]["key"], "P-90");
    }

    #[test]
    fn other_projects_with_the_same_capability_are_named() {
        let mut w = chain();
        let mut other = w.map.item("KIOSK").unwrap().clone();
        other.id = "KDESK".into();
        other.name = "KDESK".into();
        w.map.items.push(other);
        let mut r = w.map.relations[1].clone();
        r.from = "KDESK".into();
        w.fits
            .insert(r.id(), w.fits[&w.map.relations[1].id()].clone());
        w.map.relations.push(r);
        w.sides.insert("KDESK".into(), w.sides["KIOSK"].clone());
        let v = w.requirement("KIOSK", "K-1").unwrap();
        assert_eq!(v["also"][0]["item"], "KDESK");
        assert_eq!(v["also"][0]["by"], "capability");
    }
}
