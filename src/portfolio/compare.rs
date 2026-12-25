//! What a project needs, compared with what a product it uses can do.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use super::ask::Entry;
use super::joint::Joints;
use super::judge::{Asked, Finding, How, Target, With, MISSING_SINCE, WHOLE_SINCE};
use super::near::{self, Words};
use super::proof::{self, UNPROVEN};
use super::read::{Ability, Side, EARLIER_BODY};
use super::terms::{meanings, Terms};
use super::{asks_key, fit_key, pair, Followed, Item, Map, Relation};
use super::{kind_of, CHECK, COVERED, ELSEWHERE, MISSING, OPEN, OWN, PARTIAL};
use crate::analyzer::{clip, Analyzer};
use crate::diagnostics::{BEHIND, CHECKED, READ, RESULT, SIMILAR};
use crate::progress::{count, trail, Stage, Tracker, Trail};
use crate::store::Store;
use crate::stories::Vectors;

/// What the comparison says about a need.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Match {
    /// covered, partial, missing or own; elsewhere: another product does it, or should; check: not
    /// judged, see `standing`
    pub status: String,
    /// The capabilities that do it, with their text's hash when it was compared
    pub caps: BTreeMap<String, String>,
    pub delta: String,
    /// What the delta is about, one of `KINDS`; empty: not said (compared by an earlier version)
    pub kind: String,
    /// "ai" or "manual"; "same": the texts are the same; "shared": it takes other products as well
    /// ([`super::joint`]); "similarity": the AI did not answer, these are only the capabilities with
    /// a similar text or a link; "unproven": the AI named them, but nothing in their text that says
    /// so; "none": the product has nothing like it; "through": the AI found it in a product that is
    /// only used through another one, which may not pass it on
    pub how: String,
    /// The words of the capabilities that say so
    pub quote: String,
    /// Of the need's text when it was compared
    pub hash: String,
    /// The terms it was compared with, see [`super::terms`]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub terms: Vec<String>,
    /// When the user decided it
    pub at: String,
    /// Of a missing one: the capabilities the AI was shown, the likely ones first
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<String>,
    /// Of a missing one: what comes closest, in the AI's words
    #[serde(skip_serializing_if = "String::is_empty")]
    pub alike: String,
    /// How the AI was asked, see `judge::ASKED`. 0: by an earlier version, which called too much
    /// missing.
    #[serde(skip_serializing_if = "is_zero")]
    pub asked: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Match {
    /// The status that counts: what only looks alike is still to be checked.
    pub fn standing(&self) -> &str {
        match self.how.as_str() {
            "similarity" | UNPROVEN | THROUGH => CHECK,
            _ => &self.status,
        }
    }

    /// It says that a product does something for the need, or a part of it.
    fn is_match(&self) -> bool {
        self.status == COVERED || self.status == PARTIAL
    }

    /// Of a product that is used through another one: it counts for the need. What the user has
    /// confirmed always does, what the AI found only as long as it is to be checked.
    pub(super) fn is_passed_on(&self) -> Option<bool> {
        match self.how.as_str() {
            _ if !self.is_match() => None,
            "manual" => Some(true),
            THROUGH => Some(false),
            _ => None,
        }
    }
}

/// How a match is marked with a product that is used through another one, see `Match::how`.
pub const THROUGH: &str = "through";

/// What the products an item uses leave open for a need: they were compared with it, and none of
/// them has anything for it. `all`: the matches with each of them, None where there is none. What
/// the user has said about all of them stays.
pub(super) fn is_left<'a>(all: impl Iterator<Item = Option<&'a Match>>) -> bool {
    let (mut missing, mut found) = (false, false);
    for m in all {
        let Some(m) = m else { return false };
        match m.standing() {
            MISSING => missing = true,
            ELSEWHERE => {}
            _ => return false,
        }
        found |= m.how != "manual";
    }
    missing && found
}

/// The comparison of a relation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Fit {
    pub checked_at: String,
    /// The needs, by id
    pub needs: BTreeMap<String, Match>,
    /// The capabilities there were, with their text's hash: a new or changed one can cover what was
    /// missing. Earlier versions kept no hash.
    #[serde(deserialize_with = "offered")]
    pub offered: BTreeMap<String, String>,
    /// What was left open was looked for in all of `offered`, not only in what has similar words.
    /// Earlier versions did not.
    pub wide: bool,
    pub notes: Vec<String>,
}

/// With or without the hashes.
fn offered<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Offered {
        Hashed(BTreeMap<String, String>),
        Named(Vec<String>),
    }
    Ok(match Offered::deserialize(d)? {
        Offered::Hashed(all) => all,
        Offered::Named(all) => all.into_iter().map(|id| (id, String::new())).collect(),
    })
}

impl Fit {
    /// The user has decided about the need as it is now.
    pub(super) fn decided(&self, need: &Ability) -> Option<&Match> {
        let m = self.needs.get(&need.id);
        m.filter(|m| m.how == "manual" && m.hash == need.hash)
    }

    /// The capability is new since the comparison, or was changed.
    pub(super) fn is_news(&self, c: &Ability) -> bool {
        let known = self.offered.get(&c.id);
        known.is_none_or(|h| !h.is_empty() && *h != c.hash)
    }

    /// What was left open has not been looked for in this capability by its title.
    pub(super) fn is_unseen(&self, c: &Ability) -> bool {
        !self.wide || !self.offered.contains_key(&c.id)
    }
}

/// A comparison with one product (or variant), and what that offers now.
pub(crate) struct Known<'a> {
    pub fit: Option<&'a Fit>,
    /// The hashes of what it offers, by id
    pub offers: HashMap<&'a str, &'a str>,
    /// There is something new in what it offers
    pub news: bool,
    /// The terms that count now
    pub terms: Option<&'a Terms>,
}

impl<'a> Known<'a> {
    pub fn new(fit: Option<&'a Fit>, offers: &'a [Ability]) -> Self {
        Known {
            fit,
            offers: (offers.iter())
                .map(|c| (c.id.as_str(), c.hash.as_str()))
                .collect(),
            news: fit.is_some_and(|f| offers.iter().any(|c| f.is_news(c))),
            terms: None,
        }
    }

    pub fn with_terms(mut self, terms: Option<&'a Terms>) -> Self {
        self.terms = terms;
        self
    }

    /// It offers something that what was left open has not been looked for in.
    fn is_narrow(&self) -> bool {
        !self.offers.is_empty() && self.fit.is_some_and(|f| !f.wide)
    }

    /// A term that the need uses is new, or one it was compared with has another meaning now.
    fn is_renamed(&self, need: &Ability, m: &Match) -> bool {
        let Some(terms) = self.terms.filter(|_| !self.is_narrow()) else {
            return false;
        };
        let now = terms.said(&need.text, &need.body);
        now.iter().any(|t| !m.terms.contains(t)) || m.terms.iter().any(|t| !terms.knows(t))
    }

    fn found(&self, need: &Ability) -> Option<&'a Match> {
        self.fit.and_then(|f| f.needs.get(&need.id))
    }
    fn decided(&self, need: &Ability) -> Option<&'a Match> {
        self.fit.and_then(|f| f.decided(need))
    }

    /// What was found is no longer up to date: the need or what does it has changed, or the AI has
    /// not said (all of) it yet.
    fn is_stale(&self, r: How, need: &Ability, m: &Match) -> bool {
        m.hash != need.hash
            || m.how == "similarity"
            // of an earlier version: what the delta is about, and what in the product says so
            || (m.how == "ai" && m.status == PARTIAL && m.kind.is_empty())
            || (r != How::Variant && proof::claims(m) && m.quote.is_empty())
            || (m.caps.iter()).any(|(id, h)| self.offers.get(id.as_str()) != Some(&h.as_str()))
            || (r == How::Uses && self.is_renamed(need, m))
            || (r == How::Uses && m.how == "ai" && m.status == MISSING && m.asked < MISSING_SINCE)
            // the end of a long text was not looked at
            || (r == How::Uses
                && ["ai", super::judge::SHARED].contains(&m.how.as_str())
                && m.asked < WHOLE_SINCE
                && need.body.chars().count() > EARLIER_BODY)
    }
}

