//! What projects ask for beyond the products they use, over all products: requirements that several
//! projects develop each for itself, and requests to one product that contradict each other.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{anyhow, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::ask::{Entry, Numbered, Question};
use super::read::{Ability, Side};
use super::views::{Index, Stand, World};
use super::{
    clash_key, kind_of, pair, rank, Followed, Item, Relation, ELSEWHERE, MISSING, PARTIAL,
};
use crate::analyzer::{clip, fingerprint, Analyzer};
use crate::progress::Tracker;
use crate::store::Store;

pub const CLASH_SYSTEM: &str = "You are a systems engineer for products that several projects use. \
You get requests of different projects about the same subject, in numbered groups: what the product \
does today, and what each project needs, with how that differs from the product.
For each group answer:
- verdict: same (they ask for the same, or for things that do not touch each other), strictest \
  (they ask for different values or options of the same thing, and a product that does what one of \
  them asks meets all of them, such as the highest capacity, the shortest time or the most \
  formats) or conflict (one behaviour of the product cannot meet all of them: what one project \
  needs is wrong for another one, so the product needs a setting or two variants).
- requirements: for strictest, the key of the requirement that meets all of them; for conflict, \
  the keys of those that contradict each other; else empty.
- note: for strictest and conflict, what differs, in one short sentence with the values and the \
  names of the projects; else empty.
- kind: for strictest and conflict, what it is about: limit (a number such as a capacity, range, \
  time or accuracy), interface (a protocol, format, device or connection to another system), data \
  (its contents, fields or units), environment (the platform, installation, power, climate or \
  network it runs in) or function (anything else it does); else none.
A project that needs what the product does today counts as well: a change for another project must \
not break it. Another wording, level of detail or part of the subject is no conflict. Judge only by \
the texts, do not assume limits that they do not state. Answer for every group, by its number.";

/// Needs in a group, and characters of a text in it.
const MAX_NEEDS: usize = 12;
const MAX_TEXT: usize = 400;

const CLASH: Question = Question {
    system: CLASH_SYSTEM,
    version: "clash-2",
    head: "Requests to products, each group about one subject of one product.\n",
    entry: "Group",
    most: 25,
    part: crate::diagnostics::CONFLICTS,
};

const SAME: &str = "same";
const STRICTEST: &str = "strictest";
const CONFLICT: &str = "conflict";

/// What a comparison found out about the requests: how many subjects were judged, how many could
/// not be, and why.
#[derive(Default)]
pub(super) struct Judged {
    pub checked: usize,
    pub failed: usize,
    pub why: Option<anyhow::Error>,
}

/// What is kept of the needs of all products, next to those of each: see `asks_key`.
pub(super) const ALL: &str = "*";

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct ClashVerdict {
    /// The group's number
    n: u32,
    #[schemars(extend("enum" = ["same", "strictest", "conflict"]))]
    verdict: String,
    #[serde(default)]
    requirements: Vec<String>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["function", "limit", "interface", "data", "environment", "none"]))]
    kind: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct RequestConflicts {
    items: Vec<ClashVerdict>,
}

impl Numbered for ClashVerdict {
    type All = RequestConflicts;
    fn each(all: RequestConflicts) -> Vec<Self> {
        all.items
    }
    fn number(&mut self) -> &mut u32 {
        &mut self.n
    }
}

/// The verdict on what several projects need of the same thing in a product.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Clash {
    /// same, strictest or conflict
    pub verdict: String,
    /// The need that meets all, or those that contradict each other: "item>need"
    pub needs: Vec<String>,
    pub note: String,
    pub kind: String,
    /// The user found that they do not contradict each other
    pub settled: bool,
}

/// By the fingerprint of what was judged.
pub(super) type Clashes = BTreeMap<String, Clash>;

pub(super) fn clashes(store: &Store, id: &str) -> Result<Clashes> {
    let v = store.get_setting(&clash_key(id))?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// A need with a product, and where it stands there.
struct Asked<'a> {
    need: &'a Ability,
    stand: Stand<'a>,
}

impl Asked<'_> {
    fn id(&self) -> String {
        pair(&self.stand.relation.from, &self.need.id)
    }
    /// Asks for something else than the product does today.
    fn differs(&self) -> bool {
        self.stand.status == PARTIAL || self.stand.status == MISSING
    }
}

