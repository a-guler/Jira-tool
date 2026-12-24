//! When a product has a capability, and when a story is finished. Jira says it with the category of
//! the status and the "released" mark of the fix versions. Where these are not kept well, the user
//! chooses in their place: the statuses that count, the versions that are available, or that every
//! story counts. One rule applies to all products and projects; an item can have its own.
//!
//! A rule is applied when what was read is loaded ([`Side::follow`]): all figures follow it without
//! reading Jira or asking the AI again.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::near::plain;
use super::read::{Ability, Side};
use super::views::{Index, World};
use super::{saved_map, Followed, Item, Map, CHECK, MAP_KEY, MAX_NAME};
use crate::analyzer::Analyzer;
use crate::store::Store;

/// Of a rule: statuses and versions.
const MOST: usize = 300;

/// When a story counts as finished and a capability as available.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    /// "status": one of `statuses`; "version": in one of `versions`; "always"; "jira": done, or in
    /// a released version. Empty: the same, but nobody chose it
    pub by: String,
    pub statuses: Vec<String>,
    pub versions: Vec<String>,
    /// By version: stories without a fix version are available as well
    pub unversioned: bool,
}

/// Names of statuses are compared without their case and accents.
fn same(a: &str, b: &str) -> bool {
    plain(a.trim()) == plain(b.trim())
}

impl Rule {
    /// As it is kept: only what belongs to the choice.
    fn clean(&self) -> Result<Rule> {
        let names = |all: &[String]| {
            let mut out: Vec<String> = Vec::new();
            for n in all.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
                let n: String = n.chars().take(MAX_NAME).collect();
                if !out.contains(&n) && out.len() < MOST {
                    out.push(n);
                }
            }
            out
        };
        let mut out = Rule {
            by: self.by.clone(),
            ..Default::default()
        };
        match self.by.as_str() {
            "" | "jira" | "always" => {}
            "status" => out.statuses = names(&self.statuses),
            "version" => {
                out.versions = names(&self.versions);
                out.unversioned = self.unversioned;
            }
            _ => bail!("a capability is available by status, by version, always or as Jira says"),
        }
        if out.by == "status" && out.statuses.is_empty() {
            bail!("select at least one status");
        }
        if out.by == "version" && out.versions.is_empty() && !out.unversioned {
            bail!("select at least one version");
        }
        Ok(out)
    }

    /// Whether the version a project uses says what it has: not where no version can be trusted.
    pub(super) fn minds_versions(&self) -> bool {
        self.by != "always"
    }
}

/// How many stories have a status, and whether Jira counts it as done.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub name: String,
    pub stories: usize,
    pub done: bool,
}

impl Side {
    /// Apply a rule: which stories are finished, and with them the requirements they describe.
    pub(super) fn follow(&mut self, rule: &Rule) {
        self.statuses.clear();
        for a in self.abilities.iter().filter(|a| !a.status.is_empty()) {
            match self.statuses.iter_mut().find(|s| s.name == a.status) {
                Some(s) => {
                    s.stories += 1;
                    s.done |= a.done;
                }
                None => self.statuses.push(Status {
                    name: a.status.clone(),
                    stories: 1,
                    done: a.done,
                }),
            }
        }
        self.rule = rule.clone();
        if rule.by != "status" {
            return;
        }
        for a in &mut self.abilities {
            a.done = rule.statuses.iter().any(|s| same(s, &a.status));
        }
        let done: BTreeMap<&str, bool> = (self.abilities.iter())
            .map(|a| (a.id.as_str(), a.done))
            .collect();
        for r in &mut self.reqs {
            let mut of = r.stories.iter().filter_map(|s| done.get(s.as_str()));
            if of.clone().next().is_some() {
                r.done = of.all(|d| *d);
            }
        }
    }
}

/// Whether the product has a capability already. Nothing says so of a requirement in a document.
pub(super) fn is_ready(side: &Side, c: &Ability) -> bool {
    let released = |v: &String| {
        let of = side.versions.iter().find(|x| &x.name == v);
        of.is_some_and(|x| x.released)
    };
    if !c.doc.is_empty() {
        return true;
    }
    let rule = &side.rule;
    match rule.by.as_str() {
        "always" => true,
        "status" => c.done,
        "version" => match c.versions.is_empty() {
            true => rule.unversioned,
            false => c.versions.iter().any(|v| rule.versions.contains(v)),
        },
        _ => c.done || c.versions.iter().any(released),
    }
}