/// Why a need has to be compared (again).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Open {
    No,
    /// Only if what is new in a product may be about it
    IfNews,
    Yes,
}

/// Whether to compare a need with `all` its project uses. `together`: they do it together.
pub(super) fn is_open(how: How, need: &Ability, all: &[Known], together: bool) -> Open {
    let provided = |s: &str| s == COVERED || s == OWN;
    if (all.iter()).any(|k| k.decided(need).is_some_and(|m| provided(&m.status))) {
        return Open::No;
    }
    let left: Vec<&Known> = all.iter().filter(|k| k.decided(need).is_none()).collect();
    if left.is_empty() {
        return Open::No;
    }
    let hits: Vec<Option<&Match>> = left.iter().map(|k| k.found(need)).collect();
    let stale = |(k, m): (&&Known, &Option<&Match>)| m.is_some_and(|m| k.is_stale(how, need, m));
    if left.iter().zip(&hits).any(stale) {
        return Open::Yes;
    }
    // what one product does need not be looked for in the others
    let done = |m: &&Match| provided(m.standing()) || m.how == THROUGH;
    if together || hits.iter().flatten().any(done) {
        return Open::No;
    }
    let said = |m: &&Match| m.status != ELSEWHERE;
    let nobody = left.len() == all.len() && !hits.iter().flatten().any(said);
    if nobody || hits.iter().any(Option::is_none) {
        return Open::Yes;
    }
    match (left.iter()).any(|k| k.news || (how == How::Uses && k.is_narrow())) {
        true => Open::IfNews,
        false => Open::No,
    }
}

pub fn fit(store: &Store, r: &Relation) -> Result<Option<Fit>> {
    Ok(store
        .get_setting(&fit_key(r))?
        .and_then(|v| serde_json::from_value(v).ok()))
}

/// What the user says about needs.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Decision {
    pub from: String,
    pub to: String,
    /// They are variants of one family: the needs are stories of `from`
    pub variant: bool,
    pub needs: Vec<String>,
    /// covered, partial, missing or own; "auto": compare it again
    pub status: String,
    /// Empty: those the comparison found
    pub caps: Vec<String>,
    pub delta: String,
    pub kind: String,
}

pub(super) fn text_of(a: &Ability) -> String {
    clip(format!("{}\n{}", a.text, a.body).trim(), 2000)
}

/// What a comparison did.
#[derive(Default)]
struct Compared {
    needs: usize,
    /// Of variants
    stories: usize,
    /// The AI said nothing about them, and why
    unchecked: usize,
    why: Option<anyhow::Error>,
    /// What several products do together, by item and need
    together: HashMap<String, Joints>,
}

/// What of `from` a relation compares: its needs, or as a variant all it can do.
pub(crate) fn wanted<'a>(r: &Relation, item: &Item, side: &'a Side) -> &'a [Ability] {
    match r.is_variant() {
        true => side.offers(item),
        false => side.needs(item),
    }
}

/// What to compare: the items (empty: every one with a relation), or one family.
#[derive(Clone, Copy, Debug, Default)]
pub struct Which<'a> {
    pub ids: &'a [String],
    pub family: &'a str,
    /// Also what has not changed since the last comparison
    pub again: bool,
    /// Only the relations that were compared before
    pub known: bool,
}

impl Analyzer {
    /// Read `items` (none: all) from Jira or, with `which`, compare them; then keep the figures of
    /// today. What the user should know of it is in the answer.
    pub async fn refresh_portfolio(
        &self,
        followed: &[Followed],
        items: &[String],
        which: Option<Which<'_>>,
        tracker: &Tracker,
    ) -> Result<String> {
        let note = match which {
            Some(w) => self.compare_portfolio(followed, w, tracker).await?,
            None => {
                let mut all = self.portfolio_map(followed)?.items;
                all.retain(|i| items.is_empty() || items.contains(&i.id));
                let (_, errors) = self.read_items(&all, tracker).await?;
                let lines = errors.iter().map(|e| {
                    let of = |f: &str| e[f].as_str().unwrap_or("").to_string();
                    format!("{} could not be read: {}", of("project"), of("error"))
                });
                lines.collect::<Vec<_>>().join("\n")
            }
        };
        self.note_trend(followed)?;
        Ok(note)
    }