/// What several projects need of the same thing in a product, at least one of them otherwise than
/// the product does it.
struct Subject<'a> {
    /// The capability it is about; none when the product has nothing of it
    cap: Option<&'a Ability>,
    asked: Vec<Asked<'a>>,
    /// Another one means that a text or a delta has changed
    of: String,
}

impl Subject<'_> {
    /// They ask for the same, word for word.
    fn is_one_request(&self) -> bool {
        let first = &self.asked[0].need.hash;
        (self.asked.iter()).all(|a| a.differs() && a.need.hash == *first)
    }
}

fn projects(asked: &[Asked]) -> usize {
    let of: BTreeSet<&str> = asked
        .iter()
        .map(|a| a.stand.relation.from.as_str())
        .collect();
    of.len()
}

/// A need that no product provides in full, where it stands, and what is missing of it.
struct Unmet<'a> {
    item: &'a Item,
    need: &'a Ability,
    row: Value,
    /// The products that were compared with it
    of: Vec<&'a str>,
}

impl World {
    /// The needs that no product an item uses provides in full.
    fn unmet(&self) -> Vec<Unmet<'_>> {
        let mut out = Vec::new();
        for item in &self.map.items {
            for need in self.needs(&item.id) {
                let mut stands = self.stands(&item.id, need, None);
                stands.retain(|s| !s.relation.makes());
                let whole = self.whole(&item.id, need, &stands);
                if whole.status != PARTIAL && whole.status != MISSING {
                    continue;
                }
                let (delta, kind) = Self::delta(&whole, &stands);
                let row = self.asked_row(item, need, &stands, (whole.status, delta, kind));
                let of = stands.iter().filter(|s| s.status != ELSEWHERE);
                let of = of.map(|s| s.relation.to.as_str()).collect();
                out.push(Unmet {
                    item,
                    need,
                    row,
                    of,
                });
            }
        }
        out
    }

    /// Needs that several items develop each for itself, those of the most items first.
    pub fn repeated(&self) -> Vec<Value> {
        let none = Vec::new();
        let known = self.asks.get(ALL).unwrap_or(&none);
        let group: HashMap<&str, usize> = known
            .iter()
            .enumerate()
            .flat_map(|(n, g)| g.iter().map(move |p| (p.as_str(), n)))
            .collect();
        let mut groups: BTreeMap<usize, Vec<Unmet>> = BTreeMap::new();
        for u in self.unmet() {
            if let Some(n) = group.get(pair(&u.item.id, &u.need.id).as_str()) {
                groups.entry(*n).or_default().push(u);
            }
        }
        let mut out: Vec<Value> = groups
            .into_values()
            .filter_map(|g| {
                let by: BTreeSet<&str> = g.iter().map(|u| u.item.id.as_str()).collect();
                if by.len() < 2 {
                    return None;
                }
                // the product that most of them use is the one to develop it in
                let mut uses: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
                for u in &g {
                    for p in &u.of {
                        uses.entry(p).or_default().insert(&u.item.id);
                    }
                }
                let mut uses: Vec<(&str, usize)> =
                    uses.iter().map(|(p, by)| (*p, by.len())).collect();
                uses.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
                let family = &g[0].item.family;
                let one = !family.is_empty() && g.iter().all(|u| &u.item.family == family);
                Some(json!({
                    "projects": by.len(),
                    "products": uses.iter().map(|(p, n)| json!({
                        "id": p, "name": self.name(p), "projects": n,
                    })).collect::<Vec<_>>(),
                    "family": one.then_some(family),
                    "needs": g.into_iter().map(|u| u.row).collect::<Vec<_>>(),
                }))
            })
            .collect();
        out.sort_by_key(|g| std::cmp::Reverse(g["projects"].as_u64()));
        out
    }

    /// What several projects need of the same thing in the product `id`.
    fn subjects<'a>(&'a self, index: &Index<'a>, id: &str) -> Vec<Subject<'a>> {
        let mut out: Vec<Subject> = Vec::new();
        let mut add = |cap: Option<&'a Ability>, needs: Vec<(&'a Relation, &'a Ability)>| {
            let used = |r: &Relation| !r.makes() && !r.is_variant();
            let of = needs.into_iter().filter(|(r, _)| used(r));
            let mut asked: Vec<Asked> = of
                .map(|(r, need)| Asked {
                    need,
                    stand: self.stand(r, need),
                })
                .collect();
            if projects(&asked) < 2 {
                return;
            }
            // what another product of the project provides is no request to this one
            asked.retain(|a| {
                let from = &a.stand.relation.from;
                let whole = self
                    .whole(from, a.need, &self.stands(from, a.need, None))
                    .status;
                !a.differs() || rank(whole) <= rank(a.stand.status)
            });
            asked.sort_by_key(|a| (!a.differs(), a.id()));
            asked.truncate(MAX_NEEDS);
            if projects(&asked) < 2 || !asked[0].differs() {
                return;
            }
            let mut of = vec![cap.map_or("", |c| c.hash.as_str())];
            for a in &asked {
                of.extend([a.stand.relation.from.as_str(), a.need.hash.as_str()]);
                of.extend(a.stand.hit.map(|m| m.delta.as_str()));
            }
            let of = fingerprint(&of)[..16].to_string();
            out.push(Subject { cap, asked, of });
        };
        for c in self.offers(id) {
            if let Some((_, needs)) = index.get_key_value(&(id, c.id.as_str())) {
                add(Some(c), needs.clone());
            }
        }
        let relations: HashMap<&str, &Relation> = self
            .map
            .relations
            .iter()
            .filter(|r| r.to == id)
            .map(|r| (r.from.as_str(), r))
            .collect();
        for g in self.asks.get(id).into_iter().flatten() {
            let of = g.iter().filter_map(|p| {
                let (item, need) = p.split_once('>')?;
                let n = self.needs(item).iter().find(|n| n.id == need)?;
                Some((*relations.get(item)?, n))
            });
            add(None, of.collect());
        }
        // the same needs, or some of them, about another capability: once is enough
        out.sort_by_key(|s| std::cmp::Reverse(s.asked.len()));
        let mut kept: Vec<(BTreeSet<String>, Subject)> = Vec::new();
        for s in out {
            let ids: BTreeSet<String> = s.asked.iter().map(Asked::id).collect();
            if !kept.iter().any(|(k, _)| ids.is_subset(k)) {
                kept.push((ids, s));
            }
        }
        kept.into_iter().map(|(_, s)| s).collect()
    }

    /// Requests of projects to the product `id` that contradict each other, or that only the
    /// strictest one of them meets.
    pub(super) fn conflicts_of(&self, index: &Index, id: &str) -> Vec<Value> {
        self.clashes_of(index, id, false)
    }

    /// The conflicts of a product; `settled`: those that the user found to be none.
    fn clashes_of(&self, index: &Index, id: &str, settled: bool) -> Vec<Value> {
        let Some(known) = self.clashes.get(id).filter(|c| !c.is_empty()) else {
            return vec![];
        };
        let mut out: Vec<Value> = Vec::new();
        for s in self.subjects(index, id) {
            let Some(c) = known.get(&s.of) else {
                continue;
            };
            if c.verdict == SAME || c.settled != settled {
                continue;
            };
            let needs = s.asked.iter().map(|a| {
                let from = &a.stand.relation.from;
                let stands = self.stands(from, a.need, None);
                let (delta, kind) = match a.stand.hit.filter(|_| a.differs()) {
                    Some(m) => (m.delta.as_str(), kind_of(&m.kind)),
                    None => ("", ""),
                };
                let item = self.map.item(from)?;
                let mut v = self.asked_row(item, a.need, &stands, (a.stand.status, delta, kind));
                v["named"] = json!(c.needs.contains(&a.id()));
                Some(v)
            });
            out.push(json!({
                "product": id, "name": self.name(id), "id": s.of,
                "verdict": c.verdict, "note": c.note, "kind": c.kind,
                "cap": s.cap.map(|c| json!({"id": c.id, "key": c.key, "text": c.text, "jira": c.doc.is_empty()})),
                "needs": needs.flatten().collect::<Vec<_>>(),
            }));
        }
        out.sort_by_key(|c| c["verdict"] != CONFLICT);
        out
    }

    /// The conflicts of all products.
    pub(super) fn conflicts(&self, index: &Index) -> Vec<Value> {
        self.clashes(index, false)
    }
    fn clashes(&self, index: &Index, settled: bool) -> Vec<Value> {
        let of = |i: &Item| self.clashes_of(index, &i.id, settled);
        let mut out: Vec<Value> = self.map.items.iter().flat_map(of).collect();
        out.sort_by_key(|c| c["verdict"] != CONFLICT);
        out
    }

    /// What projects ask for, over all products.
    pub fn requests_view(&self) -> Value {
        let index = self.index();
        json!({
            "repeated": self.repeated(),
            "conflicts": self.conflicts(&index),
            "settled": self.clashes(&index, true),
            // false until a comparison has looked for them
            "checked": self.asks.contains_key(ALL),
        })
    }
}