/// What a capability that is not available waits for: its "status", or its "version" where the
/// available ones were chosen.
pub(super) fn waits_for(side: &Side, c: &Ability) -> Option<&'static str> {
    let by = match side.rule.by.as_str() {
        "version" => "version",
        _ => "status",
    };
    (!is_ready(side, c)).then_some(by)
}

/// Whether the name of a status says that the work is finished, though Jira may not count it so:
/// "Resolved", but not "To be verified".
fn sounds_finished(status: &str) -> bool {
    const DONE: [&str; 22] = [
        "resolved",
        "closed",
        "done",
        "verified",
        "completed",
        "finished",
        "released",
        "delivered",
        "deployed",
        "validated",
        "cozuldu",
        "cozumlendi",
        "kapali",
        "kapatildi",
        "kapandi",
        "tamamlandi",
        "bitti",
        "bitirildi",
        "dogrulandi",
        "yayinlandi",
        "yayimlandi",
        "teslim",
    ];
    const NOT_YET: [&str; 14] = [
        "not",
        "to",
        "be",
        "ready",
        "waiting",
        "awaiting",
        "pending",
        "in",
        "for",
        "partially",
        "partly",
        "bekliyor",
        "bekleniyor",
        "edilecek",
    ];
    let name: String = (plain(status).chars())
        .map(|c| match c {
            'ç' => 'c',
            'ğ' => 'g',
            'ö' => 'o',
            'ş' => 's',
            'ü' => 'u',
            c => c,
        })
        .collect();
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| DONE.contains(w)) && !words.iter().any(|w| NOT_YET.contains(w))
}

/// What the user chose: the rule of all items, and of single ones (none: that of all).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub all: Rule,
    pub items: BTreeMap<String, Option<Rule>>,
}

impl Map {
    /// The rule of an item.
    pub(super) fn rule<'a>(&'a self, i: &'a Item) -> &'a Rule {
        i.available.as_ref().unwrap_or(&self.available)
    }

    /// With other rules. An item nothing was said about before needs an entry of its own.
    fn ruled(&self, new: &Rules, followed: &[Followed]) -> Result<Map> {
        let mut out = self.clone();
        out.available = new.all.clean()?;
        for (id, rule) in &new.items {
            let rule = rule.as_ref().map(Rule::clean).transpose()?;
            if let Some(i) = out.items.iter_mut().find(|i| &i.id == id) {
                i.available = rule;
            } else if followed.iter().any(|(key, _)| key == id) {
                out.items.extend(rule.map(|r| Item {
                    id: id.clone(),
                    project: id.clone(),
                    available: Some(r),
                    ..Default::default()
                }));
            } else {
                bail!("no item {id}");
            }
        }
        Ok(out)
    }
}

pub fn save_rules(store: &Store, new: &Rules, followed: &[Followed]) -> Result<()> {
    store.change_setting(MAP_KEY, |old| {
        let old: Map = old
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Ok(json!(old.ruled(new, followed)?))
    })?;
    Ok(())
}

/// How much of a product is available and in use, and why the rest of what matched is not.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Use {
    pub stories: usize,
    pub available: usize,
    pub used: usize,
    /// Matched by a requirement, but not finished
    pub unfinished: usize,
    /// Matched and finished, but the versions in use do not have it
    pub later: usize,
    /// Requirements with a match that is still to be checked
    pub to_check: usize,
}