    /// Read items and what they use, or the variants of a family, and compare them. Returns a note.
    pub async fn compare_portfolio(
        &self,
        followed: &[Followed],
        which: Which<'_>,
        tracker: &Tracker,
    ) -> Result<String> {
        let Which {
            ids,
            family,
            again,
            known,
        } = which;
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::Fetch);
        let map = self.portfolio_map(followed)?;
        let mut relations: Vec<&Relation> = map
            .relations
            .iter()
            .filter(|r| family.is_empty() && (ids.is_empty() || ids.contains(&r.from)))
            .collect();
        let variants = match (family, ids) {
            ("", []) => map.variants(),
            ("", _) => vec![],
            (name, _) => map.family(name).map_or(vec![], |f| f.relations()),
        };
        relations.extend(&variants);
        if known {
            let before = |r: &&Relation| {
                let f = fit(&self.store, r)?;
                Ok(f.is_some_and(|f| !f.checked_at.is_empty()))
            };
            let all: Result<Vec<bool>> = relations.iter().map(before).collect();
            let mut before = all?.into_iter();
            relations.retain(|_| before.next().unwrap_or(false));
        }
        if relations.is_empty() {
            bail!("no relation to compare");
        }
        if again {
            self.forget_answers(&relations, ids, family)?;
        }
        let uses = relations.iter().filter(|r| !r.is_variant());
        let users: BTreeSet<String> = uses.clone().map(|r| r.from.clone()).collect();
        let mut through = map.through();
        through.retain(|r| users.contains(&r.from));
        if known {
            // relations that were never compared are left to the user
            let mut before = Vec::new();
            for r in through {
                if fit(&self.store, &r)?.is_some_and(|f| !f.checked_at.is_empty()) {
                    before.push(r);
                }
            }
            through = before;
        }
        let there = |id: &str| {
            let of = |r: &Relation| r.from == id || r.to == id;
            relations.iter().any(|r| of(r)) || through.iter().any(of)
        };
        let items: Vec<Item> = map.items.iter().filter(|i| there(&i.id)).cloned().collect();
        let asked_of: Vec<&Relation> = uses.filter(|r| !r.makes()).copied().collect();
        let (sides, errors) = self.read_items(&items, tracker).await?;
        let mut notes: Vec<String> = errors
            .iter()
            .map(|e| {
                let of = |f: &str| e[f].as_str().unwrap_or("").to_string();
                format!("{} was not compared: {}", of("project"), of("error"))
            })
            .collect();
        let mut targets: Vec<Target> = Vec::new();
        for r in relations {
            let (Some(from), Some(to)) = (sides.get(&r.from), sides.get(&r.to)) else {
                continue;
            };
            let (a, b) = (map.item(&r.from), map.item(&r.to));
            let (Some(a), Some(b)) = (a, b) else { continue };
            let how = How::of(r);
            let with = With {
                relation: r,
                item: b,
                offers: to.offers(b),
                old: fit(&self.store, r)?.unwrap_or_default(),
            };
            // all products that a project uses are looked at together
            let same = |t: &&mut Target| how == How::Uses && t.how == how && t.from.id == a.id;
            match targets.iter_mut().find(same) {
                Some(t) => t.with.push(with),
                None => targets.push(Target {
                    how,
                    from: a,
                    needs: wanted(r, a, from),
                    with: vec![with],
                    offers: vec![],
                    bodies: vec![],
                    asked: vec![],
                    terms: match how {
                        How::Uses => Terms::of(&self.store, &map, &a.id)?,
                        _ => Terms::default(),
                    },
                    unsure: false,
                    through: false,
                }),
            }
        }
        if targets.is_empty() {
            bail!("{}", notes.join("\n"));
        }
        count_read(&map, &targets, &sides);
        tracker.stage(Stage::Embed);
        self.look_for_candidates(&mut targets, again, tracker)
            .await?;
        tracker.set_done(0);
        tracker.set_total(0);
        tracker.stage(Stage::Compare);
        count_similar(&targets);
        let glanced = self.glance(&mut targets, tracker).await;
        let done = self.compare(&targets, tracker).await?;
        let (compared, stories, unchecked) = (done.needs, done.stories, done.unchecked);
        if glanced.failed > 0 {
            let n = glanced.failed;
            notes.push(format!(
                "Compared only with capabilities of similar wording, as the AI did not check the \
                 list of all capabilities: {n}. They are checked again at the next comparison."
            ));
        }
        let whys = [
            glanced.why.filter(|_| glanced.failed > 0),
            done.why.filter(|_| unchecked > 0),
        ];
        for why in whys.into_iter().flatten() {
            let why = format!("Reason: {why:#}");
            notes.extend((!notes.contains(&why)).then_some(why));
        }
        drop(targets);
        let deep = self
            .compare_through(&map, &through, &sides, again, tracker)
            .await?;
        if deep.unchecked > 0 {
            notes.push(format!(
                "Not checked in the products that the products use: {}. They are checked again at \
                 the next comparison.",
                deep.unchecked
            ));
            let why = deep.why.map(|e| format!("Reason: {e:#}"));
            notes.extend(why.filter(|w| !notes.contains(w)));
        }
        let (map, sides) = (&map, &sides);
        let (apart, why) = self
            .judge_together(followed, &users, sides, done.together, again, tracker)
            .await?;
        if tracker.cancelled() {
            return Err(crate::analyzer::Cancelled.into());
        }
        let why = why.filter(|_| apart > 0).map(|e| format!("Reason: {e:#}"));
        notes.extend(why.filter(|w| !notes.contains(w)));
        if apart > 0 {
            notes.insert(
                0,
                format!("Products not assessed together: {apart}. They are shown separately."),
            );
        }
        if unchecked > 0 {
            notes.insert(
                0,
                format!(
                    "The AI could not check {unchecked} requirement{}: marked \"To be checked\".",
                    if unchecked == 1 { "" } else { "s" }
                ),
            );
        }
        // how rare a word is, is told by the texts of all
        let all = sides
            .values()
            .flat_map(|s| s.abilities.iter().chain(&s.reqs));
        let texts: Vec<&str> = all.map(|a| a.text.as_str()).collect();
        self.group_asks(map, sides, &texts).await?;
        self.group_variants(map, &texts).await?;
        let of = asked_of.iter().map(|r| r.to.clone()).collect();
        let judged = self
            .judge_requests(followed, &of, sides, again, tracker)
            .await?;
        if tracker.cancelled() {
            return Err(crate::analyzer::Cancelled.into());
        }
        if judged.failed > 0 {
            let unclear = judged.failed;
            let why = judged.why.map(|e| format!("Reason: {e:#}"));
            notes.extend(why.filter(|w| !notes.contains(w)));
            notes.insert(
                0,
                format!("Requests of several projects not checked for conflicts: {unclear}."),
            );
        }
        let needs = match compared {
            1 => "1 requirement compared.".to_string(),
            n => format!("{n} requirements compared."),
        };
        let of_variants = match stories {
            1 => "1 story of variants compared.".to_string(),
            n => format!("{n} stories of variants compared."),
        };
        let said = match (compared, stories) {
            (0, 0) if judged.checked + judged.failed > 0 => {
                format!("Requests checked for conflicts: {}.", judged.checked)
            }
            (0, 0) => "No changes since the last comparison.".into(),
            (_, 0) => needs,
            (0, _) => of_variants,
            _ => format!("{needs} {of_variants}"),
        };
        notes.insert(0, said);
        if again {
            self.store.put_setting(REPEAT_KEY, &Value::Null)?;
        }
        Ok(notes.join("\n"))
    }

    /// What the products an item uses leave open is looked for in the products that those use.
    async fn compare_through(
        &self,
        map: &Map,
        through: &[Relation],
        sides: &HashMap<String, Side>,
        again: bool,
        tracker: &Tracker,
    ) -> Result<Compared> {
        let none = Compared::default;
        let mut open: Vec<(&Item, Vec<Ability>, Vec<With>)> = Vec::new();
        for i in &map.items {
            let mut with = Vec::new();
            for r in through.iter().filter(|r| r.from == i.id) {
                if let (Some(item), Some(to)) = (map.item(&r.to), sides.get(&r.to)) {
                    with.push(With {
                        relation: r,
                        item,
                        offers: to.offers(item),
                        old: fit(&self.store, r)?.unwrap_or_default(),
                    });
                }
            }
            let Some(side) = sides.get(&i.id).filter(|_| !with.is_empty()) else {
                continue;
            };
            let direct = map.relations.iter().filter(|r| r.from == i.id);
            let direct: Result<Vec<Fit>> = direct
                .map(|r| Ok(fit(&self.store, r)?.unwrap_or_default()))
                .collect();
            let direct = direct?;
            let left = |n: &&Ability| {
                let said = |f: &Fit| f.needs.get(&n.id).is_some_and(|m| m.how == "manual");
                is_left(direct.iter().map(|f| f.needs.get(&n.id)))
                    || with.iter().any(|w| said(&w.old))
            };
            let needs: Vec<Ability> = side.needs(i).iter().filter(left).cloned().collect();
            // with nothing left, what was found earlier is forgotten
            if !needs.is_empty() || with.iter().any(|w| !w.old.needs.is_empty()) {
                open.push((i, needs, with));
            }
        }
        if open.is_empty() || tracker.cancelled() {
            return Ok(none());
        }
        let mut targets = Vec::new();
        let mut needs = Vec::new();
        for (from, of, with) in open {
            needs.push(of);
            targets.push((from, with));
        }
        let mut all: Vec<Target> = Vec::new();
        for ((from, with), needs) in targets.into_iter().zip(&needs) {
            all.push(Target {
                how: How::Uses,
                from,
                needs,
                with,
                offers: vec![],
                bodies: vec![],
                asked: vec![],
                terms: Terms::of(&self.store, map, &from.id)?,
                unsure: false,
                through: true,
            });
        }
        self.look_for_candidates(&mut all, again, tracker).await?;
        let glanced = self.glance(&mut all, tracker).await;
        let mut done = self.compare(&all, tracker).await?;
        done.unchecked = done.unchecked.max(glanced.failed);
        done.why = done.why.or(glanced.why);
        Ok(done)
    }

    /// Repeat the comparison: the AI is asked again also where nothing has changed. A repeat that
    /// did not get to its end is continued, unless something else is asked for.
    fn forget_answers(&self, all: &[&Relation], ids: &[String], family: &str) -> Result<()> {
        let level = self
            .s
            .ai_thinking
            .get(crate::ai_work::Work::Analysis.name());
        let what = json!({"ids": ids, "family": family, "thinking": level});
        let open = self.store.get_setting(REPEAT_KEY)?.unwrap_or_default();
        let fresh = open["at"].as_str().and_then(crate::dates::time);
        let day = jiff::SignedDuration::from_hours(24);
        if open["what"] == what && fresh.is_some_and(|t| crate::dates::since(t) < day) {
            return Ok(());
        }
        let users: BTreeSet<&str> = all.iter().map(|r| r.from.as_str()).collect();
        let products: BTreeSet<&str> = all.iter().map(|r| r.to.as_str()).collect();
        let of_users = ["glance", "fit", "doubt", "joint"].map(|k| (k, &users));
        for (kind, items) in of_users.into_iter().chain([("clash", &products)]) {
            for id in items {
                self.store.forget_result(&format!("{kind}:{id}>"))?;
            }
        }
        let now = json!({"what": what, "at": crate::dates::stamp_exact()});
        self.store.put_setting(REPEAT_KEY, &now)
    }

    /// Which needs are to be compared, each with the capabilities it may be about: `Target::asked`.
    pub(super) async fn look_for_candidates(
        &self,
        targets: &mut [Target<'_>],
        again: bool,
        tracker: &Tracker,
    ) -> Result<()> {
        let bodies = |of: &[Ability]| {
            let all: Vec<&str> = of.iter().map(|a| a.body.as_str()).collect();
            near::lean(&all)
        };
        let title = |text: &str, body: &str| clip(format!("{text}\n{body}").trim(), 2000);
        // the texts for the embedding model, each once
        let mut texts: Vec<String> = Vec::new();
        let mut place: HashMap<String, usize> = HashMap::new();
        let mut embed = |text: String| {
            *place.entry(text).or_insert_with_key(|t| {
                texts.push(t.clone());
                texts.len() - 1
            })
        };
        let mut offered: HashMap<&str, Vec<String>> = HashMap::new();
        let mut open = Vec::new();
        for t in targets.iter_mut() {
            for (w, with) in t.with.iter().enumerate() {
                t.offers.extend(with.offers.iter().map(|c| (w, c)));
                let id = with.relation.to.as_str();
                offered.entry(id).or_insert_with(|| bodies(with.offers));
            }
            let known: Vec<Known> = (t.with.iter())
                .map(|w| Known::new(Some(&w.old), w.offers).with_terms(Some(&t.terms)))
                .collect();
            let joints = super::joint::joints(&self.store, &t.from.id)?;
            let is_open = |n: &Ability| {
                let together = joints.get(&n.id).is_some_and(|j| j.status == COVERED);
                match is_open(t.how, n, &known, together && t.how == How::Uses) {
                    Open::No if again && t.with.iter().any(|w| w.old.decided(n).is_none()) => {
                        // what the user has decided stays
                        let provided = |m: &Match| m.status == COVERED || m.status == OWN;
                        let decided = |w: &With| w.old.decided(n).is_some_and(provided);
                        match t.with.iter().any(decided) {
                            true => Open::No,
                            false => Open::Yes,
                        }
                    }
                    Open::IfNews if again => Open::Yes,
                    open => open,
                }
            };
            let why: Vec<Open> = t.needs.iter().map(is_open).collect();
            if why.iter().all(|o| *o == Open::No) {
                open.push(None);
                continue;
            }
            let lean = bodies(t.needs);
            // what its terms mean is a part of what a need says
            let told: Vec<Vec<String>> = (t.needs.iter().zip(&why))
                .map(|(n, o)| match o {
                    Open::No => vec![],
                    _ => t.terms.said(&n.text, &n.body),
                })
                .collect();
            let titles: Vec<String> = (t.needs.iter().zip(&told))
                .map(|(n, told)| format!("{} {}", n.text, meanings(told)).trim().to_string())
                .collect();
            let of_needs: Vec<usize> = (titles.iter().zip(&lean).zip(&why))
                .map(|((n, body), o)| match o {
                    Open::No => usize::MAX,
                    _ => embed(title(n, body)),
                })
                .collect();
            let mut of_offers = Vec::new();
            for with in &t.with {
                let lean = &offered[with.relation.to.as_str()];
                let all = with.offers.iter().zip(lean);
                of_offers.extend(all.map(|(c, body)| (embed(title(&c.text, body)), body.clone())));
            }
            open.push(Some((why, lean, told, titles, of_needs, of_offers)));
        }
        if open.iter().all(Option::is_none) {
            return Ok(());
        }
        let vectors = match self.embedder.is_some() {
            true => self.vectors(&texts).await,
            false => Vectors::Words(vec![]),
        };
        let matched = self.sim_thresholds().0;
        for (t, open) in targets.iter_mut().zip(open) {
            if tracker.cancelled() {
                return Err(crate::analyzer::Cancelled.into());
            }
            let Some((why, lean, told, titles, of_needs, of_offers)) = open else {
                continue;
            };
            let needs = titles.iter().zip(&lean);
            let mut all: Vec<(&str, &str)> = needs.map(|(n, b)| (&n[..], &b[..])).collect();
            let offers = t.offers.iter().zip(&of_offers);
            all.extend(offers.map(|((_, c), (_, b))| (&c.text[..], &b[..])));
            let words = Words::of(&all);
            t.bodies = of_offers.iter().map(|x| x.1.clone()).collect();
            for (i, n) in t
                .needs
                .iter()
                .enumerate()
                .filter(|(i, _)| why[*i] != Open::No)
            {
                let left = |w: &usize| t.with[*w].old.decided(n).is_none();
                let with: Vec<usize> = (0..t.with.len()).filter(left).collect();
                let places: Vec<usize> = (0..t.offers.len())
                    .filter(|k| with.contains(&t.offers[*k].0))
                    .collect();
                let by_words: Vec<f32> = (places.iter())
                    .map(|k| words.sim(i, t.needs.len() + k))
                    .collect();
                let by_meaning: Option<Vec<f32>> = vectors.embedded().then(|| {
                    let of = |k: &usize| vectors.sim(of_needs[i], of_offers[*k].0);
                    places.iter().map(of).collect()
                });
                let linked: Vec<bool> = (places.iter())
                    .map(|k| near::is_linked(n, t.offers[*k].1))
                    .collect();
                let meaning = by_meaning.as_deref().map(|m| (m, matched));
                let mut near = near::pick(&by_words, meaning, &linked);
                let (mut sure, mut only) = (true, None);
                if why[i] == Open::IfNews {
                    let news = |k: &usize| {
                        let (w, c) = t.offers[places[*k]];
                        t.with[w].old.is_news(c)
                    };
                    let new: Vec<usize> = (0..places.len()).filter(news).collect();
                    match near::with_new(near.clone(), &by_words, meaning, &new) {
                        Some(with) => near = with,
                        None => sure = false,
                    }
                    let unseen = |k: &usize| {
                        let (w, c) = t.offers[*k];
                        t.with[w].old.is_unseen(c)
                    };
                    let unseen: Vec<usize> = match t.how {
                        How::Uses => places.iter().copied().filter(unseen).collect(),
                        _ => vec![],
                    };
                    if !sure && unseen.is_empty() {
                        continue;
                    }
                    only = Some(unseen);
                }
                near.iter_mut().for_each(|x| x.at = places[x.at]);
                t.asked.push(Asked {
                    need: n,
                    near,
                    with,
                    body: lean[i].clone(),
                    told: told[i].clone(),
                    only,
                    sure,
                    named: None,
                });
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    /// Ask the AI about the needs, and keep what it finds.
    async fn compare(&self, targets: &[Target<'_>], tracker: &Tracker) -> Result<Compared> {
        let mut out = Compared::default();
        let mut found: Vec<Vec<Option<Finding>>> = Vec::new();
        for t in targets {
            found.push(t.asked.iter().map(|a| t.same(a)).collect());
            let n = t.asked.len();
            *(match t.how {
                How::Variant => &mut out.stories,
                _ => &mut out.needs,
            }) += n;
        }
        let places = |how: How| {
            let of = targets
                .iter()
                .enumerate()
                .filter(move |(_, t)| t.how == how);
            of.flat_map(|(t, x)| (0..x.asked.len()).map(move |i| (t, i)))
        };
        for how in How::ALL {
            // the AI is asked about what has something like it in the products
            let ask: Vec<(usize, usize)> = places(how)
                .filter(|(t, i)| found[*t][*i].is_none() && !targets[*t].asked[*i].near.is_empty())
                .collect();
            let entries: Vec<Entry> = (ask.iter())
                .map(|(t, i)| targets[*t].entry(&targets[*t].asked[*i], None))
                .collect();
            let said = self.ask_about(&how.question(), &entries, tracker).await;
            out.why = out.why.or(said.why);
            for (k, v) in &said.about {
                let (t, i) = ask[*k];
                found[t][i] = targets[t].read(&targets[t].asked[i], v);
            }
        }
        // what the first look said of those that are looked at twice
        let mut doubted: HashMap<(usize, usize), &'static str> = HashMap::new();
        // what nothing in the products shows, or what is not even alike, is looked at again
        for how in [How::Uses, How::Makes] {
            let ask: Vec<(usize, usize)> = places(how)
                .filter(|(t, i)| {
                    let f = found[*t][*i].as_ref().filter(|f| f.how == "ai");
                    f.is_some_and(|f| targets[*t].is_doubtful(&targets[*t].asked[*i], f))
                })
                .collect();
            let entries: Vec<Entry> = (ask.iter())
                .map(|(t, i)| {
                    let by = found[*t][*i].iter().flat_map(|f| &f.by);
                    let named: Vec<usize> = by.map(|b| b.0).collect();
                    targets[*t].entry(&targets[*t].asked[*i], Some(&named))
                })
                .collect();
            let said = self.ask_about(&how.doubt(), &entries, tracker).await;
            out.why = out.why.or(said.why);
            for (k, (t, i)) in ask.into_iter().enumerate() {
                let (target, a) = (&targets[t], &targets[t].asked[i]);
                let again = said.about.get(&k).and_then(|v| target.read(a, v));
                let first = found[t][i].as_ref().map_or("", |f| f.status);
                if again.as_ref().is_some_and(|f| f.status != first) {
                    count(CHECKED, "Result changed", 1);
                }
                doubted.insert((t, i), first);
                found[t][i] = match (again, found[t][i].take()) {
                    (Some(f), before) => Some(Finding {
                        product: f.product.or(before.and_then(|b| b.product)),
                        ..target.proven(f)
                    }),
                    // not answered: it stays open for the next comparison
                    (None, Some(f)) if !tracker.cancelled() => {
                        out.unchecked += 1;
                        Some(Finding {
                            how: "similarity",
                            ..f
                        })
                    }
                    _ => None,
                };
            }
        }
        for (at, (t, found)) in targets.iter().zip(found).enumerate() {
            let mut new: Vec<Vec<(String, Match)>> = vec![vec![]; t.with.len()];
            for (i, (a, f)) in t.asked.iter().zip(found).enumerate() {
                let f = match f {
                    Some(f) => f,
                    // without an AI answer there is only what looks alike: it is to be checked
                    None if a.near.is_empty() || !tracker.cancelled() => {
                        out.unchecked += usize::from(!a.near.is_empty());
                        t.by_text(a)
                    }
                    None => continue,
                };
                if t.through {
                    let hit = f.how != "similarity" && f.how != UNPROVEN && !f.by.is_empty();
                    count(BEHIND, "Requirements looked for", 1);
                    count(
                        BEHIND,
                        "To be checked: a product behind has it",
                        usize::from(hit),
                    );
                } else if t.how == How::Uses {
                    let status = match f.how {
                        "similarity" | UNPROVEN => CHECK,
                        _ => f.status,
                    };
                    count(RESULT, words_for(status), 1);
                    trail(trail_of(t, a, &f, doubted.get(&(at, i)).copied(), status));
                }
                let (records, joint) = t.records(a, &f);
                for (w, mut m) in records {
                    if t.through && m.is_match() && !["similarity", UNPROVEN].contains(&&m.how[..])
                    {
                        m.how = THROUGH.into();
                    }
                    new[w].push((a.need.id.clone(), m));
                }
                if let Some(j) = joint.filter(|_| !t.through) {
                    let of = out.together.entry(t.from.id.clone()).or_default();
                    of.insert(a.need.id.clone(), j);
                }
            }
            for (with, new) in t.with.iter().zip(new) {
                self.keep(t, with, new, !tracker.cancelled())?;
            }
        }
        Ok(out)
    }

    /// Keep what was found about needs with one product. `all`: nothing is left to compare.
    fn keep(&self, t: &Target, with: &With, new: Vec<(String, Match)>, all: bool) -> Result<()> {
        let there: BTreeSet<&str> = t.needs.iter().map(|n| n.id.as_str()).collect();
        self.store.change_setting(&fit_key(with.relation), |now| {
            // what was decided on the page while the comparison ran stays
            let mut f: Fit = now
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let mut fresh: HashSet<String> = HashSet::new();
            for (id, m) in new {
                fresh.insert(id.clone());
                let before = with.old.needs.get(&id);
                let now = f.needs.get(&id);
                if !now.is_some_and(|x| x.how == "manual" && Some(x) != before) {
                    f.needs.insert(id, m);
                }
            }
            f.needs.retain(|id, _| there.contains(id.as_str()));
            if all {
                // else what is new stays so, for the next comparison
                if !t.unsure {
                    // an earlier version did not say which terms it compared with: its results
                    // stand with those of now
                    let narrow = !f.wide;
                    let kept = |n: &&Ability| narrow && !fresh.contains(&n.id);
                    for n in t.needs.iter().filter(kept) {
                        if let Some(m) = f.needs.get_mut(&n.id) {
                            m.terms = t.terms.said(&n.text, &n.body);
                        }
                    }
                    let offers = with.offers.iter();
                    f.offered = offers.map(|c| (c.id.clone(), c.hash.clone())).collect();
                    f.wide = true;
                }
                f.checked_at = crate::dates::stamp_exact();
            }
            Ok(json!(f))
        })?;
        Ok(())
    }

    /// Which needs of different projects ask a product for the same thing.
    async fn group_asks(
        &self,
        map: &Map,
        sides: &HashMap<String, Side>,
        texts: &[&str],
    ) -> Result<()> {
        for product in &map.items {
            let mut asks: Vec<(String, String, String)> = Vec::new();
            for r in map.relations.iter().filter(|r| r.to == product.id) {
                let Some(from) = map.item(&r.from) else {
                    continue;
                };
                let read;
                let side = match sides.get(&r.from) {
                    Some(s) => s,
                    None => {
                        let Some(s) = super::read::side(&self.store, &r.from)? else {
                            continue;
                        };
                        read = s;
                        &read
                    }
                };
                let Some(f) = fit(&self.store, r)? else {
                    continue;
                };
                for n in side.needs(from) {
                    let open = f.needs.get(&n.id);
                    if open.is_some_and(|m| [MISSING, PARTIAL].contains(&m.standing())) {
                        asks.push((r.from.clone(), n.id.clone(), n.text.clone()));
                    }
                }
            }
            self.group_alike(&asks_key(&product.id), &asks, texts)
                .await?;
        }
        Ok(())
    }

    /// Which stories of different variants are the same, of those the first one does not have.
    async fn group_variants(&self, map: &Map, texts: &[&str]) -> Result<()> {
        for f in map.families() {
            let mut rest: Vec<(String, String, String)> = Vec::new();
            for r in f.relations() {
                let (Some(item), Some(side)) =
                    (map.item(&r.from), super::read::side(&self.store, &r.from)?)
                else {
                    continue;
                };
                let known = fit(&self.store, &r)?.unwrap_or_default();
                for n in side.offers(item) {
                    if known.needs.get(&n.id).is_some_and(|m| m.caps.is_empty()) {
                        rest.push((r.from.clone(), n.id.clone(), n.text.clone()));
                    }
                }
            }
            self.group_alike(&asks_key(&f.key()), &rest, texts).await?;
        }
        Ok(())
    }

    /// Keep which of `all` (item, id, text) say the same. `texts`: those of all items, which tell
    /// how much a word says.
    pub(super) async fn group_alike(
        &self,
        key: &str,
        all: &[(String, String, String)],
        texts: &[&str],
    ) -> Result<()> {
        let mine: Vec<String> = all.iter().map(|a| a.2.clone()).collect();
        // the vectors of the demo are only words
        let v = match all.len() < 2 || self.s.demo_mode {
            true => Vectors::of_words(&[]),
            false => self.vectors(&mine).await,
        };
        let titles = mine.iter().map(String::as_str).chain(texts.iter().copied());
        let words = near::Words::of(&titles.map(|t| (t, "")).collect::<Vec<_>>());
        let (from, sure) = self.sim_thresholds();
        let same = move |a: usize, b: usize| match v.embedded() {
            false => words.sim(a, b) >= near::SAME,
            // opposites such as import and export are alike to a model, so the words count too
            true => {
                let sim = v.sim(a, b);
                sim >= sure || (sim >= (from + sure) / 2.0 && words.sim(a, b) >= near::HALF_SAME)
            }
        };
        // of dozens of projects, this takes seconds
        let n = all.len();
        let same = tokio::task::spawn_blocking(move || groups(n, same));
        let same = same.await?;
        let named: Vec<Vec<String>> = same
            .iter()
            .filter(|g| g.len() > 1)
            .map(|g| g.iter().map(|i| pair(&all[*i].0, &all[*i].1)).collect())
            .collect();
        self.store.put_setting(key, &json!(named))
    }

    /// Keep what the user decided about needs. "auto" forgets it: the next comparison decides.
    pub fn decide_match(&self, followed: &[Followed], d: &Decision) -> Result<Value> {
        if d.to == super::joint::TOGETHER {
            self.decide_together(followed, d)?;
            return Ok(json!({ "ok": true }));
        }
        let map = self.portfolio_map(followed)?;
        let all = match d.variant {
            true => map.variants(),
            false => map.relations.iter().cloned().chain(map.through()).collect(),
        };
        let related = |r: &Relation| r.from == d.from && r.to == d.to;
        let Some(relation) = all.into_iter().find(related) else {
            bail!("no relation between {} and {}", d.from, d.to);
        };
        let auto = d.status == "auto";
        if !auto && ![COVERED, PARTIAL, MISSING, OWN].contains(&d.status.as_str()) {
            bail!("a requirement is covered, partial, missing or own");
        }
        let side = |id: &str| -> Result<Side> {
            super::read::side(&self.store, id)?.ok_or_else(|| anyhow!("no data of {id} yet"))
        };
        let (from, to) = (side(&d.from)?, side(&d.to)?);
        let (a, b) = (map.item(&d.from), map.item(&d.to));
        let (Some(a), Some(b)) = (a, b) else {
            bail!("no item {}", d.from);
        };
        let mut caps = BTreeMap::new();
        for id in &d.caps {
            let c = to.offers(b).iter().find(|c| &c.id == id || &c.key == id);
            let c = c.ok_or_else(|| anyhow!("no capability {id} in {}", b.name))?;
            caps.insert(c.id.clone(), c.hash.clone());
        }
        let covers = matches!(d.status.as_str(), COVERED | PARTIAL);
        // none named: those the comparison found are confirmed
        let known = fit(&self.store, &relation)?.unwrap_or_default();
        let found = |id: &str| {
            let m = known.needs.get(id).map(|m| m.caps.clone());
            m.filter(|c| caps.is_empty() && !c.is_empty())
        };
        if covers && caps.is_empty() && d.needs.iter().any(|id| found(id).is_none()) {
            bail!("select the capability that covers it");
        }
        let mut hashes = Vec::new();
        for id in &d.needs {
            let n = wanted(&relation, a, &from).iter().find(|n| &n.id == id);
            let n = n.ok_or_else(|| anyhow!("no need {id}"))?;
            hashes.push((n.id.clone(), n.hash.clone()));
        }
        if hashes.is_empty() {
            bail!("no requirements selected");
        }
        let at = crate::dates::stamp_exact();
        self.store.change_setting(&fit_key(&relation), |now| {
            let mut f: Fit = now
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            for (id, hash) in hashes {
                if auto {
                    f.needs.remove(&id);
                    continue;
                }
                let differs = matches!(d.status.as_str(), PARTIAL | MISSING);
                let m = Match {
                    status: d.status.clone(),
                    caps: match covers {
                        true => found(&id).unwrap_or_else(|| caps.clone()),
                        false => BTreeMap::new(),
                    },
                    delta: match differs {
                        true => clip(d.delta.trim(), 500),
                        false => String::new(),
                    },
                    kind: match differs {
                        true => kind_of(&d.kind).into(),
                        false => String::new(),
                    },
                    how: "manual".into(),
                    hash,
                    at: at.clone(),
                    ..Match::default()
                };
                f.needs.insert(id, m);
            }
            Ok(json!(f))
        })?;
        Ok(json!({ "ok": true }))
    }

    /// Send needs that `product` does not cover to its Missing stories. Returns the gap.
    pub fn request_capability(
        &self,
        w: &super::views::World,
        product: &str,
        picked: &[(String, String)],
    ) -> Result<Value> {
        let item = w
            .map
            .item(product)
            .ok_or_else(|| anyhow!("no item {product}"))?;
        if picked.is_empty() || picked.len() > 20 {
            bail!("select 1-20 requirements");
        }
        let asks = w.asks(product);
        let all: Vec<&Value> = asks
            .iter()
            .flat_map(|g| g["needs"].as_array().into_iter().flatten())
            .collect();
        let mut reqs = Vec::new();
        for (from, need) in picked {
            let n = all
                .iter()
                .find(|n| n["item"] == from.as_str() && n["id"] == need.as_str())
                .ok_or_else(|| anyhow!("no need {need} that {} does not cover", item.name))?;
            let caps = n["caps"].as_array().into_iter().flatten();
            reqs.push(json!({
                "id": n["key"], "text": n["text"], "section": n["name"],
                "status": n["status"], "missing": n["delta"],
                "stories": caps.map(|c| json!({"key": c["key"], "summary": c["text"]}))
                    .collect::<Vec<_>>(),
            }));
        }
        let doc = crate::stories::PROJECT_NEEDS;
        self.add_spec_gap(&item.project, doc, "Requirements of projects", &reqs)
    }

    /// A changed capability was looked at: what it covers stands as it is.
    pub fn reviewed_change(&self, followed: &[Followed], item: &str, ids: &[String]) -> Result<()> {
        let map = self.portfolio_map(followed)?;
        let side = super::read::side(&self.store, item)?
            .ok_or_else(|| anyhow!("no data of {item} yet"))?;
        for r in (map.relations.iter().chain(&map.through())).filter(|r| r.to == item) {
            let key = fit_key(r);
            if self.store.get_setting(&key)?.is_none() {
                continue;
            }
            self.store.change_setting(&key, |now| {
                let mut f: Fit = now
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                for m in f.needs.values_mut() {
                    for (id, h) in m.caps.iter_mut().filter(|(id, _)| ids.contains(id)) {
                        if let Some(c) = side.ability(id) {
                            *h = c.hash.clone();
                        }
                    }
                }
                Ok(json!(f))
            })?;
        }
        Ok(())
    }
}

/// A repeated comparison that has not come to its end: `what` it is about, and since when.
const REPEAT_KEY: &str = "portfolio:repeat";

/// Count what was read for the comparison.
fn count_read(map: &Map, targets: &[Target], sides: &HashMap<String, Side>) {
    let mut needs = 0;
    let mut bare = 0;
    let none = |of: &[Ability]| of.iter().filter(|a| a.body.trim().is_empty()).count();
    let mut products: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    for t in targets.iter().filter(|t| t.how == How::Uses) {
        needs += t.needs.len();
        bare += none(t.needs);
        for w in &t.with {
            let id = w.relation.to.as_str();
            // by the rule the user has chosen for it
            let ready = || {
                let mut side = sides.get(id).cloned().unwrap_or_default();
                side.follow(map.rule(w.item));
                let is_ready = |c: &&Ability| super::ready::is_ready(&side, c);
                side.offers(w.item).iter().filter(is_ready).count()
            };
            products
                .entry(id)
                .or_insert_with(|| (w.offers.len(), ready(), none(w.offers)));
        }
    }
    count(READ, "Requirements", needs);
    count(READ, "Requirements without a description", bare);
    count(READ, "Capabilities", products.values().map(|p| p.0).sum());
    count(
        READ,
        "Capabilities without a description",
        products.values().map(|p| p.2).sum(),
    );
    count(
        READ,
        "Capabilities available",
        products.values().map(|p| p.1).sum(),
    );
}

/// Count what is compared, and what the search for similar texts found for it.
fn count_similar(targets: &[Target]) {
    let mine = || targets.iter().filter(|t| t.how == How::Uses);
    let asked = || mine().flat_map(|t| &t.asked);
    count(SIMILAR, "Requirements to compare", asked().count());
    let with = asked().filter(|a| a.near.iter().any(|x| x.like)).count();
    count(SIMILAR, "With a similar capability", with);
    let linked = asked().filter(|a| a.near.iter().any(|x| x.linked)).count();
    count(SIMILAR, "Linked with a capability in Jira", linked);
    let told = asked().filter(|a| !a.told.is_empty()).count();
    count(SIMILAR, "With a term that is explained", told);
}

fn words_for(status: &str) -> &'static str {
    match status {
        COVERED => "In the product",
        PARTIAL => "Partly in the product",
        MISSING => "Not in the product",
        OWN => "Project-specific",
        _ => "To be checked",
    }
}

/// How the result for a requirement came about. `first`: what the first look at it said, where
/// there was a second one.
fn trail_of(
    t: &Target,
    a: &Asked,
    f: &Finding,
    first: Option<&'static str>,
    status: &str,
) -> Trail {
    let listed = match a.named {
        None => "list not asked",
        Some(0) => "nothing likely in the list",
        Some(_) => "likely in the list",
    };
    let end = words_for(status);
    let path = match (f.how, first) {
        ("same", _) => format!("same text → {end}"),
        ("none", _) => format!("nothing similar, {listed} → {end}"),
        ("similarity", _) => format!("{listed} → no answer of the AI → {end}"),
        (_, None) => format!("{listed} → {end}"),
        (_, Some(first)) => {
            let first = words_for(first);
            let shown = if f.how == UNPROVEN {
                ", nothing quoted"
            } else {
                ""
            };
            format!("{listed} → {first} → second check{shown} → {end}")
        }
    };
    let n = |of: fn(&near::Near) -> bool| a.near.iter().filter(|x| of(x)).count();
    let mut detail = format!(
        "shown {} (similar {}, linked {})",
        a.near.len(),
        n(|x| x.like),
        n(|x| x.linked)
    );
    if let Some(n) = a.named {
        detail.push_str(&format!(", named in the list {n}"));
    }
    detail.push_str(&format!(", matched {}", f.by.len()));
    if !f.kind.is_empty() {
        detail.push_str(&format!(", delta: {}", f.kind));
    }
    let key = match a.need.key.is_empty() {
        true => &a.need.id,
        false => &a.need.key,
    };
    // "KIOSK KIOSK-1" says the project twice
    let own = key.strip_prefix(&t.from.id);
    Trail {
        key: match own.is_some_and(|rest| rest.starts_with('-')) {
            true => key.clone(),
            false => format!("{} {key}", t.from.id),
        },
        path,
        detail,
    }
}

/// Groups of `n` things, each like all others of its group.
pub(crate) fn groups(n: usize, like: impl Fn(usize, usize) -> bool) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    for i in 0..n {
        match out.iter_mut().find(|g| g.iter().all(|k| like(*k, i))) {
            Some(g) => g.push(i),
            None => out.push(vec![i]),
        }
    }
    out
}

/// The state of a need as it is shown: of a comparison that exists.
pub(crate) fn state<'a>(f: Option<&'a Fit>, need: &str) -> (&'a str, Option<&'a Match>) {
    let m = f.and_then(|f| f.needs.get(need));
    (m.map_or(OPEN, Match::standing), m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ability(id: &str, text: &str, hash: &str) -> Ability {
        Ability {
            id: id.into(),
            key: id.into(),
            text: text.into(),
            hash: hash.into(),
            ..Default::default()
        }
    }

    fn found(status: &str, caps: &[(&str, &str)]) -> Match {
        Match {
            status: status.into(),
            caps: caps
                .iter()
                .map(|(c, h)| (c.to_string(), h.to_string()))
                .collect(),
            hash: "n1".into(),
            how: "ai".into(),
            quote: "Card payment".into(),
            kind: if status == PARTIAL { "limit" } else { "" }.into(),
            asked: super::super::judge::ASKED,
            ..Default::default()
        }
    }

    /// A comparison that knows the capabilities as they are in `offers`.
    fn compared(m: Option<Match>, offers: &[Ability]) -> Fit {
        Fit {
            needs: m.map(|m| ("K-1".to_string(), m)).into_iter().collect(),
            offered: (offers.iter())
                .map(|c| (c.id.clone(), c.hash.clone()))
                .collect(),
            checked_at: "2026-01-01T10:00:00Z".into(),
            wide: true,
            ..Default::default()
        }
    }

    #[test]
    fn only_what_changed_is_compared_again() {
        let need = ability("K-1", "Pay by card", "n1");
        let offers = [ability("P-1", "Card payment", "c1")];
        let open = |m: &Match, need: &Ability, now: &[Ability]| {
            let f = compared(Some(m.clone()), &offers);
            is_open(How::Uses, need, &[Known::new(Some(&f), now)], false)
        };
        let never = [Known::new(None, &offers)];
        assert_eq!(is_open(How::Uses, &need, &never, false), Open::Yes);
        let m = found(COVERED, &[("P-1", "c1")]);
        assert_eq!(open(&m, &need, &offers), Open::No);
        // the AI has not judged it, or not said what the delta is about
        let mut half = found(PARTIAL, &[("P-1", "c1")]);
        assert_eq!(open(&half, &need, &offers), Open::No);
        half.kind.clear();
        assert_eq!(open(&half, &need, &offers), Open::Yes);
        half.how = "similarity".into();
        assert_eq!(open(&half, &need, &offers), Open::Yes);
        // nothing in the product shows it: asking the same again does not help
        half.how = UNPROVEN.into();
        assert_eq!(open(&half, &need, &offers), Open::No);
        // an earlier version did not ask what shows it
        let mut old = m.clone();
        old.quote.clear();
        assert_eq!(open(&old, &need, &offers), Open::Yes);
        // an earlier version compared only the start of a long text
        let mut start = found(PARTIAL, &[("P-1", "c1")]);
        start.asked = 0;
        let mut long = need.clone();
        assert_eq!(open(&start, &long, &offers), Open::No);
        long.body = "Paid at the terminal. ".repeat(80);
        assert_eq!(open(&start, &long, &offers), Open::Yes);
        assert_eq!(open(&half, &long, &offers), Open::No);
        // the need, or what covers it, was changed
        let other = ability("K-1", "Pay by card or phone", "n2");
        assert_eq!(open(&m, &other, &offers), Open::Yes);
        let changed = [ability("P-1", "Card payment up to 50", "c2")];
        assert_eq!(open(&m, &need, &changed), Open::Yes);
        assert_eq!(open(&m, &need, &[]), Open::Yes);
        // what the user decided stays until the need changes
        let by_hand = Match {
            how: "manual".into(),
            ..found(MISSING, &[])
        };
        assert_eq!(open(&by_hand, &need, &changed), Open::No);
        assert_eq!(open(&by_hand, &other, &offers), Open::Yes);
    }

    #[test]
    fn what_is_new_in_a_product_can_cover_what_was_missing() {
        let need = ability("K-1", "Pay by card", "n1");
        let offers = [ability("P-1", "Refunds", "c1")];
        let new = [
            ability("P-1", "Refunds", "c1"),
            ability("P-2", "Contactless", "c2"),
        ];
        let changed = [ability("P-1", "Refunds and card payment", "c3")];
        let missing = compared(Some(found(MISSING, &[])), &offers);
        // an earlier version called too much missing
        let old = Match {
            asked: 0,
            ..found(MISSING, &[])
        };
        let old = compared(Some(old), &offers);
        let open = |f: &Fit, now: &[Ability]| {
            is_open(How::Uses, &need, &[Known::new(Some(f), now)], false)
        };
        assert_eq!(open(&old, &offers), Open::Yes);
        assert_eq!(open(&missing, &offers), Open::No);
        assert_eq!(open(&missing, &new), Open::IfNews);
        assert_eq!(open(&missing, &changed), Open::IfNews);
        // what is covered already is not looked for again
        let covered = compared(Some(found(COVERED, &[("P-1", "c1")])), &offers);
        assert_eq!(open(&covered, &new), Open::No);
        // results of earlier versions know only which capabilities there were
        let old =
            json!({"needs": missing.needs, "offered": ["P-1"], "checked_at": "x", "wide": true});
        let old: Fit = serde_json::from_value(old).unwrap();
        assert_eq!(open(&old, &changed), Open::No);
        assert_eq!(open(&old, &new), Open::IfNews);
        let again: Fit = serde_json::from_value(json!(missing)).unwrap();
        assert_eq!(open(&again, &changed), Open::IfNews);
    }

    #[test]
    fn what_was_missing_is_looked_for_in_all_that_a_product_can_do() {
        let need = ability("K-1", "Assembly areas", "n1");
        let offers = [ability("P-1", "Draw shapes", "c1")];
        let before = |m: Match| Fit {
            wide: false,
            ..compared(Some(m), &offers)
        };
        let open = |f: &Fit, how| is_open(how, &need, &[Known::new(Some(f), &offers)], false);
        // an earlier version looked only at similar words
        let missing = before(found(MISSING, &[]));
        assert_eq!(open(&missing, How::Uses), Open::IfNews);
        assert!(missing.is_unseen(&offers[0]) && !missing.is_news(&offers[0]));
        assert_eq!(open(&missing, How::Variant), Open::No);
        let covered = before(found(COVERED, &[("P-1", "c1")]));
        assert_eq!(open(&covered, How::Uses), Open::No);
        let now = compared(Some(found(MISSING, &[])), &offers);
        assert_eq!(open(&now, How::Uses), Open::No);
        assert!(!now.is_unseen(&offers[0]) && now.is_unseen(&ability("P-2", "Buffer", "c2")));
    }

    #[test]
    fn a_need_is_compared_again_when_a_term_gets_another_meaning() {
        let need = ability("K-1", "Assembly areas", "n1");
        let offers = [ability("P-1", "Draw shapes", "c1")];
        let terms = |of: &[(&str, &str)]| {
            Terms::new(of.iter().map(|(t, m)| (t.to_string(), m.to_string())))
        };
        let open = |told: &[&str], wide, now: &Terms| {
            let m = Match {
                terms: told.iter().map(|t| t.to_string()).collect(),
                ..found(MISSING, &[])
            };
            let f = Fit {
                wide,
                ..compared(Some(m), &offers)
            };
            let known = [Known::new(Some(&f), &offers).with_terms(Some(now))];
            is_open(How::Uses, &need, &known, false)
        };
        let shape = terms(&[("assembly area", "shape on the map"), ("AO", "area")]);
        assert_eq!(open(&[], true, &shape), Open::Yes);
        assert_eq!(
            open(&["assembly area: shape on the map"], true, &shape),
            Open::No
        );
        assert_eq!(open(&["assembly area: a place"], true, &shape), Open::Yes);
        assert_eq!(
            open(&["assembly area: a place"], true, &terms(&[])),
            Open::Yes
        );
        assert_eq!(open(&[], true, &terms(&[("AO", "area")])), Open::No);
        // of an earlier version: only what was left open is looked at again
        assert_eq!(open(&[], false, &shape), Open::IfNews);
    }

    #[test]
    fn a_need_is_compared_with_all_products_at_once() {
        let need = ability("K-1", "Pay by card", "n1");
        let (p, q) = (
            [ability("P-1", "Card payment", "c1")],
            [ability("Q-1", "Map", "d1")],
        );
        let done = compared(Some(found(COVERED, &[("P-1", "c1")])), &p);
        let part = compared(Some(found(PARTIAL, &[("P-1", "c1")])), &p);
        let elsewhere = compared(Some(found(ELSEWHERE, &[])), &q);
        let nothing = compared(Some(found(MISSING, &[])), &q);
        let open = |a: Option<&Fit>, b: Option<&Fit>, together| {
            let all = [Known::new(a, &p), Known::new(b, &q)];
            is_open(How::Uses, &need, &all, together)
        };
        // one product does it: it is not looked for in another one
        assert_eq!(open(Some(&done), None, false), Open::No);
        assert_eq!(open(Some(&part), None, false), Open::Yes);
        assert_eq!(open(Some(&part), Some(&nothing), false), Open::No);
        assert_eq!(open(Some(&part), Some(&elsewhere), false), Open::No);
        // they do it together
        assert_eq!(open(Some(&part), None, true), Open::No);
        // the product that had it is not used any more
        assert_eq!(open(Some(&elsewhere), Some(&elsewhere), false), Open::Yes);
        // the user has decided about both, or that one does it
        let by_hand = |status: &str| {
            let m = Match {
                how: "manual".into(),
                ..found(status, &[])
            };
            compared(Some(m), &p)
        };
        let (no, yes) = (by_hand(MISSING), by_hand(COVERED));
        assert_eq!(open(Some(&no), Some(&no), false), Open::No);
        assert_eq!(open(Some(&no), None, false), Open::Yes);
        assert_eq!(open(Some(&yes), None, false), Open::No);
    }

    #[test]
    fn everything_in_a_group_is_alike() {
        // 4 is like 2, not like 1
        let v = [2, 10, 1, 11, 4];
        let g = groups(v.len(), |a, b| i32::abs(v[a] - v[b]) < 3);
        assert_eq!(g, vec![vec![0, 2], vec![1, 3], vec![4]]);
    }
}