/// The verdict of the AI about a subject.
fn verdict(v: &ClashVerdict, s: &Subject) -> Option<Clash> {
    let said = v.verdict.trim().to_lowercase();
    let verdict = match said.as_str() {
        "" => return None,
        CONFLICT | "contradiction" | "conflicting" => CONFLICT,
        STRICTEST => STRICTEST,
        _ => SAME,
    };
    let mut out = Clash {
        verdict: verdict.into(),
        ..Default::default()
    };
    if verdict != SAME {
        let named = |a: &&Asked| {
            let mut all = v.requirements.iter();
            all.any(|k| k.trim().trim_matches(['[', ']']) == a.need.key)
        };
        out.needs = s.asked.iter().filter(named).map(Asked::id).collect();
        out.note = clip(v.note.trim(), 500);
        out.kind = kind_of(&v.kind).into();
    }
    Some(out)
}

impl Analyzer {
    /// After a comparison: which needs several items develop, and which requests to the products
    /// `of` contradict each other. `sides`: as they were read now, with their whole texts.
    /// `again`: also those that are known, except what the user decided. Returns how many groups
    /// could not be judged, and why.
    pub(super) async fn judge_requests(
        &self,
        followed: &[Followed],
        of: &BTreeSet<String>,
        sides: &HashMap<String, Side>,
        again: bool,
        tracker: &Tracker,
    ) -> Result<Judged> {
        let w = &World::load(self, followed)?;
        let unmet = w.unmet();
        let texts = unmet.iter().map(|u| {
            let (item, need) = (&u.item.id, u.need);
            (item.clone(), need.id.clone(), need.text.clone())
        });
        let all = sides
            .values()
            .flat_map(|s| s.abilities.iter().chain(&s.reqs));
        let known: Vec<&str> = all.map(|a| a.text.as_str()).collect();
        self.group_alike(&super::asks_key(ALL), &texts.collect::<Vec<_>>(), &known)
            .await?;
        let index = w.index();
        let whole = |item: &str, a: &Ability| {
            let read = sides.get(item).and_then(|s| s.ability(&a.id));
            let a = read.unwrap_or(a);
            clip(
                format!("{} {}", a.text, a.body.replace('\n', " ")).trim(),
                MAX_TEXT,
            )
        };
        let mut asked: Vec<(&String, Vec<Subject>, Clashes)> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut places: Vec<(usize, usize)> = Vec::new();
        let mut sum = Judged::default();
        for id in of {
            let subjects = w.subjects(&index, id);
            let known = w.clashes.get(id);
            if subjects.is_empty() && known.is_none_or(|k| k.is_empty()) {
                continue;
            }
            let mut found = Clashes::new();
            for (i, s) in subjects.iter().enumerate() {
                let old = known.and_then(|k| k.get(&s.of));
                if old.is_some_and(|c| !again || c.settled) {
                    continue;
                }
                if s.is_one_request() {
                    let same = Clash {
                        verdict: SAME.into(),
                        ..Default::default()
                    };
                    found.insert(s.of.clone(), same);
                    continue;
                }
                let mut text = format!("Product {} today: ", w.name(id));
                match s.cap {
                    Some(c) => text.push_str(&format!("{} {}", c.key, whole(id, c))),
                    None => text.push_str("nothing of it."),
                }
                for a in &s.asked {
                    let from = &a.stand.relation.from;
                    text.push_str(&format!(
                        "\n- [{}] {}: {}",
                        a.need.key,
                        w.name(from),
                        whole(from, a.need)
                    ));
                    let delta = a.stand.hit.map_or("", |m| m.delta.as_str());
                    match a.differs() {
                        true if delta.is_empty() => {}
                        true => text.push_str(&format!("\n  Differs from the product: {delta}")),
                        false => text.push_str("\n  The product does this today."),
                    }
                }
                places.push((asked.len(), i));
                entries.push(Entry {
                    project: w.map.item(id).map_or(String::new(), |i| i.project.clone()),
                    name: format!("clash:{id}>{}", s.asked[0].id()),
                    text,
                    ..Entry::default()
                });
            }
            asked.push((id, subjects, found));
        }
        let said = self
            .ask_about::<ClashVerdict>(&CLASH, &entries, tracker)
            .await;
        for (k, v) in &said.about {
            let (t, i) = places[*k];
            let (_, subjects, found) = &mut asked[t];
            found.extend(verdict(v, &subjects[i]).map(|c| (subjects[i].of.clone(), c)));
        }
        for (id, subjects, found) in asked {
            sum.checked += found.len();
            self.store.change_setting(&clash_key(id), |now| {
                // what was decided on the page while the comparison ran stays
                let mut all: Clashes = now
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                all.retain(|of, _| subjects.iter().any(|s| &s.of == of));
                for (of, c) in found {
                    if all.get(&of).is_none_or(|old| again && !old.settled) {
                        all.insert(of, c);
                    }
                }
                Ok(json!(all))
            })?;
        }
        sum.failed = entries.len().saturating_sub(said.about.len());
        sum.why = said.why;
        Ok(sum)
    }

