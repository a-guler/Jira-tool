//! What the pages show, made from what was read and compared. Nothing is asked of Jira or the AI.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::compare::{fit, is_open, state, wanted, Fit, Known, Match, Open};
use super::effort::{rates, Rates};
use super::groups::Groups;
use super::joint::{joints, Joints, Whole};
use super::judge::How;
use super::read::{project_of, side, Ability, Ran, Side};
use super::ready::{is_ready, waits_for};
use super::requests::{clashes, Clashes, ALL};
use super::terms::Terms;
use super::{asks_key, is_whole, pair, rank, tally, Followed, Item, Map, Relation};
use super::{CHECK, COVERED, ELSEWHERE, LATER, MISSING, OPEN, OWN, PARTIAL, UNFINISHED};
use crate::analyzer::Analyzer;
use crate::models::Version;
use crate::reading::{is_later, Reading};
use crate::release::{failed, passed};

/// Everything that is known, loaded once for a page.
pub struct World {
    pub map: Map,
    pub(super) sides: HashMap<String, Side>,
    pub(super) fits: HashMap<String, Fit>,
    /// Needs, or stories of variants, that ask for the same: by product or family
    pub(super) asks: HashMap<String, Vec<Vec<String>>>,
    /// Of the products that have groups of their own
    pub(super) groups: HashMap<String, Groups>,
    /// What the products an item uses cover together: by item
    pub(super) joints: HashMap<String, Joints>,
    /// Which requests to a product contradict each other: by product
    pub(super) clashes: HashMap<String, Clashes>,
    /// Minutes per test
    pub(super) rates: Rates,
    /// Test drafts that are not in Jira yet (id, title, status), by Jira project and story
    pub(super) drafts: Drafts,
    /// The terms that count for the needs of an item that uses products
    pub(super) terms: HashMap<String, Terms>,
    /// See [`Map::through`]
    pub(super) through: Vec<Relation>,
}

type Drafts = HashMap<(String, String), Vec<(i64, String, String)>>;

/// The first version with it, when the one that is used does not have it yet.
fn only_from(versions: &[Version], used: &str, with: &[String]) -> Option<String> {
    if used.is_empty() || with.is_empty() || with.iter().any(|v| !is_later(versions, used, v)) {
        return None;
    }
    let first = with
        .iter()
        .find(|v| !with.iter().any(|o| o != *v && !is_later(versions, v, o)));
    Some(first.unwrap_or(&with[0]).clone())
}

/// The first version with a capability, when the one that a relation uses does not have it yet.
fn first_with(to: &Side, r: &Relation, c: &Ability) -> Option<String> {
    let minds = to.rule.minds_versions();
    minds.then(|| only_from(&to.versions, &r.version, &c.versions))?
}

/// The needs that each capability covers: by item and capability.
pub(super) type Index<'a> = HashMap<(&'a str, &'a str), Vec<(&'a Relation, &'a Ability)>>;

/// Where a need stands with one product.
pub struct Stand<'a> {
    /// The need's id
    pub need: &'a str,
    pub relation: &'a Relation,
    pub status: &'a str,
    pub hit: Option<&'a Match>,
    pub caps: Vec<&'a Ability>,
    /// The version that covers it first, when an older one is used
    pub from_version: Option<String>,
    /// A capability that covers it is not finished in the product
    pub unfinished: bool,
    /// Those of `caps` that the project does not have yet: not finished, or only in a later version
    pub coming: HashSet<&'a str>,
    /// The need, or a capability that covers it, was changed since the comparison
    pub need_changed: bool,
    pub cap_changed: bool,
}

impl Stand<'_> {
    /// The capabilities that count as used: not those that are still to be checked.
    pub(super) fn used(&self) -> &[&Ability] {
        match self.status == CHECK {
            true => &[],
            false => &self.caps,
        }
    }

    /// Of these, those that the version in use has.
    pub(super) fn in_use(&self) -> impl Iterator<Item = &Ability> {
        let there = |c: &&&Ability| !self.coming.contains(c.id.as_str());
        self.used().iter().filter(there).copied()
    }

    /// The product has something for the need, but nothing of it in the version in use.
    pub(super) fn is_coming(&self) -> bool {
        !self.used().is_empty() && self.in_use().next().is_none()
    }
}

/// How the tests linked with a requirement went, wherever they were run: passed when every one of
/// them has passed.
pub(super) fn verified<'a>(
    tests: impl Iterator<Item = &'a String>,
    results: &'a Side,
) -> &'static str {
    outcome(tests, |t| results.results.get(t), "")
}

/// How tests went by the results `of` gives: passed when every one of them has passed. One that
/// passed before the day `since`, with an earlier version of a product, is to be repeated.
fn outcome<'a>(
    tests: impl Iterator<Item = &'a String>,
    of: impl Fn(&str) -> Option<&'a Ran>,
    since: &str,
) -> &'static str {
    let (mut any, mut all, mut bad, mut old) = (false, true, false, false);
    for t in tests {
        any = true;
        let ran = of(t);
        old |= ran.is_some_and(|r| r.is_before(since));
        let r = ran.map_or("", |r| r.status.as_str());
        bad |= failed(r);
        all &= passed(r);
    }
    match (any, bad, all) {
        (false, ..) => "no_test",
        (_, true, _) => "failed",
        (_, _, true) if old => "repeat",
        (_, _, true) => "passed",
        _ => "not_run",
    }
}

/// Since when the versions in use are those of now, of the products that have something for a need.
pub(super) fn since<'a>(stands: &'a [Stand]) -> &'a str {
    let of = stands.iter().filter(|s| !s.used().is_empty());
    of.map(|s| s.relation.since.as_str()).max().unwrap_or("")
}

/// How a need was tested in the project `mine`: by the tests linked with it, or without any by
/// those of the product where that covers all of it. What no product covers alone, the project has
/// to test itself: no product test shows that several products do it together. The tests of a
/// product come from a match, so they never outweigh those linked with the need: a failed one is
/// named, see `failures`.
pub(super) fn verified_need(n: &Ability, stands: &[Stand], mine: &Side) -> &'static str {
    let theirs = |s: &Stand| -> Vec<String> {
        let of = s.used().iter().flat_map(|c| c.tests.clone());
        of.collect()
    };
    match stands.first() {
        Some(s) if n.tests.is_empty() && is_whole(s.status) => {
            // how a product's test went in the product says nothing about the project
            outcome(theirs(s).iter(), |t| mine.ran_here(t), &s.relation.since)
        }
        _ => outcome(n.tests.iter(), |t| mine.results.get(t), since(stands)),
    }
}

/// How far a delta is: tested when the project's tests for it have passed, implemented when its
/// story is done in Jira, else open. A delta that is tested is closed.
pub(super) fn delta_state(n: &Ability, verified: &str) -> &'static str {
    match verified {
        "passed" => "tested",
        // it was tested with an earlier version of the product
        "repeat" => "implemented",
        _ if n.done => "implemented",
        _ => "open",
    }
}

impl World {
    pub fn load(a: &Analyzer, followed: &[Followed]) -> Result<Self> {
        Self::with(a, a.portfolio_map(followed)?)
    }

    /// With another map than the one that is kept.
    pub(super) fn with(a: &Analyzer, map: Map) -> Result<Self> {
        Self::read_by(a, map, &a.s.reading)
    }

    /// With other rules for the versions than those that are kept, too.
    pub fn read_by(a: &Analyzer, map: Map, rules: &Reading) -> Result<Self> {
        let today = crate::dates::today().to_string();
        let (mut sides, mut fits, mut asks) = (HashMap::new(), HashMap::new(), HashMap::new());
        let (mut groups, mut joint, mut clash) = (HashMap::new(), HashMap::new(), HashMap::new());
        for i in &map.items {
            let own = super::groups::groups(&a.store, &i.id)?;
            if let Some(mut s) = side(&a.store, &i.id)? {
                own.iter().for_each(|m| m.mark(&mut s));
                rules.versions(&i.project, &mut s.versions, &today);
                s.follow(map.rule(i));
                sides.insert(i.id.clone(), s);
            }
            groups.extend(own.map(|m| (i.id.clone(), m)));
            joint.insert(i.id.clone(), joints(&a.store, &i.id)?);
            clash.insert(i.id.clone(), clashes(&a.store, &i.id)?);
            if let Some(v) = a.store.get_setting(&asks_key(&i.id))? {
                asks.insert(i.id.clone(), serde_json::from_value(v).unwrap_or_default());
            }
        }
        let through = map.through();
        for r in map.relations.iter().chain(&map.variants()).chain(&through) {
            if let Some(f) = fit(&a.store, r)? {
                fits.insert(r.id(), f);
            }
        }
        let families = map.families();
        let of_families = families.iter().map(super::family::Family::key);
        for key in of_families.chain([ALL.to_string()]) {
            if let Some(v) = a.store.get_setting(&asks_key(&key))? {
                asks.insert(key, serde_json::from_value(v).unwrap_or_default());
            }
        }
        let mut terms = HashMap::new();
        for r in map.relations.iter().filter(|r| !r.makes()) {
            if !terms.contains_key(&r.from) {
                terms.insert(r.from.clone(), Terms::of(&a.store, &map, &r.from)?);
            }
        }
        let mut drafts = Drafts::new();
        for d in a.store.waiting_drafts()? {
            let of = drafts.entry((d.project, d.covers)).or_default();
            of.push((d.id, d.title, d.status));
        }
        Ok(World {
            map,
            sides,
            fits,
            asks,
            groups,
            joints: joint,
            clashes: clash,
            rates: rates(&a.store)?,
            drafts,
            terms,
            through,
        })
    }

    /// Of data at hand, for tests.
    #[cfg(test)]
    pub(crate) fn of(map: Map, sides: Vec<(&str, Side)>, fits: Vec<(&str, Fit)>) -> Self {
        let ruled = |(k, mut s): (&str, Side)| {
            if let Some(i) = map.item(k) {
                s.follow(map.rule(i));
            }
            (k.to_string(), s)
        };
        World {
            sides: sides.into_iter().map(ruled).collect(),
            through: map.through(),
            map,
            fits: fits.into_iter().map(|(k, f)| (k.into(), f)).collect(),
            asks: HashMap::new(),
            groups: HashMap::new(),
            joints: HashMap::new(),
            clashes: HashMap::new(),
            rates: Rates::default(),
            drafts: Drafts::new(),
            terms: HashMap::new(),
        }
    }

    pub(super) fn fit(&self, r: &Relation) -> Option<&Fit> {
        self.fits.get(&r.id())
    }