impl World {
    /// Of the product `id`.
    pub(super) fn usage(&self, index: &Index, id: &str) -> Use {
        let mut out = Use::default();
        let Some(side) = self.side(id) else {
            return out;
        };
        for c in self.offers(id) {
            let ready = is_ready(side, c);
            out.stories += 1;
            out.available += usize::from(ready);
            let matched = index.contains_key(&(id, c.id.as_str()));
            match (matched, ready) {
                (false, _) => {}
                (_, false) => out.unfinished += 1,
                _ if self.is_in_use(index, id, c) => out.used += 1,
                _ => out.later += 1,
            }
        }
        let mut open: HashSet<(&str, &str)> = HashSet::new();
        for r in self.map.relations.iter().filter(|r| r.to == id) {
            let of = self.fit(r).into_iter().flat_map(|f| &f.needs);
            let of = of.filter(|(_, m)| m.standing() == CHECK && !m.caps.is_empty());
            open.extend(of.map(|(n, _)| (r.from.as_str(), n.as_str())));
        }
        out.to_check = open.len();
        out
    }

    /// The statuses of a product that sound finished and are not counted, with their stories:
    /// where nobody chose a rule. Empty statuses: no story is finished, and none sounds so.
    fn overlooked(&self, i: &Item) -> Option<Value> {
        let side = self.side(&i.id)?;
        let mine = self.offers(&i.id);
        if !side.rule.by.is_empty() || mine.is_empty() || mine.iter().any(|c| !c.doc.is_empty()) {
            return None;
        }
        // a status of stories that are available by their version is not overlooked
        let left = |s: &str| {
            let of = mine.iter().filter(|c| c.status == s);
            of.filter(|c| !is_ready(side, c)).count()
        };
        let of: Vec<Value> = side
            .statuses
            .iter()
            .filter(|s| !s.done && sounds_finished(&s.name))
            .map(|s| (s, left(&s.name)))
            .filter(|(_, n)| *n > 0)
            .map(|(s, n)| json!({"name": s.name, "stories": n}))
            .collect();
        let none = !mine.iter().any(|c| is_ready(side, c));
        (none || !of.is_empty()).then(|| {
            json!({"id": i.id, "name": i.name, "stories": mine.len(), "none": none, "statuses": of})
        })
    }

    /// The rules and what they can be chosen from, with the result of each.
    pub fn rules_view(&self) -> Value {
        let index = self.index();
        let used: BTreeSet<&str> = (self.map.relations.iter()).map(|r| r.to.as_str()).collect();
        let items: Vec<Value> = (self.map.items.iter())
            .filter(|i| self.side(&i.id).is_some_and(|s| !s.abilities.is_empty()))
            .map(|i| {
                let side = &self.sides[&i.id];
                let with = |v: &str| {
                    let of = side.abilities.iter();
                    of.filter(|a| a.versions.iter().any(|x| x == v)).count()
                };
                json!({
                    "id": i.id, "name": i.name,
                    // what others use, or is there to be used; else only its deltas are finished or not
                    "offers": i.is_product() || used.contains(i.id.as_str()),
                    "rule": i.available, "usage": self.usage(&index, &i.id),
                    "statuses": side.statuses.iter()
                        .map(|s| json!({"name": s.name, "stories": s.stories, "done": s.done, "finished": sounds_finished(&s.name)}))
                        .collect::<Vec<_>>(),
                    "versions": side.versions.iter()
                        .map(|v| json!({"name": v.name, "stories": with(&v.name), "released": v.released, "day": v.release_date}))
                        .collect::<Vec<_>>(),
                    "unversioned": side.abilities.iter().filter(|a| a.versions.is_empty()).count(),
                })
            })
            .collect();
        json!({"all": self.map.available, "items": items})
    }

    /// Products of which stories may be finished that Jira does not count as done.
    pub(super) fn all_overlooked(&self) -> Vec<Value> {
        let used: HashSet<&str> = (self.map.relations.iter()).map(|r| r.to.as_str()).collect();
        let of = self.map.items.iter();
        of.filter(|i| used.contains(i.id.as_str()))
            .filter_map(|i| self.overlooked(i))
            .collect()
    }
}