    /// The user says that requests to a product do not contradict each other (`none`), or that
    /// they do after all.
    pub fn decide_conflict(&self, w: &World, id: &str, of: &str, none: bool) -> Result<()> {
        w.map.item(id).ok_or_else(|| anyhow!("no item {id}"))?;
        let there = w.subjects(&w.index(), id).iter().any(|s| s.of == of);
        let changed = || anyhow!("the requirements have changed: compare them again");
        if !there {
            return Err(changed());
        }
        self.store.change_setting(&clash_key(id), |now| {
            let mut all: Clashes = now
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            all.get_mut(of).ok_or_else(changed)?.settled = none;
            Ok(json!(all))
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::views::tests::{ability, chain, item, matched, relation, side_of};
    use super::super::{COVERED, OPEN};
    use super::*;

    /// KIOSK needs K-2, which SHOP does in part (S-2); APP needs A-1, which S-2 does as it is, and
    /// A-2, which SHOP does not have.
    fn world() -> World {
        let mut w = chain();
        w.map.items.push(item("APP", "project"));
        w.map.relations.push(relation("APP", "SHOP", "uses", ""));
        let app = side_of(vec![ability("A-1", &[]), ability("A-2", &[])]);
        w.sides.insert("APP".into(), app);
        w.fits.insert(
            "APP>SHOP".into(),
            matched(&[("A-1", COVERED, &["S-2"]), ("A-2", MISSING, &[])]),
        );
        w
    }

    fn judged(w: &mut World, verdict: &str, needs: &[&str]) -> String {
        let of = w.subjects(&w.index(), "SHOP")[0].of.clone();
        let c = Clash {
            verdict: verdict.into(),
            needs: needs.iter().map(|n| n.to_string()).collect(),
            note: "50 against 100".into(),
            kind: "limit".into(),
            settled: false,
        };
        w.clashes
            .insert("SHOP".into(), Clashes::from([(of.clone(), c)]));
        of
    }

    #[test]
    fn a_change_for_one_project_is_held_against_what_the_others_use() {
        let mut w = world();
        let index = w.index();
        let all = w.subjects(&index, "SHOP");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].cap.unwrap().id, "S-2");
        let ids: Vec<String> = all[0].asked.iter().map(Asked::id).collect();
        // the one that asks for a change comes first
        assert_eq!(ids, ["KIOSK>K-2", "APP>A-1"]);
        drop(all);
        drop(index);

        judged(&mut w, CONFLICT, &["KIOSK>K-2", "APP>A-1"]);
        let v = w.requests_view();
        assert_eq!(v["conflicts"][0]["product"], "SHOP");
        assert_eq!(v["conflicts"][0]["needs"][1]["named"], true);
        assert_eq!(v["conflicts"][0]["needs"][1]["delta"], "");
        // the user says that it is none
        let all = w.clashes.get_mut("SHOP").unwrap();
        all.values_mut().for_each(|c| c.settled = true);
        let v = w.requests_view();
        assert_eq!(v["conflicts"], json!([]));
        assert_eq!(v["settled"][0]["note"], "50 against 100");
        let all = w.clashes.get_mut("SHOP").unwrap();
        all.values_mut().for_each(|c| c.settled = false);
        // another text: the verdict no longer counts
        w.sides.get_mut("APP").unwrap().abilities[0].hash = "new".into();
        assert_eq!(w.requests_view()["conflicts"], json!([]));
    }

    #[test]
    fn requests_that_agree_are_not_shown() {
        let mut w = world();
        judged(&mut w, SAME, &[]);
        assert_eq!(w.requests_view()["conflicts"], json!([]));
    }

    #[test]
    fn what_all_projects_use_as_it_is_needs_no_verdict() {
        let mut w = world();
        let f = w.fits.get_mut("KIOSK>SHOP").unwrap();
        f.needs.get_mut("K-2").unwrap().status = COVERED.into();
        assert!(w.subjects(&w.index(), "SHOP").is_empty());
        // one project alone cannot contradict itself
        let mut w = chain();
        w.map.items.push(item("APP", "project"));
        assert!(w.subjects(&w.index(), "SHOP").is_empty());
    }

    #[test]
    fn a_need_that_another_product_provides_is_no_request() {
        let mut w = world();
        w.map.relations.push(relation("KIOSK", "PAY", "uses", ""));
        w.fits
            .insert("KIOSK>PAY".into(), matched(&[("K-2", COVERED, &["P-1"])]));
        assert!(w.subjects(&w.index(), "SHOP").is_empty());
    }

    #[test]
    fn the_same_needs_are_judged_once() {
        let mut w = world();
        // both needs also match S-1, and the texts alone say the same
        for (fit, need) in [("KIOSK>SHOP", "K-2"), ("APP>SHOP", "A-1")] {
            let m = w.fits.get_mut(fit).unwrap().needs.get_mut(need).unwrap();
            m.caps.insert("S-1".into(), "h-S-1".into());
        }
        assert_eq!(w.subjects(&w.index(), "SHOP").len(), 1);
    }

    #[test]
    fn needs_that_several_items_develop() {
        let mut w = world();
        assert_eq!(w.requests_view()["checked"], false);
        w.asks
            .insert(ALL.into(), vec![vec!["KIOSK>K-2".into(), "APP>A-2".into()]]);
        let v = w.requests_view();
        let g = &v["repeated"][0];
        assert_eq!(g["projects"], 2);
        assert_eq!(
            g["products"],
            json!([{"id": "SHOP", "name": "SHOP name", "projects": 2}])
        );
        assert_eq!(g["needs"][1]["status"], MISSING);
        // meanwhile the product has it: one project is left
        let f = w.fits.get_mut("APP>SHOP").unwrap();
        *f.needs.get_mut("A-2").unwrap() =
            matched(&[("A-2", COVERED, &["S-1"])]).needs["A-2"].clone();
        assert_eq!(w.requests_view()["repeated"], json!([]));
    }

    #[test]
    fn verdicts_name_needs_by_their_keys() {
        let w = world();
        let index = w.index();
        let s = &w.subjects(&index, "SHOP")[0];
        let said = |verdict: &str, keys: &[&str]| {
            let v = ClashVerdict {
                verdict: verdict.into(),
                requirements: keys.iter().map(|k| k.to_string()).collect(),
                note: " 50 against 100 ".into(),
                ..Default::default()
            };
            super::verdict(&v, s)
        };
        let c = said("Conflict", &["[K-2]", "A-1", "X-1"]).unwrap();
        assert_eq!(c.verdict, CONFLICT);
        assert_eq!(c.needs, ["KIOSK>K-2", "APP>A-1"]);
        assert_eq!(c.note, "50 against 100");
        assert_eq!(said("same", &["K-2"]).unwrap().needs, [""; 0]);
        assert!(said("", &[]).is_none());
        assert_eq!(OPEN, "open");
    }
}