    pub fn side(&self, id: &str) -> Option<&Side> {
        self.sides.get(id)
    }

    pub(super) fn needs(&self, id: &str) -> &[Ability] {
        match (self.map.item(id), self.sides.get(id)) {
            (Some(i), Some(s)) => s.needs(i),
            _ => &[],
        }
    }

    /// The Jira project of an item.
    fn project_of(&self, id: &str) -> String {
        self.map
            .item(id)
            .map_or(String::new(), |i| i.project.clone())
    }

    pub(super) fn offers(&self, id: &str) -> &[Ability] {
        match (self.map.item(id), self.sides.get(id)) {
            (Some(i), Some(s)) => s.offers(i),
            _ => &[],
        }
    }

    pub(super) fn index(&self) -> Index<'_> {
        let mut out: Index = HashMap::new();
        for r in self.map.relations.iter().chain(&self.through) {
            let Some(f) = self.fit(r) else { continue };
            for n in self.needs(&r.from) {
                let hit = f.needs.get(&n.id).filter(|m| m.standing() != CHECK);
                for c in hit.into_iter().flat_map(|m| m.caps.keys()) {
                    let of = out.entry((r.to.as_str(), c.as_str())).or_default();
                    of.push((r, n));
                }
            }
        }
        out
    }

    /// The items `id` uses.
    fn used_by<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Relation> {
        self.map.relations.iter().filter(move |r| r.from == id)
    }
    /// The items that use `id`, or that it was made in.
    fn users_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Relation> {
        self.map.relations.iter().filter(move |r| r.to == id)
    }

    /// With those that use it through another product, where the user has confirmed a match.
    pub(super) fn all_users_of<'a>(&'a self, index: &Index, id: &'a str) -> Vec<&'a Relation> {
        let passed = |r: &&Relation| {
            let mut all = index.iter().filter(|((to, _), _)| *to == id);
            r.to == id && all.any(|(_, by)| by.iter().any(|(x, _)| std::ptr::eq(*x, *r)))
        };
        let through = self.through.iter().filter(passed);
        self.users_of(id).chain(through).collect()
    }

    /// Where a need stands with the product of a relation.
    pub fn stand<'a>(&'a self, r: &'a Relation, n: &'a Ability) -> Stand<'a> {
        let (status, hit) = state(self.fit(r), &n.id);
        let mut out = Stand {
            need: &n.id,
            relation: r,
            status,
            hit,
            caps: vec![],
            from_version: None,
            unfinished: false,
            coming: HashSet::new(),
            need_changed: hit.is_some_and(|m| m.hash != n.hash),
            cap_changed: false,
        };
        let (Some(m), Some(to)) = (hit, self.sides.get(&r.to)) else {
            return out;
        };
        for (id, hash) in &m.caps {
            match to.ability(id) {
                Some(c) => {
                    out.cap_changed |= &c.hash != hash;
                    out.caps.push(c);
                }
                // it is no longer in Jira
                None => out.cap_changed = true,
            }
        }
        let firsts: Vec<Option<String>> = out.caps.iter().map(|c| first_with(to, r, c)).collect();
        for (c, first) in out.caps.iter().zip(&firsts) {
            let ready = is_ready(to, c);
            out.unfinished |= !ready;
            if !ready || first.is_some() {
                out.coming.insert(&c.id);
            }
        }
        // some of what covers it is only in a later version
        out.from_version = firsts.into_iter().flatten().next();
        if out.status == COVERED {
            out.status = match (out.unfinished, &out.from_version) {
                (true, _) => UNFINISHED,
                (_, Some(_)) => LATER,
                _ => COVERED,
            };
        }
        out
    }

    /// Where a need of `id` stands with all it uses, or with the product `only`: the best counts.
    pub(super) fn stands<'a>(
        &'a self,
        id: &'a str,
        n: &'a Ability,
        only: Option<&str>,
    ) -> Vec<Stand<'a>> {
        let mut v: Vec<Stand> = self
            .used_by(id)
            .filter(|r| only.is_none_or(|o| r.to == o))
            .map(|r| self.stand(r, n))
            .collect();
        if only.is_none() {
            self.stand_through(id, n, &mut v);
        }
        v.sort_by_key(|s| std::cmp::Reverse(rank(s.status)));
        v
    }

    /// Add where a need stands with the products that `id` uses only through others: those the user
    /// has confirmed, and while the products it uses (`v`) have nothing, what is to be checked.
    fn stand_through<'a>(&'a self, id: &str, n: &'a Ability, v: &mut Vec<Stand<'a>>) {
        let mut left = None;
        for r in self.through.iter().filter(|r| r.from == id) {
            let hit = self.fit(r).and_then(|f| f.needs.get(&n.id));
            let counts = match hit.and_then(Match::is_passed_on) {
                None => false,
                Some(true) => true,
                Some(false) => {
                    *left.get_or_insert_with(|| super::compare::is_left(v.iter().map(|s| s.hit)))
                }
            };
            if counts {
                v.push(self.stand(r, n));
            }
        }
    }

    /// The names of the items between the two of a relation.
    pub(super) fn via(&self, r: &Relation) -> String {
        let names: Vec<String> = r.via.iter().map(|id| self.name(id)).collect();
        names.join(" → ")
    }

    pub(super) fn overall(stands: &[Stand]) -> &'static str {
        match stands.first().map_or(OPEN, |s| s.status) {
            COVERED => COVERED,
            LATER => LATER,
            UNFINISHED => UNFINISHED,
            PARTIAL => PARTIAL,
            OWN => OWN,
            MISSING => MISSING,
            CHECK => CHECK,
            _ => OPEN,
        }
    }

    /// What the project has to add for a need, and what that is about.
    pub(super) fn delta<'a>(whole: &Whole<'a>, stands: &[Stand<'a>]) -> (&'a str, &'a str) {
        if whole.status != PARTIAL && whole.status != MISSING {
            return ("", "");
        }
        if let Some(j) = whole.joint {
            return (&j.delta, &j.kind);
        }
        let hits = || stands.iter().filter(|s| s.status == whole.status);
        let hits = || hits().filter_map(|s| s.hit);
        let hit = hits().find(|m| !m.delta.is_empty()).or(hits().next());
        hit.map_or(("", ""), |m| (&m.delta, super::kind_of(&m.kind)))
    }

    pub(super) fn name(&self, id: &str) -> String {
        self.map.item(id).map_or(id.to_string(), |i| i.name.clone())
    }

    fn ran(&self, id: &str, test: &str) -> Value {
        Self::result(self.sides.get(id).and_then(|s| s.results.get(test)))
    }

    fn result(r: Option<&Ran>) -> Value {
        r.map_or(
            Value::Null,
            |r| json!({"status": r.status, "execution": r.execution}),
        )
    }

    pub(super) fn test_row(&self, of: &str, project: &str, key: &str) -> Value {
        let summary = [of, project]
            .iter()
            .filter_map(|id| self.sides.get(*id)?.tests.get(key))
            .next();
        json!({
            "key": key, "summary": summary, "of": of,
            // its last result where it belongs, and in the project
            "result": self.ran(of, key),
            "here": if of == project { self.ran(of, key) } else { Self::result(self.sides.get(project).and_then(|s| s.ran_here(key))) },
        })
    }

    /// Mark the result in the project `id` of a test (`test_row`) that passed before `since`.
    pub(super) fn repeat(&self, row: &mut Value, id: &str, since: &str) {
        let ran = |t: &str| self.sides.get(id)?.results.get(t);
        let old = row["key"].as_str().and_then(ran);
        let old = old.is_some_and(|r| passed(&r.status) && r.is_before(since));
        if old && !row["here"].is_null() {
            row["here"]["repeat"] = json!(true);
        }
    }

    // ------------------------------------------------------------ overview

    pub fn overview(&self) -> Value {
        let index = self.index();
        let figures = |i: &Item| self.figures(i, &index);
        let items: Vec<Value> = self.map.items.iter().map(figures).collect();
        let relations: Vec<Value> = self
            .map
            .relations
            .iter()
            .map(|r| {
                let stands = self.concerned(r);
                let used: HashSet<&str> = stands
                    .iter()
                    .flat_map(|s| s.in_use().map(|c| c.id.as_str()))
                    .collect();
                json!({
                    "from": r.from, "to": r.to, "kind": r.kind, "version": r.version, "since": r.since,
                    "counts": tally(stands.iter().map(|s| s.status)),
                    "capabilities_used": used.len(),
                    "capabilities": self.offers(&r.to).len(),
                    "checked_at": self.fit(r).map(|f| f.checked_at.clone()),
                    "changed": stands.iter().filter(|s| s.cap_changed).count(),
                })
            })
            .collect();
        json!({
            "items": items,
            "relations": relations,
            "families": self.families(),
            "repeated": self.repeated().len(),
            "conflicts": self.conflicts(&index).iter().map(|c| json!({
                "product": c["product"], "verdict": c["verdict"],
                "projects": c["needs"].as_array().into_iter().flatten()
                    .filter_map(|n| n["item"].as_str()).collect::<BTreeSet<_>>(),
            })).collect::<Vec<_>>(),
            "overlooked": self.all_overlooked(),
            "available": self.map.available,
            "suggestions": self.suggestions(),
            "dismissed": self.map.dismissed,
            "unread": self.map.items.iter().filter(|i| !self.sides.contains_key(&i.id))
                .map(|i| i.id.clone()).collect::<Vec<_>>(),
            "read_at": self.sides.values().map(|s| s.read_at.as_str()).filter(|t| !t.is_empty()).min(),
            "notes": self.sides.values().flat_map(|s| s.notes.clone())
                .collect::<BTreeSet<_>>(),
        })
    }

    /// Whether a relation was compared before.
    pub fn was_compared(&self, r: &Relation) -> bool {
        self.fit(r).is_some_and(|f| !f.checked_at.is_empty())
    }

    /// Where the needs of a project stand with one product: without those that do not concern it,
    /// as another product provides them or is the one that should.
    fn concerned<'a>(&'a self, r: &'a Relation) -> Vec<Stand<'a>> {
        let of = |n| {
            let s = self.stand(r, n);
            let elsewhere = match s.status {
                ELSEWHERE => true,
                MISSING | OPEN if !r.makes() => {
                    let all = self.stands(&r.from, n, None);
                    all.first().is_some_and(|x| rank(x.status) >= rank(PARTIAL))
                }
                _ => false,
            };
            (!elsewhere).then_some(s)
        };
        self.needs(&r.from).iter().filter_map(of).collect()
    }

    fn known<'a>(&'a self, r: &Relation) -> Known<'a> {
        Known::new(self.fits.get(&r.id()), self.offers(&r.to)).with_terms(self.terms.get(&r.from))
    }

    /// Needs of an item that a comparison would look at, at most: where only the products have
    /// something new, it first looks for what is like it.
    pub(super) fn to_compare(&self, id: &str) -> usize {
        let (makes, uses): (Vec<&Relation>, Vec<&Relation>) =
            self.used_by(id).partition(|r| r.makes());
        let known: Vec<Known> = uses.iter().map(|r| self.known(r)).collect();
        let joints = self.joints.get(id);
        let together = |n: &Ability| {
            let j = joints.and_then(|j| j.get(&n.id));
            j.is_some_and(|j| j.status == COVERED)
        };
        let open = |n: &&Ability| is_open(How::Uses, n, &known, together(n)) != Open::No;
        let of_uses = match uses.is_empty() {
            true => 0,
            false => self.needs(id).iter().filter(open).count(),
        };
        let of_makes = makes.iter().map(|r| {
            let known = [self.known(r)];
            let open = |n: &&Ability| is_open(How::Makes, n, &known, false) != Open::No;
            self.needs(id).iter().filter(open).count()
        });
        of_uses + of_makes.sum::<usize>()
    }

    /// Stories of a variant that a comparison with the other one would look at, at most.
    pub(super) fn variants_to_compare(&self, r: &Relation) -> usize {
        let known = [self.known(r)];
        let open = |n: &&Ability| is_open(How::Variant, n, &known, false) != Open::No;
        match (self.map.item(&r.from), self.sides.get(&r.from)) {
            (Some(i), Some(s)) => wanted(r, i, s).iter().filter(open).count(),
            _ => 0,
        }
    }

    /// How far products provide what an item needs, its deltas and its test results. The first
    /// two are null for an item that uses no product.
    pub(super) fn standing(&self, i: &Item) -> Value {
        let uses = self.used_by(&i.id).next().is_some();
        let counts = uses.then(|| {
            let of = |n| self.whole(&i.id, n, &self.stands(&i.id, n, None)).status;
            tally(self.needs(&i.id).iter().map(of))
        });
        let deltas = uses.then(|| self.deltas(i));
        json!({"counts": counts, "deltas": deltas, "tested": self.tested(i, uses)})
    }

    fn figures(&self, i: &Item, index: &Index) -> Value {
        let side = self.sides.get(&i.id);
        let uses: Vec<&Relation> = self.used_by(&i.id).collect();
        let users: Vec<&Relation> = self.users_of(&i.id).collect();
        let needs = self.needs(&i.id);
        let stands = self.standing(i);
        let all = side.map_or(&[][..], |s| &s.abilities);
        let tested = all.iter().filter(|a| !a.tests.is_empty()).count();
        let open: BTreeSet<&str> = all
            .iter()
            .flat_map(|a| &a.issues)
            .chain(side.map_or(&[][..], |s| &s.loose))
            .filter(|t| t.open)
            .map(|t| t.key.as_str())
            .collect();
        let offers = self.offers(&i.id);
        let usage = (!users.is_empty()).then(|| self.usage(index, &i.id));
        json!({
            "id": i.id, "name": i.name, "kind": i.kind, "project": i.project,
            "components": i.components, "basis": i.basis,
            "customer": i.customer, "family": i.family,
            "read_at": side.map(|s| s.read_at.clone()),
            "stories": all.len(), "with_test": tested,
            "requirements": side.map_or(0, |s| s.reqs.len()),
            "needs": needs.len(), "to_compare": self.to_compare(&i.id),
            "by_specs": side.is_some_and(|s| !s.reqs.is_empty() && std::ptr::eq(s.needs(i), &s.reqs[..])),
            "counts": stands["counts"], "deltas": stands["deltas"],
            "minutes_left": if uses.is_empty() { None } else { self.minutes_left(&i.id) },
            "open_issues": open.len(),
            "uses": uses.iter().map(|r| r.to.clone()).collect::<Vec<_>>(),
            "used_by": users.iter().map(|r| r.from.clone()).collect::<Vec<_>>(),
            "capabilities": offers.len(),
            "capabilities_used": usage.as_ref().map_or(0, |u| u.used),
            // why the others that matched are not in use
            "usage": usage,
            "tested": stands["tested"],
            "groups": if users.is_empty() && !i.is_product() { vec![] } else { self.groups_in_short(i, index) },
            "versions": side.map(|s| s.versions.iter().map(|v| v.name.clone()).collect::<Vec<_>>()),
        })
    }

    /// The requirements that use a capability of `of`, in a version that has it.
    pub(super) fn using<'a>(
        &'a self,
        index: &'a Index<'a>,
        of: &'a str,
        c: &'a Ability,
    ) -> impl Iterator<Item = (&'a Relation, &'a Ability)> {
        let by = index.get(&(of, c.id.as_str())).into_iter().flatten();
        by.copied()
            .filter(|(r, n)| !self.stand(r, n).coming.contains(c.id.as_str()))
    }

    /// Relations the links in Jira speak for, and projects with links that are not followed.
    fn suggestions(&self) -> Value {
        let related: HashSet<(&str, &str)> = self
            .map
            .relations
            .iter()
            .flat_map(|r| {
                [
                    (r.from.as_str(), r.to.as_str()),
                    (r.to.as_str(), r.from.as_str()),
                ]
            })
            .collect();
        let mut links: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut strangers: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
        for a in &self.map.items {
            let Some(s) = self.sides.get(&a.id) else {
                continue;
            };
            for (key, n) in &s.outside {
                let of: Vec<&Item> = self
                    .map
                    .items
                    .iter()
                    .filter(|b| b.project == project_of(key))
                    .collect();
                if of.is_empty() {
                    let e = strangers.entry(project_of(key).to_string()).or_default();
                    e.0 += n;
                    e.1.insert(a.id.clone());
                }
                for b in of {
                    // of a project in parts, only the part that has the story
                    let there = b.components.is_empty()
                        || self
                            .sides
                            .get(&b.id)
                            .is_some_and(|s| s.ability(key).is_some());
                    if there {
                        *links.entry((a.id.clone(), b.id.clone())).or_default() += n;
                    }
                }
            }
        }
        let mut out = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for (a, b) in links.keys() {
            if related.contains(&(a.as_str(), b.as_str())) || seen.contains(&(b.clone(), a.clone()))
            {
                continue;
            }
            seen.insert((a.clone(), b.clone()));
            let of = |x: &str, y: &str| links.get(&(x.into(), y.into())).copied().unwrap_or(0);
            let (from, to) = match self.first_uses_second(a, b) {
                true => (a, b),
                false => (b, a),
            };
            let down = |x: &str, y: &str| self.map.dismissed.contains(&pair(x, y));
            if down(from, to) || down(to, from) {
                continue;
            }
            // a link is on both issues: the side that lists more of them was read more fully
            out.push(json!({"from": from, "to": to, "links": of(a, b).max(of(b, a))}));
        }
        out.sort_by_key(|s| std::cmp::Reverse(s["links"].as_u64()));
        let strangers: Vec<Value> = strangers
            .into_iter()
            .map(|(p, (n, by))| json!({"project": p, "links": n, "by": by}))
            .collect();
        json!({"relations": out, "projects": strangers, "families": self.family_suggestions()})
    }

    /// Which of two related items uses the other: the project uses the product. Without kinds,
    /// the one that runs tests of the other; else the one with less finished; else the smaller.
    fn first_uses_second(&self, a: &str, b: &str) -> bool {
        let project = |id: &str| match self.map.item(id).map_or("", |i| i.kind.as_str()) {
            "project" => 2,
            "product" => 0,
            _ => 1,
        };
        let runs_tests_of = |x: &str, y: &str| {
            let (Some(x), Some(y)) = (self.sides.get(x), self.sides.get(y)) else {
                return 0;
            };
            let theirs = y.tests.keys();
            theirs.filter(|t| x.ran_here(t).is_some()).count()
        };
        let unfinished = |id: &str| {
            let all = self.sides.get(id).map_or(&[][..], |s| &s.abilities);
            let open = all.iter().filter(|s| !s.done).count();
            100 * open / all.len().max(1)
        };
        project(a)
            .cmp(&project(b))
            .then(runs_tests_of(a, b).cmp(&runs_tests_of(b, a)))
            .then(unfinished(a).cmp(&unfinished(b)))
            .then(self.offers(b).len().cmp(&self.offers(a).len()))
            .is_ge()
    }

    // ------------------------------------------------------------ a project's needs

    /// What `id` needs, how far the products it uses cover it, and how to test it. `only`: with
    /// one of the products.
    pub fn needs_view(&self, id: &str, only: Option<&str>) -> Result<Value> {
        let item = self
            .map
            .item(id)
            .ok_or_else(|| anyhow!("no item {id}"))?
            .clone();
        let empty = Side::default();
        let mine = self.sides.get(id).unwrap_or(&empty);
        // with one product: only what concerns it
        let of = only.and_then(|o| self.used_by(id).find(|r| r.to == o));
        let of: Option<HashSet<&str>> = of.map(|r| {
            let of = self.concerned(r).into_iter();
            of.map(|s| s.need).collect()
        });
        let rows: Vec<Value> = (self.needs(id).iter())
            .filter(|n| of.as_ref().is_none_or(|of| of.contains(n.id.as_str())))
            .map(|n| self.need_row(&item, mine, n, only))
            .collect();
        let states = |rows: &[&Value]| {
            let of: Vec<String> = rows
                .iter()
                .map(|r| r["status"].as_str().unwrap_or(OPEN).to_string())
                .collect();
            tally(of.iter().map(String::as_str))
        };
        let mut areas: Vec<(String, Vec<&Value>)> = Vec::new();
        for r in &rows {
            let area = r["area"].as_str().unwrap_or("");
            match areas.iter_mut().find(|(a, _)| a == area) {
                Some((_, v)) => v.push(r),
                None => areas.push((area.to_string(), vec![r])),
            }
        }
        // what stands under no part comes last
        areas.sort_by_key(|(a, _)| a.is_empty());
        let areas: Vec<Value> = areas
            .iter()
            .map(|(a, rows)| json!({"name": a, "counts": states(rows)}))
            .collect();
        let products: Vec<Value> = self
            .used_by(id)
            .map(|r| {
                let of = self.concerned(r);
                let used: BTreeSet<&str> = of
                    .iter()
                    .flat_map(|s| s.in_use().map(|c| c.id.as_str()))
                    .collect();
                json!({
                    "id": r.to, "name": self.name(&r.to), "kind": r.kind, "version": r.version,
                    "counts": tally(of.iter().map(|s| s.status)),
                    "capabilities": self.offers(&r.to).len(), "capabilities_used": used.len(),
                    "groups": self.groups_used(r, &used),
                    "checked_at": self.fit(r).map(|f| f.checked_at.clone()),
                    "upgrade": self.upgrade(r, &of),
                })
            })
            .collect();
        let scope = self.scope(id, only);
        Ok(json!({
            "id": id, "name": item.name, "kind": item.kind, "project": item.project,
            "by_specs": !mine.reqs.is_empty() && std::ptr::eq(mine.needs(&item), &mine.reqs[..]),
            "counts": states(&rows.iter().collect::<Vec<_>>()),
            "areas": areas, "products": products, "needs": rows,
            "effort": self.effort(&scope),
            "scope": scope,
            "read_at": mine.read_at,
        }))
    }

    /// The deltas of an item by their state.
    fn deltas(&self, i: &Item) -> Value {
        let mut n: BTreeMap<&str, usize> = ["open", "implemented", "tested"].map(|s| (s, 0)).into();
        let none = Side::default();
        let mine = self.sides.get(&i.id).unwrap_or(&none);
        for x in self.needs(&i.id) {
            let stands = self.stands(&i.id, x, None);
            let status = self.whole(&i.id, x, &stands).status;
            if status == PARTIAL || status == MISSING {
                let state = delta_state(x, verified_need(x, &stands, mine));
                *n.entry(state).or_default() += 1;
            }
        }
        json!(n)
    }

    /// The tests of a need that failed in the project: its own, and those of the products.
    fn failures(&self, mine: &Side, n: &Ability, stands: &[Stand]) -> Vec<Value> {
        fn bad(r: Option<&Ran>) -> Option<&Ran> {
            r.filter(|r| failed(&r.status))
        }
        let own = n.tests.iter();
        let own = own.filter_map(|t| Some((t, bad(mine.results.get(t))?, None)));
        let mut out: Vec<(&String, &Ran, Option<String>)> = own.collect();
        for s in stands {
            for t in s.used().iter().flat_map(|c| &c.tests) {
                if let Some(r) = bad(mine.ran_here(t)).filter(|_| !out.iter().any(|x| x.0 == t)) {
                    out.push((t, r, Some(self.name(&s.relation.to))));
                }
            }
        }
        let row = |(t, r, of): (&String, &Ran, Option<String>)| json!({"key": t, "execution": r.execution, "of": of});
        out.into_iter().map(row).collect()
    }

    pub(super) fn need_row(
        &self,
        item: &Item,
        mine: &Side,
        n: &Ability,
        only: Option<&str>,
    ) -> Value {
        let stands = self.stands(&item.id, n, only);
        let whole = self.whole(&item.id, n, &stands);
        let (delta, kind) = Self::delta(&whole, &stands);
        let verified = verified_need(n, &stands, mine);
        let differs = whole.status == PARTIAL || whole.status == MISSING;
        let theirs: Vec<(&str, &String)> = stands
            .iter()
            .flat_map(|s| {
                let of = s.relation.to.as_str();
                s.used()
                    .iter()
                    .flat_map(move |c| c.tests.iter().map(move |t| (of, t)))
            })
            .collect();
        let by: Vec<Value> = stands
            .iter()
            .map(|s| {
                json!({
                    "to": s.relation.to, "name": self.name(&s.relation.to),
                    "via": self.via(s.relation),
                    "status": s.status,
                    // what the comparison said, where it is still to be checked
                    "found": s.hit.map(|m| m.status.clone()),
                    "delta": s.hit.map(|m| m.delta.clone()).unwrap_or_default(),
                    "kind": s.hit.map(|m| m.kind.clone()).unwrap_or_default(),
                    "how": s.hit.map(|m| m.how.clone()).unwrap_or_default(),
                    "from_version": s.from_version, "used_version": s.relation.version,
                    "coming": s.is_coming(), "unfinished": s.unfinished,
                    "need_changed": s.need_changed, "cap_changed": s.cap_changed,
                    "quote": s.hit.map(|m| m.quote.clone()).unwrap_or_default(),
                    "caps": s.caps.iter().map(|c| json!({
                        "id": c.id, "key": c.key, "text": c.text, "area": c.area,
                        "status_jira": c.status,
                        "waits": self.sides.get(&s.relation.to).and_then(|to| waits_for(to, c)),
                        "versions": c.versions,
                        "tests": c.tests.len(),
                        "open_issues": c.issues.iter().filter(|t| t.open).count(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({
            "id": n.id, "key": n.key, "text": n.text, "area": n.area, "doc": n.doc,
            "jira": n.doc.is_empty(),
            "stories": n.stories, "status_jira": n.status, "done": n.done,
            "status": whole.status,
            "delta": delta, "kind": kind,
            "state": if differs { delta_state(n, verified) } else { "" },
            "together": self.together(&stands), "joint": whole.joint.map(|j| j.how.as_str()),
            "by": by,
            "tests": n.tests.len(), "product_tests": theirs.len(),
            "failures": self.failures(mine, n, &stands),
            "verified": verified,
            "drafts": self.drafts_of(&item.project, &item.id, n).len(),
            // the story that a test of it is linked with
            "story": self.story_of(&item.id, &n.id),
        })
    }

    /// What a move from the version that is used to the newest one would bring.
    fn upgrade(&self, r: &Relation, stands: &[Stand]) -> Value {
        let Some(to) = self.sides.get(&r.to).filter(|_| !r.version.is_empty()) else {
            return Value::Null;
        };
        let newer = |vs: &[String]| only_from(&to.versions, &r.version, vs).is_some();
        let new = |c: &&Ability| first_with(to, r, c).is_some();
        let new: Vec<&Ability> = to.abilities.iter().filter(new).collect();
        let mut fixes: BTreeMap<&str, &str> = BTreeMap::new();
        for t in to.abilities.iter().flat_map(|c| &c.issues) {
            if !t.open && newer(&t.fixed_in) {
                fixes.insert(&t.key, &t.summary);
            }
        }
        let versions: Vec<&str> = to
            .versions
            .iter()
            .map(|v| v.name.as_str())
            .filter(|v| is_later(&to.versions, &r.version, v))
            .collect();
        if versions.is_empty() {
            return Value::Null;
        }
        json!({
            "versions": versions,
            "needs": stands.iter()
                .filter(|s| s.from_version.is_some())
                .filter(|s| matches!(s.status, LATER | UNFINISHED) || s.is_coming())
                .count(),
            "capabilities": new.iter().map(|c| json!({"key": c.key, "text": c.text})).collect::<Vec<_>>(),
            "fixes": fixes.iter().map(|(k, s)| json!({"key": k, "summary": s})).collect::<Vec<_>>(),
        })
    }

    /// The first version after the one in use that has a capability; none: it is not finished.
    pub(super) fn first_with<'a>(&'a self, r: &Relation, c: &'a Ability) -> Option<&'a str> {
        let to = self.sides.get(&r.to)?;
        let first = first_with(to, r, c)?;
        c.versions.iter().find(|v| **v == first).map(String::as_str)
    }

    /// What to test in the project: the product's tests for what it covers, tests for the
    /// differences, and complete tests for what only the project has.
    pub fn scope(&self, id: &str, only: Option<&str>) -> Value {
        let (mut reuse, mut delta, mut full) = (Vec::new(), Vec::new(), Vec::new());
        let mut unclear = 0;
        let mut again: BTreeMap<&str, (&str, BTreeSet<&str>)> = BTreeMap::new();
        // tests of what the version in use does not have yet: from which version on
        let mut coming: BTreeMap<&str, (&str, BTreeSet<&str>, Option<&str>)> = BTreeMap::new();
        for n in self.needs(id) {
            let stands = self.stands(id, n, only);
            let whole = self.whole(id, n, &stands);
            let status = whole.status;
            if status == OPEN || status == CHECK {
                unclear += usize::from(status == CHECK);
                continue;
            }
            let mut from_product: Vec<&str> = Vec::new();
            for s in stands.iter().filter(|s| rank(s.status) >= rank(PARTIAL)) {
                let to = &s.relation.to;
                for c in &s.caps {
                    let first = match s.coming.contains(c.id.as_str()) {
                        true => Some(self.first_with(s.relation, c)),
                        false => None,
                    };
                    for t in &c.tests {
                        match first {
                            Some(v) => {
                                let new = || (to.as_str(), BTreeSet::new(), v);
                                coming.entry(t).or_insert_with(new).1.insert(&n.key);
                            }
                            None => {
                                let e = again.entry(t).or_insert((to, BTreeSet::new()));
                                e.1.insert(&n.key);
                            }
                        }
                        from_product.push(t);
                    }
                }
            }
            let mut deltas: Vec<&str> = stands
                .iter()
                .filter(|s| s.status == status)
                .filter_map(|s| s.hit.map(|m| m.delta.as_str()).filter(|d| !d.is_empty()))
                .collect();
            // what no product has is said once, not per product
            deltas.truncate(if status == PARTIAL { deltas.len() } else { 1 });
            // covered by several products: no single one was tested for it
            let mut together = Vec::new();
            if let Some(j) = whole.joint {
                deltas = Some(j.delta.as_str())
                    .filter(|d| !d.is_empty())
                    .into_iter()
                    .collect();
                if j.status == COVERED {
                    together = self.together(&stands);
                }
            }
            let alone = together.is_empty();
            let mut own: Vec<Value> = n.tests.iter().map(|t| self.test_row(id, id, t)).collect();
            own.iter_mut()
                .for_each(|t| self.repeat(t, id, since(&stands)));
            let row = json!({
                "id": n.id, "key": n.key, "text": n.text, "area": n.area, "jira": n.doc.is_empty(),
                "status": status, "delta": deltas, "together": together, "tests": own, "product_tests": from_product,
                "from_version": stands.first().and_then(|s| s.from_version.clone()),
                "drafts": self.drafts_of(&self.project_of(id), id, n).len(), "story": self.story_of(id, &n.id),
            });
            match status {
                s if is_whole(s) && alone => reuse.push(row),
                s if is_whole(s) || s == PARTIAL => delta.push(row),
                _ => full.push(row),
            }
        }
        let tests: Vec<Value> = again
            .iter()
            .map(|(t, (of, needs))| {
                let mut v = self.test_row(of, id, t);
                let through = self.through.iter().filter(|r| r.from == id);
                let mut to = self.used_by(id).chain(through).filter(|r| r.to == *of);
                self.repeat(&mut v, id, to.next().map_or("", |r| &r.since));
                v["needs"] = json!(needs);
                v
            })
            .collect();
        // one that belongs to something in use as well is run now
        coming.retain(|t, _| !again.contains_key(t));
        let coming: Vec<Value> = (coming.iter())
            .map(|(t, (of, needs, first))| {
                let mut v = self.test_row(of, id, t);
                v["needs"] = json!(needs);
                v["from_version"] = json!(first);
                v
            })
            .collect();
        let untested = |v: &[Value]| {
            let none = |r: &&Value| r["tests"].as_array().is_some_and(Vec::is_empty);
            v.iter().filter(none).count()
        };
        let bare = reuse
            .iter()
            .filter(|r| {
                r["tests"].as_array().is_some_and(Vec::is_empty)
                    && r["product_tests"].as_array().is_some_and(Vec::is_empty)
            })
            .count();
        json!({
            "tests": tests, "coming": coming,
            "not_run": tests.iter().filter(|t| t["here"].is_null()).count(),
            "repeat": tests.iter().filter(|t| t["here"]["repeat"] == true).count(),
            "reuse": reuse, "reuse_untested": bare,
            "delta": delta, "delta_untested": untested(&delta),
            "full": full, "full_untested": untested(&full),
            "to_check": unclear,
        })
    }

    // ------------------------------------------------------------ a product's capabilities

    /// What `id` can do, which projects use it, and what they ask for that it cannot do.
    pub fn capabilities_view(&self, id: &str) -> Result<Value> {
        let item = self.map.item(id).ok_or_else(|| anyhow!("no item {id}"))?;
        let empty = Side::default();
        let mine = self.sides.get(id).unwrap_or(&empty);
        let index = self.index();
        let users = self.all_users_of(&index, id);
        let rows: Vec<Value> = self
            .offers(id)
            .iter()
            .map(|c| {
                let mut by: BTreeMap<&str, (&str, Vec<Value>)> = BTreeMap::new();
                // the projects whose version has it
                let mut there = BTreeSet::new();
                let uses = index.get(&(id, c.id.as_str()));
                for (r, n) in uses.into_iter().flatten().copied() {
                    let stand = self.stand(r, n);
                    let delta = stand.hit.map(|m| m.delta.clone());
                    let coming = stand.coming.contains(c.id.as_str());
                    if !coming {
                        there.insert(&r.from);
                    }
                    let status = Self::overall(&[stand]);
                    let e = by.entry(&r.from).or_insert((status, vec![]));
                    if rank(status) > rank(e.0) {
                        e.0 = status;
                    }
                    e.1.push(json!({"id": n.id, "key": n.key, "text": n.text, "status": status,
                        "delta": delta, "coming": coming, "jira": n.doc.is_empty()}));
                }
                let by: BTreeMap<&str, Value> = by
                    .into_iter()
                    .map(|(k, (s, needs))| (k, json!({"status": s, "needs": needs})))
                    .collect();
                json!({
                    "id": c.id, "key": c.key, "text": c.text, "area": c.area, "jira": c.doc.is_empty(),
                    "status_jira": c.status, "done": c.done, "versions": c.versions,
                    "tests": c.tests.len(), "verified": verified(c.tests.iter(), mine),
                    "issues": c.issues.iter().filter(|t| t.open).collect::<Vec<_>>(),
                    "used": there.len(), "coming": by.len() - there.len(), "by": by,
                    "needs": self.using(&index, id, c).count(),
                    "waits": waits_for(mine, c),
                })
            })
            .collect();
        Ok(json!({
            "id": id, "name": item.name, "kind": item.kind, "project": item.project,
            "users": users.iter().map(|r| json!({
                "id": r.from, "name": self.name(&r.from), "kind": r.kind, "version": r.version,
                "compared": self.fit(r).is_some(),
            })).collect::<Vec<_>>(),
            "used": rows.iter().filter(|r| r["used"].as_u64() > Some(0)).count(),
            "capabilities": rows,
            "asks": self.asks(id),
            "conflicts": self.conflicts_of(&index, id),
            "read_at": mine.read_at,
        }))
    }

    /// A need of `item` among those of other projects. `stands`: with all it uses; `is`: its
    /// status, delta and kind of delta to show.
    pub(super) fn asked_row(
        &self,
        item: &Item,
        n: &Ability,
        stands: &[Stand],
        is: (&str, &str, &str),
    ) -> Value {
        let (status, delta, kind) = is;
        let mine = self.sides.get(&item.id);
        let how = mine.map_or("", |m| verified_need(n, stands, m));
        let differs = status == PARTIAL || status == MISSING;
        json!({
            "item": item.id, "name": item.name, "customer": item.customer,
            "id": n.id, "key": n.key, "text": n.text, "jira": n.doc.is_empty(),
            "status": status, "delta": delta, "kind": kind,
            "state": if differs { delta_state(n, how) } else { "" },
        })
    }

    /// Needs the product does not cover or covers partly, those of several projects first.
    pub fn asks(&self, id: &str) -> Vec<Value> {
        let mut rows: Vec<(String, Value)> = Vec::new();
        for r in self.users_of(id).filter(|r| !r.makes()) {
            for n in self.needs(&r.from) {
                let s = self.stand(r, n);
                if s.status != MISSING && s.status != PARTIAL {
                    continue;
                }
                // another product the project uses does it, or more of it, or they do it together
                let stands = self.stands(&r.from, n, None);
                let whole = self.whole(&r.from, n, &stands);
                if rank(whole.status) > rank(s.status) {
                    continue;
                }
                let Some(item) = self.map.item(&r.from) else {
                    continue;
                };
                let hit = s
                    .hit
                    .map_or(("", ""), |m| (&m.delta, super::kind_of(&m.kind)));
                let mut v = self.asked_row(item, n, &stands, (s.status, hit.0, hit.1));
                v["caps"] = s
                    .caps
                    .iter()
                    .map(|c| json!({"key": c.key, "text": c.text}))
                    .collect();
                rows.push((pair(&r.from, &n.id), v));
            }
        }
        let none = Vec::new();
        let known = self.asks.get(id).unwrap_or(&none);
        let group = |k: &String| known.iter().position(|g| g.contains(k));
        let mut groups: Vec<(Option<usize>, Vec<Value>)> = Vec::new();
        for (k, v) in rows {
            let g = group(&k);
            match groups.iter_mut().find(|x| g.is_some() && x.0 == g) {
                Some(x) => x.1.push(v),
                None => groups.push((g, vec![v])),
            }
        }
        let mut out: Vec<Value> = groups
            .into_iter()
            .map(|(_, needs)| {
                let by: BTreeSet<&str> = needs.iter().filter_map(|n| n["item"].as_str()).collect();
                json!({"projects": by.len(), "needs": needs})
            })
            .collect();
        out.sort_by_key(|g| std::cmp::Reverse(g["projects"].as_u64()));
        out
    }

    // ------------------------------------------------------------ impact

    /// Every need a capability reaches: of the items that use it, and on through what they offer
    /// to others.
    fn reach<'a>(
        &'a self,
        index: &Index<'a>,
        id: &'a str,
        ability: &'a str,
    ) -> Vec<(&'a str, &'a Ability)> {
        let mut out: Vec<(&str, &Ability)> = Vec::new();
        let mut seen: HashSet<(&str, &str)> = HashSet::from([(id, ability)]);
        let mut open: Vec<(&str, &str)> = vec![(id, ability)];
        while let Some((item, ability)) = open.pop() {
            // needs of the items that use it
            for (r, n) in index.get(&(item, ability)).into_iter().flatten().copied() {
                if seen.insert((&r.from, &n.id)) {
                    out.push((&r.from, n));
                    open.push((&r.from, &n.id));
                    // a requirement stands for the stories that describe it
                    for s in &n.stories {
                        if seen.insert((&r.from, s)) {
                            open.push((&r.from, s));
                        }
                    }
                }
            }
            // what a project built is in the product made from it
            for r in self.used_by(item).filter(|r| r.makes()) {
                let hit = self.fit(r).and_then(|f| f.needs.get(ability));
                let hit = hit.filter(|m| m.standing() != CHECK);
                for id in hit.into_iter().flat_map(|m| m.caps.keys()) {
                    if let Some(c) = self.sides.get(&r.to).and_then(|s| s.ability(id)) {
                        if seen.insert((&r.to, &c.id)) {
                            out.push((&r.to, c));
                            open.push((&r.to, &c.id));
                        }
                    }
                }
            }
        }
        out
    }

    fn affected(
        &self,
        index: &Index,
        id: &str,
        c: &Ability,
        fixed: &[&super::read::Trouble],
    ) -> Vec<Value> {
        let mut by: BTreeMap<&str, Vec<&Ability>> = BTreeMap::new();
        for (item, need) in self.reach(index, id, &c.id) {
            by.entry(item).or_default().push(need);
        }
        by.into_iter()
            .map(|(item, needs)| {
                let direct = self
                    .map
                    .relations
                    .iter()
                    .find(|r| r.from == item && r.to == id);
                let versions = self.sides.get(id).map_or(&[][..], |s| &s.versions);
                let old = |t: &&&super::read::Trouble| {
                    let used = direct.map_or("", |r| r.version.as_str());
                    only_from(versions, used, &t.fixed_in).is_some()
                };
                let mut tests: BTreeSet<&str> = c.tests.iter().map(String::as_str).collect();
                tests.extend(
                    needs
                        .iter()
                        .flat_map(|n| n.tests.iter().map(String::as_str)),
                );
                json!({
                    "id": item, "name": self.name(item),
                    "customer": self.map.item(item).map(|i| i.customer.clone()),
                    "direct": direct.is_some(), "version": direct.map(|r| r.version.clone()),
                    "needs": needs.iter().map(|n| json!({
                        "id": n.id, "key": n.key, "text": n.text, "jira": n.doc.is_empty(),
                    })).collect::<Vec<_>>(),
                    "tests": tests,
                    "without_fix": fixed.iter().filter(old).map(|t| json!({
                        "key": t.key, "fixed_in": t.fixed_in,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect()
    }

    /// Capabilities with something to look at (changed since the comparison, an open NCR or bug,
    /// a failed test, a fix the project does not have yet) and what they reach in the projects.
    /// `of`: only what this issue (a story, test, NCR or bug) is about.
    pub fn impact(&self, of: &str) -> Value {
        let of = of.trim().to_uppercase();
        let mut rows: Vec<(u8, Value)> = Vec::new();
        let mut unreached = 0;
        let index = self.index();
        let twins = self.twins();
        for i in &self.map.items {
            let Some(side) = self.sides.get(&i.id) else {
                continue;
            };
            let users: Vec<&Relation> = self.users_of(&i.id).collect();
            // what nobody uses reaches nobody, unless something was built in it
            let builds = self.used_by(&i.id).any(Relation::makes);
            if of.is_empty() && users.is_empty() && !builds {
                continue;
            }
            for c in self.offers(&i.id) {
                let issue = |t: &super::read::Trouble| t.key == of;
                if !of.is_empty()
                    && c.key != of
                    && !c.stories.contains(&of)
                    && !c.tests.contains(&of)
                    && !c.issues.iter().any(issue)
                {
                    continue;
                }
                let open: Vec<&super::read::Trouble> = c.issues.iter().filter(|t| t.open).collect();
                let fixed: Vec<&super::read::Trouble> =
                    c.issues.iter().filter(|t| !t.open).collect();
                let bad: Vec<Value> = c
                    .tests
                    .iter()
                    .filter_map(|t| side.results.get(t).map(|r| (t, r)))
                    .filter(|(_, r)| failed(&r.status))
                    .map(|(t, r)| {
                        json!({"key": t, "summary": side.tests.get(t), "status": r.status, "execution": r.execution})
                    })
                    .collect();
                let changed = users.iter().any(|r| {
                    let f = self.fit(r).into_iter().flat_map(|f| f.needs.values());
                    f.filter_map(|m| m.caps.get(&c.id)).any(|h| h != &c.hash)
                });
                if of.is_empty()
                    && open.is_empty()
                    && fixed.is_empty()
                    && bad.is_empty()
                    && !changed
                {
                    continue;
                }
                let affected = self.affected(&index, &i.id, c, &fixed);
                let no_fix = affected
                    .iter()
                    .any(|a| a["without_fix"].as_array().is_some_and(|x| !x.is_empty()));
                if of.is_empty() {
                    if affected.is_empty() {
                        unreached += usize::from(!(open.is_empty() && bad.is_empty() && !changed));
                        continue;
                    }
                    if open.is_empty() && bad.is_empty() && !changed && !no_fix {
                        continue;
                    }
                }
                let weight = match () {
                    _ if open.iter().any(|t| t.kind == "ncr") => 4,
                    _ if !bad.is_empty() => 3,
                    _ if !open.is_empty() => 2,
                    _ => u8::from(changed || no_fix),
                };
                let tests: BTreeSet<String> = affected
                    .iter()
                    .flat_map(|a| a["tests"].as_array().into_iter().flatten())
                    .filter_map(|t| t.as_str().map(String::from))
                    .collect();
                rows.push((
                    weight,
                    json!({
                        "item": i.id, "name": i.name,
                        "id": c.id, "key": c.key, "text": c.text, "area": c.area, "jira": c.doc.is_empty(),
                        "changed": changed, "issues": open, "failed": bad,
                        "affected": affected, "tests": tests, "own_tests": c.tests,
                        "variants": self.variants_of(&twins, &i.id, &c.id),
                    }),
                ));
            }
        }
        rows.sort_by_key(|(w, v)| {
            let n = v["affected"].as_array().map_or(0, Vec::len);
            std::cmp::Reverse((*w, n))
        });
        // open ones that no story could be found for, of items others use
        let loose: Vec<Value> = self
            .map
            .items
            .iter()
            .filter(|i| self.users_of(&i.id).next().is_some())
            .filter_map(|i| Some((i, &self.sides.get(&i.id)?.loose)))
            .filter(|(_, l)| !l.is_empty())
            .map(|(i, l)| json!({"item": i.id, "name": i.name, "issues": l}))
            .collect();
        let rows: Vec<Value> = rows.into_iter().map(|(_, v)| v).collect();
        json!({
            "of": of, "unreached": unreached, "loose": loose,
            "products": super::picture::reach(&rows), "rows": rows,
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::read::Trouble;
    use super::*;

    pub(in crate::portfolio) fn ability(id: &str, tests: &[&str]) -> Ability {
        Ability {
            id: id.into(),
            key: id.into(),
            text: format!("Text of {id}"),
            hash: format!("h-{id}"),
            tests: tests.iter().map(|t| t.to_string()).collect(),
            // what products have is finished
            done: !id.starts_with("K-"),
            ..Default::default()
        }
    }
    pub(in crate::portfolio) fn item(id: &str, kind: &str) -> Item {
        Item {
            id: id.into(),
            name: format!("{id} name"),
            kind: kind.into(),
            project: id.into(),
            ..Default::default()
        }
    }
    pub(in crate::portfolio) fn relation(
        from: &str,
        to: &str,
        kind: &str,
        version: &str,
    ) -> Relation {
        Relation {
            from: from.into(),
            to: to.into(),
            kind: kind.into(),
            version: version.into(),
            ..Default::default()
        }
    }
    pub(in crate::portfolio) fn matched(rows: &[(&str, &str, &[&str])]) -> Fit {
        let needs = rows.iter().map(|(need, status, caps)| {
            let m = Match {
                status: status.to_string(),
                caps: caps
                    .iter()
                    .map(|c| (c.to_string(), format!("h-{c}")))
                    .collect(),
                hash: format!("h-{need}"),
                how: "ai".into(),
                quote: "Text of".into(),
                ..Default::default()
            };
            (need.to_string(), m)
        });
        Fit {
            needs: needs.collect(),
            ..Default::default()
        }
    }
    pub(in crate::portfolio) fn side_of(abilities: Vec<Ability>) -> Side {
        Side {
            abilities,
            ..Default::default()
        }
    }
    fn version(name: &str, date: &str) -> Version {
        Version {
            name: name.into(),
            released: !date.is_empty(),
            release_date: date.into(),
            ..Default::default()
        }
    }

    /// PAY is used by SHOP, SHOP by KIOSK: K-1 → S-1 → P-1.
    pub(in crate::portfolio) fn chain() -> World {
        let map = Map {
            items: vec![
                item("PAY", "product"),
                item("SHOP", "product"),
                item("KIOSK", "project"),
            ],
            relations: vec![
                relation("SHOP", "PAY", "uses", ""),
                relation("KIOSK", "SHOP", "uses", ""),
            ],
            ..Default::default()
        };
        let mut p1 = ability("P-1", &["P-10"]);
        p1.issues = vec![Trouble {
            key: "P-90".into(),
            kind: "ncr".into(),
            open: true,
            ..Default::default()
        }];
        World::of(
            map,
            vec![
                ("PAY", side_of(vec![p1, ability("P-2", &[])])),
                (
                    "SHOP",
                    side_of(vec![ability("S-1", &["S-10"]), ability("S-2", &[])]),
                ),
                (
                    "KIOSK",
                    side_of(vec![
                        ability("K-1", &[]),
                        ability("K-2", &["K-10"]),
                        ability("K-3", &[]),
                    ]),
                ),
            ],
            vec![
                (
                    "SHOP>PAY",
                    matched(&[("S-1", COVERED, &["P-1"]), ("S-2", OWN, &[])]),
                ),
                (
                    "KIOSK>SHOP",
                    matched(&[
                        ("K-1", COVERED, &["S-1"]),
                        ("K-2", PARTIAL, &["S-1", "S-2"]),
                    ]),
                ),
            ],
        )
    }

    #[test]
    fn a_problem_of_a_product_reaches_projects_through_another_product() {
        let v = chain().impact("");
        let rows = v["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{v}");
        let affected = rows[0]["affected"].as_array().unwrap();
        let who: Vec<(&str, bool)> = affected
            .iter()
            .map(|a| (a["id"].as_str().unwrap(), a["direct"] == true))
            .collect();
        assert_eq!(who, [("KIOSK", false), ("SHOP", true)]);
        assert_eq!(affected[0]["needs"].as_array().unwrap().len(), 2);
        // its own test, and those of the needs it reaches
        assert_eq!(rows[0]["tests"], json!(["K-10", "P-10", "S-10"]));
        // asked by the NCR, a test, or a capability without problems
        let w = chain();
        assert_eq!(w.impact("p-90")["rows"].as_array().unwrap().len(), 1);
        assert_eq!(w.impact("P-10")["rows"][0]["key"], "P-1");
        let v = w.impact("S-2");
        assert_eq!(v["rows"][0]["affected"][0]["needs"][0]["key"], "K-2");
        assert!(w.impact("X-1")["rows"].as_array().unwrap().is_empty());
    }

    #[test]
    fn items_that_use_each_other_do_not_loop() {
        let mut w = chain();
        w.map.relations.push(relation("PAY", "KIOSK", "uses", ""));
        w.fits
            .insert("PAY>KIOSK".into(), matched(&[("P-1", COVERED, &["K-1"])]));
        let v = w.impact("");
        assert_eq!(v["rows"].as_array().unwrap().len(), 1, "{v}");
    }

    #[test]
    fn a_product_made_in_a_project_has_what_the_project_has() {
        let map = Map {
            items: vec![item("KIOSK", "project"), item("BOX", "product")],
            relations: vec![relation("KIOSK", "BOX", "makes", "")],
            ..Default::default()
        };
        let mut k1 = ability("K-1", &[]);
        k1.issues = vec![Trouble {
            key: "K-90".into(),
            kind: "bug".into(),
            open: true,
            ..Default::default()
        }];
        let w = World::of(
            map,
            vec![
                ("KIOSK", side_of(vec![k1])),
                ("BOX", side_of(vec![ability("B-1", &[])])),
            ],
            vec![("KIOSK>BOX", matched(&[("K-1", COVERED, &["B-1"])]))],
        );
        let v = w.impact("K-90");
        assert_eq!(v["rows"][0]["affected"][0]["id"], "BOX", "{v}");
    }

    #[test]
    fn the_best_product_counts_and_each_is_shown() {
        let mut w = chain();
        w.map.relations.push(relation("KIOSK", "PAY", "uses", ""));
        w.fits.insert(
            "KIOSK>PAY".into(),
            matched(&[
                ("K-1", MISSING, &[]),
                ("K-2", COVERED, &["P-2"]),
                ("K-3", OWN, &[]),
            ]),
        );
        let v = w.needs_view("KIOSK", None).unwrap();
        let status: Vec<&str> = (0..3)
            .map(|i| v["needs"][i]["status"].as_str().unwrap())
            .collect();
        assert_eq!(status, [COVERED, COVERED, OWN]);
        assert_eq!(v["counts"]["pct"], 100.0);
        assert_eq!(v["needs"][1]["by"].as_array().unwrap().len(), 2);
        // with one product only
        let v = w.needs_view("KIOSK", Some("SHOP")).unwrap();
        assert_eq!(v["counts"]["pct"], 50.0);
        assert_eq!(v["counts"]["open"], 1);
        // PAY need not do what SHOP does already
        assert!(w.asks("PAY").is_empty());
        assert!(w.needs_view("NONE", None).is_err());
    }

    #[test]
    fn a_need_is_tested_when_all_its_tests_have_passed() {
        let mut w = chain();
        let mut how = |results: &[(&str, &str)]| {
            let ran = |(t, status): &(&str, &str)| {
                let status = status.to_string();
                let execution = "K-50".to_string();
                (
                    t.to_string(),
                    Ran {
                        status,
                        execution,
                        ..Default::default()
                    },
                )
            };
            w.sides.get_mut("KIOSK").unwrap().results = results.iter().map(ran).collect();
            let v = w.needs_view("KIOSK", None).unwrap();
            let of = |i: usize| v["needs"][i]["verified"].as_str().unwrap().to_string();
            assert_eq!(v["needs"].as_array().unwrap().len(), 3);
            (of(0), of(1))
        };
        // K-1 is covered: the product's test S-10 is enough. K-2 differs from the product: its own
        // test K-10 has to pass
        let (passed, open) = ("passed".to_string(), "not_run".to_string());
        assert_eq!(how(&[("S-10", "PASS")]), (passed.clone(), open.clone()));
        let both = [("S-10", "PASS"), ("K-10", "PASS")];
        assert_eq!(how(&both), (passed.clone(), passed.clone()));
        assert_eq!(how(&[("K-10", "PASS")]), (open.clone(), passed));
        // K-2 has a test of its own that passed: a failed one of the product does not outweigh it
        assert_eq!(
            how(&[("S-10", "FAIL"), ("K-10", "PASS")]),
            ("failed".to_string(), "passed".to_string())
        );
        let v = w.needs_view("KIOSK", None).unwrap();
        let bad = &v["needs"][1]["failures"];
        assert_eq!(bad.as_array().unwrap().len(), 1, "but it is named");
        assert_eq!(
            (&bad[0]["key"], &bad[0]["of"]),
            (&json!("S-10"), &json!("SHOP name"))
        );
        let side = w.side("KIOSK").unwrap();
        let two = ["K-10".to_string(), "K-11".to_string()];
        assert_eq!(verified(two.iter(), side), "not_run");
    }

    #[test]
    fn a_linked_test_counts_wherever_it_was_run() {
        let mut w = chain();
        let ran = |status: &str| Ran {
            status: status.into(),
            execution: "S-50".into(),
            elsewhere: true,
            ..Default::default()
        };
        let mut how = |status: &str| {
            // both were run in the product's executions: K-10 is linked with K-2, S-10 is the
            // product's own
            let results = ["K-10", "S-10"].map(|t| (t.to_string(), ran(status)));
            w.sides.get_mut("KIOSK").unwrap().results = results.into();
            let v = w.needs_view("KIOSK", None).unwrap();
            let of = |i: usize| v["needs"][i]["verified"].as_str().unwrap().to_string();
            (of(0), of(1))
        };
        assert_eq!(how("PASS"), ("not_run".into(), "passed".into()));
        assert_eq!(how("FAIL"), ("not_run".into(), "failed".into()));
    }

    #[test]
    fn a_test_that_passed_with_an_earlier_version_is_to_be_repeated() {
        let mut w = chain();
        let ran = |day: &str| Ran {
            status: "PASS".into(),
            execution: "K-50".into(),
            day: day.into(),
            ..Default::default()
        };
        // K-1 is tested by the product's S-10, K-2 by its own K-10
        let results = [("S-10", "2026-05-01"), ("K-10", "2026-05-12")];
        let results = results.map(|(t, day)| (t.to_string(), ran(day)));
        w.sides.get_mut("KIOSK").unwrap().results = results.into();
        let how = |w: &World| {
            let v = w.needs_view("KIOSK", None).unwrap();
            let of = |i: usize| v["needs"][i]["verified"].as_str().unwrap().to_string();
            let run = &v["scope"]["tests"][0]["here"]["repeat"];
            (
                of(0),
                of(1),
                run == true,
                v["effort"]["rows"][0]["left"].clone(),
            )
        };
        let (passed, repeat) = (|| "passed".to_string(), || "repeat".to_string());
        assert_eq!(how(&w), (passed(), passed(), false, json!(0)));
        // another version since then: only what was run after that counts
        w.map.relations[1].since = "2026-05-10".into();
        assert_eq!(how(&w), (repeat(), passed(), true, json!(1)));
        // and what differs is no longer tested
        w.map.relations[1].since = "2026-05-20".into();
        let v = w.needs_view("KIOSK", None).unwrap();
        assert_eq!(v["needs"][1]["verified"], "repeat");
        assert_eq!(v["needs"][1]["state"], "implemented");
        let kiosk = w.overview();
        let kiosk = kiosk["items"].as_array().unwrap();
        let kiosk = kiosk.iter().find(|i| i["id"] == "KIOSK").unwrap();
        assert_eq!(kiosk["tested"]["repeat"], 2, "{kiosk}");
    }

    #[test]
    fn the_test_scope_follows_the_differences() {
        let mut w = chain();
        let f = w.fits.get_mut("KIOSK>SHOP").unwrap();
        f.needs.insert(
            "K-3".into(),
            Match {
                status: MISSING.into(),
                ..Default::default()
            },
        );
        w.sides.get_mut("KIOSK").unwrap().results = BTreeMap::from([(
            "S-10".into(),
            Ran {
                status: "FAIL".into(),
                execution: "K-50".into(),
                ..Default::default()
            },
        )]);
        let v = w.needs_view("KIOSK", None).unwrap();
        let s = &v["scope"];
        let keys = |f: &str| -> Vec<&str> {
            s[f].as_array()
                .unwrap()
                .iter()
                .map(|r| r["key"].as_str().unwrap())
                .collect()
        };
        assert_eq!(keys("reuse"), ["K-1"]);
        assert_eq!(keys("delta"), ["K-2"]);
        assert_eq!(keys("full"), ["K-3"]);
        assert_eq!(s["full_untested"], 1);
        // the product's test is run once for both needs, and failed in the project
        assert_eq!(s["tests"][0]["key"], "S-10");
        assert_eq!(s["tests"][0]["needs"], json!(["K-1", "K-2"]));
        assert_eq!(s["tests"][0]["here"]["status"], "FAIL");
        assert_eq!(v["needs"][0]["verified"], "failed");
        assert_eq!(v["needs"][2]["verified"], "no_test");
    }

    /// Of a requirement of KIOSK: its result, and whether the version in use has none of it.
    fn v_status(w: &World, need: usize) -> (Value, Value) {
        let v = w.needs_view("KIOSK", None).unwrap();
        let n = &v["needs"][need];
        (n["status"].clone(), n["by"][0]["coming"].clone())
    }

    #[test]
    fn a_version_in_use_does_not_have_what_came_later() {
        let mut w = chain();
        w.map.relations[1].version = "2.3".into();
        let shop = w.sides.get_mut("SHOP").unwrap();
        shop.versions = vec![version("2.3", "2026-01-10"), version("2.4", "2026-05-10")];
        shop.abilities[0].versions = vec!["2.4".into()];
        shop.abilities[1].issues = vec![Trouble {
            key: "S-90".into(),
            kind: "bug".into(),
            fixed_in: vec!["2.4".into()],
            ..Default::default()
        }];
        let v = w.needs_view("KIOSK", None).unwrap();
        assert_eq!(v["needs"][0]["status"], LATER);
        assert_eq!(v["needs"][0]["by"][0]["from_version"], "2.4");
        let up = &v["products"][0]["upgrade"];
        assert_eq!(
            (&up["versions"], &up["needs"]),
            (&json!(["2.4"]), &json!(1))
        );
        assert_eq!(up["fixes"][0]["key"], "S-90");
        // what the version in use does not have is neither tested now nor in use
        let s = &v["scope"];
        let keys = |l: &Value| -> Vec<String> {
            let of = l.as_array().unwrap().iter();
            of.map(|t| format!("{} {}", t["key"], t["from_version"]))
                .collect()
        };
        assert_eq!(keys(&s["tests"]), Vec::<String>::new(), "{s}");
        assert_eq!(keys(&s["coming"]), ["\"S-10\" \"2.4\""]);
        assert_eq!(v["effort"]["rows"][0]["all"], 0);
        let c = w.capabilities_view("SHOP").unwrap();
        let first = &c["capabilities"][0];
        assert_eq!((&first["used"], &first["coming"]), (&json!(0), &json!(1)));
        assert_eq!(c["used"], 1, "S-2 is in the version in use");
        let g = &w.groups_view("SHOP").unwrap()["products"][0]["groups"][0];
        assert_eq!((&g["used"], &g["coming"]), (&json!(1), &json!(1)), "{g}");
        // the fix is not in the version the project has
        let v = w.impact("");
        let row = v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == "S-2");
        let without = &row.unwrap()["affected"][0]["without_fix"];
        assert_eq!(without[0]["key"], "S-90", "{v}");
        // of a part that is done in several capabilities, one is there already
        assert_eq!(v_status(&w, 1), (json!(PARTIAL), json!(false)));
        // none of it is, once the other one is not finished either
        w.sides.get_mut("SHOP").unwrap().abilities[1].done = false;
        assert_eq!(v_status(&w, 1), (json!(PARTIAL), json!(true)));
        let v = w.needs_view("KIOSK", None).unwrap();
        assert_eq!(v["products"][0]["upgrade"]["needs"], 2);
        w.sides.get_mut("SHOP").unwrap().abilities[1].done = true;
        // the newest version has all of it
        w.map.relations[1].version = "2.4".into();
        let v = w.needs_view("KIOSK", None).unwrap();
        assert_eq!(v["needs"][0]["status"], COVERED);
        assert_eq!(v["products"][0]["upgrade"], Value::Null);
    }

    #[test]
    fn a_changed_capability_is_shown_until_it_was_compared() {
        let mut w = chain();
        w.sides.get_mut("PAY").unwrap().abilities[0].issues.clear();
        assert!(w.impact("")["rows"].as_array().unwrap().is_empty());
        w.sides.get_mut("SHOP").unwrap().abilities[1].hash = "new".into();
        let v = w.impact("");
        assert_eq!(v["rows"][0]["key"], "S-2");
        assert_eq!(v["rows"][0]["changed"], true);
        let n = w.needs_view("KIOSK", None).unwrap();
        assert_eq!(n["needs"][1]["by"][0]["cap_changed"], true);
        assert_eq!(w.to_compare("KIOSK"), 2, "K-2 and the new K-3");
    }

    #[test]
    fn what_is_to_be_checked_does_not_count() {
        let mut w = chain();
        let f = w.fits.get_mut("KIOSK>SHOP").unwrap();
        f.needs.get_mut("K-2").unwrap().caps.remove("S-1");
        let m = f.needs.get_mut("K-1").unwrap();
        // the words are alike, the AI said nothing: also in results of earlier versions
        m.how = "similarity".into();
        let v = w.needs_view("KIOSK", None).unwrap();
        assert_eq!(v["needs"][0]["status"], CHECK);
        assert_eq!(v["needs"][0]["product_tests"], 0);
        assert_eq!(v["needs"][0]["by"][0]["caps"][0]["key"], "S-1");
        assert_eq!(
            (&v["counts"][CHECK], &v["counts"]["asked"]),
            (&json!(1), &json!(1))
        );
        assert_eq!(v["scope"]["to_check"], 1);
        // it is not known to use the capability, so nothing of it reaches the project
        let v = w.capabilities_view("SHOP").unwrap();
        assert!(v["capabilities"][0]["by"]["KIOSK"].is_null());
        assert!(w.impact("P-90")["rows"][0]["affected"][1].is_null());
    }

    #[test]
    fn parts_of_several_products_count_together_until_one_changes() {
        let mut w = chain();
        w.map.relations.push(relation("KIOSK", "PAY", "uses", ""));
        w.fits
            .insert("KIOSK>PAY".into(), matched(&[("K-2", PARTIAL, &["P-2"])]));
        // K-2 is covered in parts by SHOP and PAY, nobody judged it yet
        let status = |w: &World| {
            let v = w.needs_view("KIOSK", None).unwrap();
            let n = &v["needs"][1];
            assert_eq!(n["together"].as_array().unwrap().len(), 2);
            (
                n["status"].clone(),
                n["state"].clone(),
                n["verified"].clone(),
            )
        };
        assert_eq!(status(&w).0, PARTIAL);
        let asked = |w: &World| w.asks("PAY").len();
        assert_eq!(asked(&w), 1);
        let of = w.print_of("KIOSK", "K-2");
        let j = super::super::joint::Joint {
            status: COVERED.into(),
            how: "ai".into(),
            of,
            ..Default::default()
        };
        w.joints
            .insert("KIOSK".into(), BTreeMap::from([("K-2".into(), j)]));
        // covered, but only a test of the project shows that they do it together
        assert_eq!(status(&w).0, COVERED);
        assert_eq!(status(&w).1, "");
        let v = w.needs_view("KIOSK", None).unwrap();
        assert_eq!(
            v["scope"]["delta"][0]["together"].as_array().unwrap().len(),
            2
        );
        assert_eq!(asked(&w), 0, "nothing is left to ask for");
        // with one of them only a part is covered
        let v = w.needs_view("KIOSK", Some("PAY")).unwrap();
        assert_eq!(v["needs"][0]["key"], "K-2", "K-1 is another product's");
        assert_eq!(v["needs"][0]["status"], PARTIAL);
        // a product changed: judge again
        w.sides.get_mut("PAY").unwrap().abilities[1].hash = "new".into();
        assert_eq!(status(&w).0, PARTIAL);
    }

    #[test]
    fn capabilities_name_the_projects_that_use_them_and_what_they_ask_for() {
        let mut w = chain();
        w.map.items.push(item("APP", "project"));
        w.map.relations.push(relation("APP", "SHOP", "uses", ""));
        w.sides.insert(
            "APP".into(),
            side_of(vec![ability("A-1", &[]), ability("A-2", &[])]),
        );
        w.fits.insert(
            "APP>SHOP".into(),
            matched(&[("A-1", COVERED, &["S-1"]), ("A-2", MISSING, &[])]),
        );
        let f = w.fits.get_mut("KIOSK>SHOP").unwrap();
        f.needs.insert(
            "K-3".into(),
            Match {
                status: MISSING.into(),
                ..Default::default()
            },
        );
        w.asks.insert(
            "SHOP".into(),
            vec![vec!["KIOSK>K-3".into(), "APP>A-2".into()]],
        );
        let v = w.capabilities_view("SHOP").unwrap();
        assert_eq!(v["capabilities"][0]["used"], 2);
        assert_eq!(v["capabilities"][0]["by"]["APP"]["status"], COVERED);
        assert_eq!(v["capabilities"][1]["by"]["KIOSK"]["status"], PARTIAL);
        // asked for by two projects first, then the partly covered need
        let asks = v["asks"].as_array().unwrap();
        assert_eq!(asks.len(), 2, "{v}");
        assert_eq!(asks[0]["projects"], 2);
        assert_eq!(asks[1]["needs"][0]["key"], "K-2");
    }

    fn family() -> World {
        let member = |id: &str| Item {
            family: "Kiosk".into(),
            ..item(id, "project")
        };
        let map = Map {
            items: vec![member("WEB"), member("DESK"), member("TAB")],
            ..Default::default()
        };
        let mut desk = side_of(vec![ability("D-1", &["T-1"]), ability("D-2", &[])]);
        desk.abilities[0].issues.push(Trouble {
            key: "D-9".into(),
            kind: "ncr".into(),
            open: true,
            ..Default::default()
        });
        let web = side_of(vec![
            ability("W-1", &[]),
            ability("W-2", &[]),
            ability("W-3", &[]),
        ]);
        let tab = side_of(vec![ability("B-1", &["T-2"]), ability("B-2", &[])]);
        // DESK is the first by id: the others are compared with it
        World::of(
            map,
            vec![("WEB", web), ("DESK", desk), ("TAB", tab)],
            vec![
                (
                    "WEB>~DESK",
                    matched(&[
                        ("W-1", COVERED, &["D-1"]),
                        ("W-2", MISSING, &[]),
                        ("W-3", OWN, &[]),
                    ]),
                ),
                (
                    "TAB>~DESK",
                    matched(&[("B-1", PARTIAL, &["D-1"]), ("B-2", MISSING, &[])]),
                ),
            ],
        )
    }

    #[test]
    fn variants_of_a_family_are_shown_side_by_side() {
        let mut w = family();
        let v = w.family_view("kiosk").unwrap();
        let names: Vec<&str> = v["variants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["DESK", "TAB", "WEB"]);
        let states = |v: &Value| -> Vec<String> {
            let rows = v["rows"].as_array().unwrap().iter();
            rows.map(|r| r["state"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(states(&v), ["differs", "only", "only", "only", "own"]);
        // the web variant has no test of what the others test; the NCR concerns them all
        let first = &v["rows"][0];
        assert_eq!(first["cells"][2]["take"], json!(["T-1", "T-2"]));
        assert_eq!(first["cells"][0]["take"], json!([]));
        assert_eq!(first["concerns_others"], true);
        assert_eq!(v["variants"][2]["take"], json!(["T-1", "T-2"]));
        assert_eq!(v["counts"]["issues"], 1);

        // what the first one does not have is matched among the others
        w.asks.insert(
            "~kiosk".into(),
            vec![vec!["TAB>B-2".into(), "WEB>W-2".into()]],
        );
        let v = w.family_view("Kiosk").unwrap();
        assert_eq!(states(&v), ["differs", "only", "some", "own"]);

        // the impact names the other variants
        let v = w.impact("D-9");
        let of: Vec<&Value> = v["rows"][0]["variants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| &x["id"])
            .collect();
        assert_eq!(of, ["TAB", "WEB"]);
        // and the tests that can be repeated in them
        assert_eq!(v["rows"][0]["own_tests"], json!(["T-1"]));
    }

    #[test]
    fn a_variant_that_was_not_compared_is_open() {
        let mut w = family();
        w.fits.remove("TAB>~DESK");
        let web = w.fits.get_mut("WEB>~DESK").unwrap();
        web.offered = ["D-1", "D-2"]
            .map(|id| (id.to_string(), String::new()))
            .into();
        let v = w.family_view("Kiosk").unwrap();
        // D-1 is known in two of three, D-2 in none
        assert_eq!(v["rows"][0]["state"], "some");
        assert_eq!(v["rows"][1]["state"], OPEN);
        assert_eq!(v["to_compare"], 2);
    }

    #[test]
    fn names_that_differ_in_the_variant_suggest_a_family() {
        let mut w = family();
        for (i, name) in ["Store Kiosk Web", "Store Kiosk (Desktop)", "Payment"]
            .iter()
            .enumerate()
        {
            w.map.items[i].family = String::new();
            w.map.items[i].name = name.to_string();
        }
        let v = w.family_suggestions();
        assert_eq!(
            v,
            [json!({"name": "Store Kiosk", "items": ["WEB", "DESK"]})]
        );
        w.map.dismissed.push("~family>Store Kiosk".into());
        assert!(w.family_suggestions().is_empty());
    }

    #[test]
    fn links_in_jira_suggest_relations_once() {
        let mut w = chain();
        w.map.relations.clear();
        let mut out = |id: &str, keys: &[(&str, usize)]| {
            w.sides.get_mut(id).unwrap().outside =
                keys.iter().map(|(k, n)| (k.to_string(), *n)).collect();
        };
        out("KIOSK", &[("SHOP-1", 2), ("CRM-4", 1)]);
        out("SHOP", &[("KIOSK-3", 1), ("PAY-1", 1)]);
        let s = w.suggestions();
        let r = s["relations"].as_array().unwrap();
        assert_eq!(r.len(), 2, "{s}");
        assert_eq!(
            (&r[0]["from"], &r[0]["to"]),
            (&json!("KIOSK"), &json!("SHOP"))
        );
        assert_eq!(s["projects"][0]["project"], "CRM");
        // without kinds: the one that runs tests of the other uses it
        for i in &mut w.map.items {
            i.kind.clear();
        }
        let ran = |t: &str| BTreeMap::from([(t.to_string(), Ran::default())]);
        w.sides.get_mut("KIOSK").unwrap().tests = BTreeMap::from([("K-10".into(), "".into())]);
        w.sides.get_mut("SHOP").unwrap().results = ran("K-10");
        assert!(w.first_uses_second("SHOP", "KIOSK") && !w.first_uses_second("KIOSK", "SHOP"));
        w.map.dismissed = vec!["KIOSK>SHOP".into()];
        assert_eq!(w.suggestions()["relations"].as_array().unwrap().len(), 1);
    }
}