impl Analyzer {
    /// What other rules would give, by product. Nothing is kept.
    pub fn try_rules(&self, new: &Rules, followed: &[Followed]) -> Result<Value> {
        let map = saved_map(&self.store)?.ruled(new, followed)?;
        let w = World::with(self, map.of(followed))?;
        let index = w.index();
        let of = |i: &Item| (i.id.clone(), json!(w.usage(&index, &i.id)));
        Ok(json!(w
            .map
            .items
            .iter()
            .map(of)
            .collect::<BTreeMap<_, _>>()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::views::tests::chain;
    use super::super::{LATER, UNFINISHED};
    use super::*;
    use crate::models::Version;

    fn rule(by: &str, statuses: &[&str], versions: &[&str]) -> Rule {
        let of = |l: &[&str]| l.iter().map(|x| x.to_string()).collect();
        Rule {
            by: by.into(),
            statuses: of(statuses),
            versions: of(versions),
            unversioned: false,
        }
    }

    /// The stories of SHOP are not done for Jira: S-1 is "Resolved" in 2.0, S-2 "To Do".
    fn shop(by: &Rule) -> World {
        let mut w = chain();
        let shop = w.sides.get_mut("SHOP").unwrap();
        for (a, status) in shop.abilities.iter_mut().zip(["Resolved", "To Do"]) {
            a.done = false;
            a.status = status.into();
        }
        shop.abilities[0].versions = vec!["2.0".into()];
        shop.versions = vec![Version {
            name: "2.0".into(),
            ..Default::default()
        }];
        shop.follow(by);
        w
    }
    fn usage(w: &World) -> Use {
        w.usage(&w.index(), "SHOP")
    }
    fn result(w: &World, need: usize) -> Value {
        w.needs_view("KIOSK", None).unwrap()["needs"][need]["status"].clone()
    }

    #[test]
    fn what_is_available_follows_the_rule() {
        let w = shop(&Rule::default());
        let v = usage(&w);
        assert_eq!((v.available, v.used, v.unfinished, v.later), (0, 0, 2, 0));
        assert_eq!(result(&w, 0), UNFINISHED);
        // by status, in any case; by version; and every story
        let w = shop(&rule("status", &["resolved"], &[]));
        let v = usage(&w);
        assert_eq!((v.available, v.used, v.unfinished), (1, 1, 1));
        assert_eq!(result(&w, 0), "covered");
        let w = shop(&rule("version", &[], &["2.0"]));
        assert_eq!((usage(&w).available, usage(&w).used), (1, 1));
        let side = w.side("SHOP").unwrap();
        assert_eq!(waits_for(side, &side.abilities[1]), Some("version"));
        let any = Rule {
            unversioned: true,
            ..rule("version", &[], &[])
        };
        assert_eq!(usage(&shop(&any)).available, 1, "S-2 has no version");
        assert_eq!(usage(&shop(&rule("always", &[], &[]))).used, 2);
    }

    #[test]
    fn a_status_that_was_not_chosen_does_not_count_even_if_jira_says_done() {
        let mut w = chain();
        let shop = w.sides.get_mut("SHOP").unwrap();
        shop.abilities[0].status = "Closed".into();
        shop.abilities[1].status = "Verified".into();
        shop.abilities.iter_mut().for_each(|a| a.done = true);
        shop.follow(&rule("status", &["Verified"], &[]));
        assert_eq!((usage(&w).available, usage(&w).unfinished), (1, 1));
        // the choice is shown with what Jira says
        let v = w.rules_view();
        let shop = v["items"].as_array().unwrap().iter();
        let shop = shop.clone().find(|i| i["id"] == "SHOP").unwrap();
        assert_eq!(shop["statuses"][0]["name"], "Closed");
        assert_eq!(shop["statuses"][0]["done"], true);
    }

    #[test]
    fn a_later_version_is_told_from_what_is_not_finished() {
        let later = |by: &Rule| {
            let mut w = shop(by);
            w.map.relations[1].version = "1.0".into();
            let shop = w.sides.get_mut("SHOP").unwrap();
            let old = Version {
                name: "1.0".into(),
                ..Default::default()
            };
            shop.versions.insert(0, old);
            w
        };
        let w = later(&rule("status", &["Resolved"], &[]));
        assert_eq!(result(&w, 0), LATER);
        assert_eq!((usage(&w).used, usage(&w).later), (0, 1));
        assert_eq!(result(&later(&Rule::default()), 0), UNFINISHED);
        // no version is trusted
        assert_eq!(result(&later(&rule("always", &[], &[])), 0), "covered");
    }

    #[test]
    fn the_chosen_statuses_tell_when_a_delta_is_implemented() {
        let state = |by: &Rule| {
            let mut w = chain();
            let kiosk = w.sides.get_mut("KIOSK").unwrap();
            kiosk.abilities[1].status = "Resolved".into();
            kiosk.abilities[1].done = false;
            kiosk.follow(by);
            w.needs_view("KIOSK", None).unwrap()["needs"][1]["state"].clone()
        };
        assert_eq!(state(&Rule::default()), "open");
        assert_eq!(state(&rule("status", &["Resolved"], &[])), "implemented");
        // that every capability is available says nothing about the work of a project
        assert_eq!(state(&rule("always", &[], &[])), "open");
    }

    #[test]
    fn a_requirement_is_finished_with_its_stories() {
        let mut w = shop(&Rule::default());
        let side = w.sides.get_mut("SHOP").unwrap();
        let req = |id: &str, of: &[&str]| Ability {
            id: id.into(),
            doc: "Spec".into(),
            stories: of.iter().map(|s| s.to_string()).collect(),
            done: id == "D/3",
            ..Default::default()
        };
        side.reqs = vec![
            req("D/1", &["S-1"]),
            req("D/2", &["S-1", "S-2"]),
            req("D/3", &[]),
        ];
        side.follow(&rule("status", &["Resolved"], &[]));
        let done: Vec<bool> = side.reqs.iter().map(|r| r.done).collect();
        assert_eq!(done, [true, false, true]);
    }

    #[test]
    fn a_finished_status_that_jira_does_not_count_is_named() {
        let w = shop(&Rule::default());
        let v = w.all_overlooked();
        assert_eq!(v.len(), 1, "PAY is done, KIOSK is used by nobody: {v:?}");
        assert_eq!((&v[0]["id"], &v[0]["none"]), (&json!("SHOP"), &json!(true)));
        assert_eq!(
            v[0]["statuses"],
            json!([{"name": "Resolved", "stories": 1}])
        );
        // not once it was chosen, even as it is
        assert!(shop(&rule("jira", &[], &[])).all_overlooked().is_empty());
        for s in [
            "Resolved",
            "Closed - verified",
            "Çözüldü",
            "KAPALI",
            "Tamamlandı",
        ] {
            assert!(sounds_finished(s), "{s}");
        }
        for s in [
            "To be verified",
            "In progress",
            "Ready for release",
            "Not resolved",
            "Open",
        ] {
            assert!(!sounds_finished(s), "{s}");
        }
    }

    #[test]
    fn rules_are_kept_apart_from_the_relations() {
        let followed = [("SHOP".to_string(), "Shop".to_string())];
        let new = Rules {
            all: rule("status", &[" Closed ", "Closed", ""], &["left out"]),
            items: [("SHOP".to_string(), Some(rule("version", &[], &["2.0"])))].into(),
        };
        let m = Map::default().ruled(&new, &followed).unwrap();
        assert_eq!(m.available, rule("status", &["Closed"], &[]));
        assert_eq!(m.items[0].available, Some(rule("version", &[], &["2.0"])));
        // saving the relations keeps them, also for an item nothing else is said about
        let mut page = m.of(&followed);
        page.available = Rule::default();
        page.items[0].available = None;
        let kept = m.changed(&page, &followed).unwrap();
        assert_eq!((&kept.available, &kept.items), (&m.available, &m.items));
        // back to the rule of all
        let back = Rules {
            items: [("SHOP".to_string(), None)].into(),
            ..Default::default()
        };
        assert_eq!(
            kept.ruled(&back, &followed).unwrap().items[0].available,
            None
        );
        // a choice of nothing would leave every product empty
        let none = |by: &str| Rules {
            all: rule(by, &[], &[]),
            ..Default::default()
        };
        for by in ["status", "version", "other"] {
            assert!(m.ruled(&none(by), &followed).is_err(), "{by}");
        }
        let other = Rules {
            items: [("X".to_string(), Some(rule("always", &[], &[])))].into(),
            ..Default::default()
        };
        assert!(m.ruled(&other, &followed).is_err());
    }
}
