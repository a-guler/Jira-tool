//! What a project needs, compared with what a product it uses can do.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{anyhow, bail, Result};
use futures::stream::{self, StreamExt};
use futures::FutureExt;
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use super::proof::{self, UNPROVEN};
use super::read::{Ability, Side};
use super::{asks_key, fit_key, pair, Followed, Item, Map, Relation};
use super::{kind_of, CHECK, COVERED, MISSING, OPEN, OWN, PARTIAL};
use crate::ai::{Entries, Learned};
use crate::ai_work::Work;
use crate::analyzer::{clip, language_rule, wait_cancelled, Analyzer};
use crate::answer::jira_key;
use crate::progress::{Stage, Tracker};
use crate::store::Store;
use crate::stories::Vectors;

pub const FIT_SYSTEM: &str = "You are a systems engineer comparing what a project needs with what \
a product it builds on can already do. You get numbered needs of the project, each with the \
capabilities of the product most similar to it. They are only the most similar ones: often none \
of them does what is needed.
For each need answer:
- capabilities: the keys of the given capabilities that do it or a part of it, only keys listed \
  under that need, and none that is only about the same subject.
- quote: the words of these capabilities that say so, copied exactly and not translated, at most \
  25 words; empty when there are none.
- verdict: covered (the given capabilities together do all of it as they are), partial (they do \
  only part of it, or with other limits, conditions, data or interfaces), missing (none of them \
  does it), or own (it is about something only this project has, such as its delivery, its \
  installation site, its training or its paperwork, which a product would not offer).
- delta: for partial and missing, what the project has to add or change, in one short sentence \
  that names the behaviour, limit or condition; else empty.
- kind: for partial and missing, what the delta is about: limit (a number such as a capacity, \
  range, time or accuracy), interface (a protocol, format, device or connection to another \
  system), data (its contents, fields or units), environment (the platform, installation, power, \
  climate or network it runs in) or function (anything else it does); else none.
Judge by meaning, not by wording. The same word, subject, screen or device is not enough: a \
capability counts only when it does what the need asks for, to the same thing and for the same \
purpose. Do not assume what its text does not say; without words to quote, the verdict is missing. \
A capability for the same feature with another number, limit or condition is partial. A capability marked [linked] was linked with the need by the team: a hint, \
not a proof. Answer for every need, by its number.";

/// Bump when the prompt or the answer format changes, so cached answers are not re-used.
const FIT_VERSION: &str = "fit-3";
pub const NEEDS_PER_CALL: usize = 20;
/// Capabilities shown per need.
const CANDIDATES: usize = 5;

/// An answer about one entry of a request, by the entry's number.
pub(super) trait Numbered {
    fn number(&mut self) -> &mut u32;
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct Verdicts<T> {
    items: Vec<T>,
}

impl Numbered for FitVerdict {
    fn number(&mut self) -> &mut u32 {
        &mut self.n
    }
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct FitVerdict {
    /// The need's number
    pub n: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The words of the capabilities that say so
    #[serde(default)]
    pub quote: String,
    #[schemars(extend("enum" = ["covered", "partial", "missing", "own"]))]
    pub verdict: String,
    #[serde(default)]
    pub delta: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["function", "limit", "interface", "data", "environment", "none"]))]
    pub kind: String,
}

/// What the comparison says about a need.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Match {
    /// covered, partial, missing or own; check: not judged, see `standing`
    pub status: String,
    /// The capabilities that do it, with their text's hash when it was compared
    pub caps: BTreeMap<String, String>,
    pub delta: String,
    /// What the delta is about, one of `KINDS`; empty: not said (compared by an earlier version)
    pub kind: String,
    /// "ai" or "manual"; "similarity": the AI did not answer, these are only the capabilities with
    /// a similar text or a link; "unproven": the AI named them, but nothing in their text that says
    /// so; "none": the product has nothing like it
    pub how: String,
    /// The words of the capabilities that say so
    pub quote: String,
    /// Of the need's text when it was compared
    pub hash: String,
    /// When the user decided it
    pub at: String,
}

impl Match {
    /// The status that counts: what only looks alike is still to be checked.
    pub fn standing(&self) -> &str {
        match self.how.as_str() {
            "similarity" | UNPROVEN => CHECK,
            _ => &self.status,
        }
    }
}

/// The comparison of a relation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Fit {
    pub checked_at: String,
    /// The needs, by id
    pub needs: BTreeMap<String, Match>,
    /// The capabilities there were: a new one can cover what was missing
    pub offered: BTreeSet<String>,
    pub notes: Vec<String>,
}

impl Fit {
    /// The need has to be compared (again): it is new or changed, what covers it changed, it is
    /// not covered and there are new capabilities, or the AI has not said (all of) it yet.
    pub(crate) fn is_open(
        &self,
        r: &Relation,
        need: &Ability,
        offers: &HashMap<&str, &Ability>,
    ) -> bool {
        let Some(m) = self.needs.get(&need.id) else {
            return true;
        };
        if m.how == "manual" && m.hash == need.hash {
            return false;
        }
        m.hash != need.hash
            || m.how == "similarity"
            || (m.how == "ai" && m.status == PARTIAL && m.kind.is_empty())
            // of an earlier version, which did not ask what in the product says so
            || (!r.is_variant() && proof::claims(m) && m.quote.is_empty())
            || m.caps
                .iter()
                .any(|(id, h)| offers.get(id.as_str()).is_none_or(|c| &c.hash != h))
            || (m.status != COVERED
                && m.status != OWN
                && offers.keys().any(|id| !self.offered.contains(*id)))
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

/// One request: the places of its entries, and what each is called (its number) and says.
pub(super) type Call = (Vec<usize>, Vec<(String, String)>);

/// Requests about the entries `ask`; `entry` writes one, given its number in the request and its
/// place.
pub(super) fn in_calls(
    ask: &[usize],
    per_call: usize,
    entry: impl Fn(usize, usize) -> String,
) -> Vec<Call> {
    ask.chunks(per_call)
        .map(|chunk| {
            let of = chunk.iter().enumerate();
            let entries = of.map(|(k, i)| ((k + 1).to_string(), entry(k + 1, *i)));
            (chunk.to_vec(), entries.collect())
        })
        .collect()
}

/// The needs of one relation that are to be compared, each with its candidates.
struct Asked<'a> {
    relation: &'a Relation,
    needs: Vec<&'a Ability>,
    offers: &'a [Ability],
    /// Places in `offers`, with the similarity, the best first; those linked in Jira before others
    near: Vec<Vec<(usize, f32, bool)>>,
    old: Fit,
    embedded: bool,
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
            let before = |r: &&Relation| Ok(fit(&self.store, r)?.is_some());
            let all: Result<Vec<bool>> = relations.iter().map(before).collect();
            let mut before = all?.into_iter();
            relations.retain(|_| before.next().unwrap_or(false));
        }
        if relations.is_empty() {
            bail!("no relation to compare");
        }
        let there = |id: &str| relations.iter().any(|r| r.from == id || r.to == id);
        let items: Vec<Item> = map.items.iter().filter(|i| there(&i.id)).cloned().collect();
        let uses = relations.iter().filter(|r| !r.is_variant());
        let users: BTreeSet<String> = uses.clone().map(|r| r.from.clone()).collect();
        let asked_of: Vec<&Relation> = uses.filter(|r| !r.makes()).copied().collect();
        let (sides, errors) = self.read_items(&items, tracker).await?;
        let mut notes: Vec<String> = errors
            .iter()
            .map(|e| {
                let of = |f: &str| e[f].as_str().unwrap_or("").to_string();
                format!("{} was not compared: {}", of("project"), of("error"))
            })
            .collect();
        tracker.stage(Stage::Embed);
        let mut asked = Vec::new();
        for r in relations {
            let (Some(from), Some(to)) = (sides.get(&r.from), sides.get(&r.to)) else {
                continue;
            };
            let (a, b) = (map.item(&r.from), map.item(&r.to));
            let (Some(a), Some(b)) = (a, b) else { continue };
            asked.push(
                self.prepare(r, wanted(r, a, from), to.offers(b), again)
                    .await?,
            );
            if tracker.cancelled() {
                return Err(crate::analyzer::Cancelled.into());
            }
        }
        if asked.is_empty() {
            bail!("{}", notes.join("\n"));
        }
        let calls: usize = asked
            .iter()
            .map(|a| a.needs.len().div_ceil(NEEDS_PER_CALL))
            .sum();
        tracker.set_done(0);
        tracker.set_total(calls);
        tracker.stage(Stage::Compare);
        let (mut compared, mut stories, mut unchecked) = (0, 0, 0);
        // relations side by side, so that small ones do not leave the AI idle
        let at_once = self.s.ai_concurrency.max(1);
        let (free, map, sides) = (&Semaphore::new(at_once), &map, &sides);
        let mut work = Vec::new();
        for a in asked {
            let variant = a.relation.is_variant();
            let done = self.compare(map, sides, a, tracker, free);
            work.push(done.map(move |r| (variant, r)).boxed());
        }
        let mut comparing = stream::iter(work).buffer_unordered(at_once);
        while let Some((variant, done)) = comparing.next().await {
            let (n, failed, why) = done?;
            *(if variant { &mut stories } else { &mut compared }) += n;
            unchecked += failed;
            let why = why.filter(|_| failed > 0).map(|e| format!("Reason: {e:#}"));
            notes.extend(why.filter(|w| !notes.contains(w)));
        }
        drop(comparing);
        let (apart, why) = self
            .judge_together(followed, &users, sides, tracker)
            .await?;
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
        self.group_asks(map, sides).await?;
        self.group_variants(map).await?;
        let of = asked_of.iter().map(|r| r.to.clone()).collect();
        let judged = self.judge_requests(followed, &of, sides, tracker).await?;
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
        Ok(notes.join("\n"))
    }

    /// What of a relation to compare, with the most similar capabilities.
    async fn prepare<'a>(
        &self,
        relation: &'a Relation,
        needs: &'a [Ability],
        offers: &'a [Ability],
        again: bool,
    ) -> Result<Asked<'a>> {
        let old = fit(&self.store, relation)?.unwrap_or_default();
        let by_id: HashMap<&str, &Ability> = offers.iter().map(|c| (c.id.as_str(), c)).collect();
        let decided = |n: &Ability| {
            let m = old.needs.get(&n.id);
            m.is_some_and(|m| m.how == "manual" && m.hash == n.hash)
        };
        let needs: Vec<&Ability> = needs
            .iter()
            .filter(|n| !decided(n) && (again || old.is_open(relation, n, &by_id)))
            .collect();
        if needs.is_empty() {
            return Ok(Asked {
                relation,
                needs,
                offers,
                near: vec![],
                old,
                embedded: false,
            });
        }
        let mut texts: Vec<String> = needs.iter().map(|n| text_of(n)).collect();
        texts.extend(offers.iter().map(text_of));
        let v = self.vectors(&texts).await;
        let near = needs
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let linked = |c: &Ability| {
                    n.links.contains(&c.key)
                        || c.links.iter().any(|l| *l == n.key || n.stories.contains(l))
                };
                let mut near: Vec<(usize, f32, bool)> = offers
                    .iter()
                    .enumerate()
                    .map(|(k, c)| (k, v.sim(i, needs.len() + k), linked(c)))
                    .filter(|(_, sim, linked)| *sim > 0.0 || *linked)
                    .collect();
                near.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.total_cmp(&a.1)));
                let first = near.iter().take_while(|x| x.2).count();
                near.truncate(CANDIDATES.max(first.min(CANDIDATES) + 3));
                near
            })
            .collect();
        Ok(Asked {
            relation,
            needs,
            offers,
            near,
            old,
            embedded: v.embedded(),
        })
    }

    /// Compare the needs of a relation and keep the result. Returns how many were compared, how
    /// many the AI said nothing about, and why.
    async fn compare(
        &self,
        map: &Map,
        sides: &HashMap<String, Side>,
        a: Asked<'_>,
        tracker: &Tracker,
        free: &Semaphore,
    ) -> Result<(usize, usize, Option<anyhow::Error>)> {
        let r = a.relation;
        let name = |id: &str| {
            let i = map.item(id);
            i.map_or(id.to_string(), |i| match i.name == i.id {
                true => i.id.clone(),
                false => format!("{} ({})", i.name, i.id),
            })
        };
        let head = match r.makes() {
            _ if r.is_variant() => format!(
                "Two variants of the same product or project: {} and {}. The needs are what the \
                 first one does; the question is whether the second one does the same. covered: the \
                 same behaviour. partial: the same feature with other limits, conditions, data or \
                 operation; the delta says how the first one differs. own: only about the platform \
                 of the first one, such as its installer or the browsers it supports.",
                name(&r.from),
                name(&r.to)
            ),
            false => format!(
                "Project: {}. Product it uses: {}.",
                name(&r.from),
                name(&r.to)
            ),
            true => format!(
                "Project: {}. Product made from it: {}. The needs are what the project built; the \
                 question is whether the product has it.",
                name(&r.from),
                name(&r.to)
            ),
        };
        let system = format!("{FIT_SYSTEM}{}", language_rule(&self.s.output_language));
        let ask: Vec<usize> = (0..a.needs.len())
            .filter(|i| !a.near[*i].is_empty())
            .collect();
        let part = |a: &Ability| match a.area.is_empty() {
            true => String::new(),
            false => format!(" (part: {})", a.area),
        };
        // a need with those of its candidates that `shown` lets through
        let write = |k: usize, i: usize, shown: &dyn Fn(&Ability) -> bool| {
            let n = a.needs[i];
            let area = part(n);
            let mut t = format!("=== Need {k} [{}]{area}\n{}", n.key, n.text);
            if !n.body.trim().is_empty() {
                t.push_str(" | ");
                t.push_str(n.body.trim());
            }
            t.push_str("\nCapabilities:");
            for (c, _, linked) in &a.near[i] {
                let c = &a.offers[*c];
                if !shown(c) {
                    continue;
                }
                let mark = if *linked { " [linked]" } else { "" };
                t.push_str(&format!(
                    "\n- {}{mark}{} {} | {}",
                    c.key,
                    part(c),
                    clip(&c.text, 200),
                    c.body.trim()
                ));
            }
            t
        };
        let entry = |k: usize, i: usize| write(k, i, &|_| true);
        let project = map.item(&r.from).map_or("", |i| i.project.as_str());
        let (said, mut why) = self
            .verdicts(
                project,
                &system,
                &head,
                in_calls(&ask, NEEDS_PER_CALL, entry),
                tracker,
                free,
            )
            .await?;
        let mut found: HashMap<usize, Match> = said
            .into_iter()
            .filter_map(|(i, x)| Some((i, read_verdict(&x, a.needs[i], &a.near[i], a.offers)?)))
            .collect();
        let mut failed = ask.iter().filter(|i| !found.contains_key(i)).count();
        // without an AI answer there is only what looks alike: it is to be checked
        let (matched, _) = self.sim_thresholds();
        let like = if a.embedded { matched } else { 0.3 };
        // what nothing in the product shows, or what is not even alike, is looked at again
        let mut doubtful: Vec<usize> = match r.is_variant() {
            true => vec![],
            false => (found.iter())
                .filter(|(i, m)| proof::is_doubtful(m, &a.near[**i], a.offers, like))
                .map(|(i, _)| *i)
                .collect(),
        };
        doubtful.sort_unstable();
        if !doubtful.is_empty() {
            let named = |k: usize, i: usize| write(k, i, &|c| found[&i].caps.contains_key(&c.id));
            let calls = in_calls(&doubtful, NEEDS_PER_CALL, named);
            tracker.set_total(tracker.snapshot().total + calls.len());
            let system = format!(
                "{}{}",
                proof::DOUBT_SYSTEM,
                language_rule(&self.s.output_language)
            );
            let (said, e) = self
                .verdicts(project, &system, &head, calls, tracker, free)
                .await?;
            why = why.or(e);
            for i in doubtful {
                let again = said.get(&i);
                let m = again.and_then(|x| read_verdict(x, a.needs[i], &a.near[i], a.offers));
                let Some(mut m) = m else {
                    // not answered: it stays open for the next comparison
                    failed += 1;
                    found.entry(i).and_modify(|m| m.how = "similarity".into());
                    continue;
                };
                let of = a.offers.iter().filter(|c| m.caps.contains_key(&c.id));
                if proof::claims(&m) && !proof::is_quoted(&m.quote, of) {
                    m.how = UNPROVEN.into();
                }
                found.insert(i, m);
            }
        }
        for i in 0..a.needs.len() {
            let unsaid = || by_text(a.needs[i], &a.near[i], a.offers, like);
            found.entry(i).or_insert_with(unsaid);
        }
        let (compared, stamp) = (a.needs.len(), crate::dates::stamp_exact());
        let there: BTreeSet<&str> = sides
            .get(&r.from)
            .zip(map.item(&r.from))
            .map(|(s, i)| wanted(r, i, s).iter().map(|n| n.id.as_str()).collect())
            .unwrap_or_default();
        let new: Vec<(String, Match)> = found
            .into_iter()
            .map(|(i, m)| (a.needs[i].id.clone(), m))
            .collect();
        let offered: BTreeSet<String> = a.offers.iter().map(|c| c.id.clone()).collect();
        let old = a.old;
        self.store.change_setting(&fit_key(r), |now| {
            // what was decided on the page while the comparison ran stays
            let mut f: Fit = now
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            for (id, m) in new {
                let before = old.needs.get(&id);
                let decided = f
                    .needs
                    .get(&id)
                    .is_some_and(|x| x.how == "manual" && Some(x) != before);
                if !decided {
                    f.needs.insert(id, m);
                }
            }
            f.needs.retain(|id, _| there.contains(id.as_str()));
            f.offered = offered;
            f.checked_at = stamp;
            Ok(json!(f))
        })?;
        Ok((compared, failed, why))
    }

    /// Ask the AI for its verdicts, one request per call. Returns them by the place of the entry,
    /// and why some have none.
    pub(super) async fn verdicts<T>(
        &self,
        project: &str,
        system: &str,
        head: &str,
        calls: Vec<Call>,
        tracker: &Tracker,
        free: &Semaphore,
    ) -> Result<(HashMap<usize, T>, Option<anyhow::Error>)>
    where
        T: Numbered + Serialize + DeserializeOwned + JsonSchema + Send,
    {
        let learned = &Learned::default();
        type Answered<T> = (Vec<usize>, Verdicts<T>, Option<anyhow::Error>);
        let answers: Vec<Answered<T>> = stream::iter(calls)
            .map(|(chunk, entries)| async move {
                let nothing = || Verdicts { items: vec![] };
                let stop = || tracker.cancelled() || tracker.over_budget();
                if stop() {
                    return (chunk, nothing(), None);
                }
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head,
                    entries,
                    learned,
                    stop: &stop,
                };
                let user = question.whole() + "\n";
                let fp = self.fingerprint(Work::Analysis, &format!("{FIT_VERSION}{system}"), &user);
                let item = format!("fit:{}", &fp[..16]);
                let saved = self.store.cached_result(project, &item, &fp).ok().flatten();
                if let Some(v) = saved.and_then(|v| serde_json::from_value(v).ok()) {
                    tracker.batch_done(1, 0);
                    return (chunk, v, None);
                }
                let _turn = free.acquire().await;
                if stop() {
                    return (chunk, nothing(), None);
                }
                let call = question.each(false, |r: Verdicts<T>| {
                    let named = |mut v: T| (v.number().to_string(), v);
                    r.items.into_iter().map(named).collect()
                });
                let answers = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return (chunk, nothing(), None),
                };
                let items = answers.found.into_iter().map(|(i, mut v)| {
                    *v.number() = i as u32 + 1;
                    v
                });
                let v = Verdicts {
                    items: items.collect(),
                };
                if v.items.len() == chunk.len() {
                    let _ = self.store.put_cached_result(project, &item, &fp, &json!(v));
                }
                let none = usize::from(v.items.is_empty());
                tracker.batch_done(1 - none, none);
                (chunk, v, answers.error)
            })
            .buffer_unordered(self.s.ai_concurrency.max(1))
            .collect()
            .await;
        if tracker.cancelled() {
            return Err(crate::analyzer::Cancelled.into());
        }

        let (mut found, mut why) = (HashMap::new(), None);
        for (chunk, v, e) in answers {
            why = why.or(e);
            for mut x in v.items {
                let place = (*x.number() as usize)
                    .checked_sub(1)
                    .and_then(|k| chunk.get(k));
                if let Some(i) = place {
                    found.insert(*i, x);
                }
            }
        }
        Ok((found, why))
    }

    /// Which needs of different projects ask a product for the same thing.
    async fn group_asks(&self, map: &Map, sides: &HashMap<String, Side>) -> Result<()> {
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
            self.group_alike(&asks_key(&product.id), &asks).await?;
        }
        Ok(())
    }

    /// Which stories of different variants are the same, of those the first one does not have.
    async fn group_variants(&self, map: &Map) -> Result<()> {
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
            self.group_alike(&asks_key(&f.key()), &rest).await?;
        }
        Ok(())
    }

    /// Keep which of `all` (item, id, text) say the same.
    pub(super) async fn group_alike(
        &self,
        key: &str,
        all: &[(String, String, String)],
    ) -> Result<()> {
        let texts: Vec<String> = all.iter().map(|a| a.2.clone()).collect();
        let v = match all.len() {
            0 | 1 => Vectors::of_words(&texts),
            _ => self.vectors(&texts).await,
        };
        let at = if v.embedded() {
            self.sim_thresholds().0
        } else {
            0.5
        };
        // of dozens of projects, this takes seconds
        let n = all.len();
        let same = tokio::task::spawn_blocking(move || groups(n, |a, b| v.sim(a, b) >= at)).await?;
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
            false => map.relations.clone(),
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
                    quote: String::new(),
                    hash,
                    at: at.clone(),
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
        for r in map.relations.iter().filter(|r| r.to == item) {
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

/// The AI's verdict on a need, with capabilities it was shown.
fn read_verdict(
    v: &FitVerdict,
    need: &Ability,
    near: &[(usize, f32, bool)],
    offers: &[Ability],
) -> Option<Match> {
    let mut status = v.verdict.trim().to_lowercase().replace([' ', '-'], "_");
    status = match status.as_str() {
        "covered" | "partial" | "missing" | "own" => status,
        "partly" | "partially" | "partially_covered" | "partly_covered" => PARTIAL.into(),
        "not_covered" => MISSING.into(),
        "project_specific" | "project_own" => OWN.into(),
        _ => return None,
    };
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b) || jira_key(a) == b;
    let mut caps: BTreeMap<String, String> = near
        .iter()
        .map(|(i, _, _)| &offers[*i])
        .filter(|c| v.capabilities.iter().any(|k| same(k, &c.key)))
        .map(|c| (c.id.clone(), c.hash.clone()))
        .collect();
    // "covered" by nothing that exists is not covered
    if matches!(status.as_str(), COVERED | PARTIAL) && caps.is_empty() {
        status = MISSING.into();
    }
    if matches!(status.as_str(), MISSING | OWN) {
        caps.clear();
    }
    let delta = match status.as_str() {
        PARTIAL | MISSING => clip(v.delta.trim(), 500),
        _ => String::new(),
    };
    let differs = matches!(status.as_str(), PARTIAL | MISSING);
    Some(Match {
        kind: if differs { kind_of(&v.kind) } else { "" }.into(),
        status,
        delta,
        how: "ai".into(),
        quote: match caps.is_empty() {
            true => String::new(),
            false => clip(v.quote.trim().trim_matches('"'), 300),
        },
        caps,
        hash: need.hash.clone(),
        at: String::new(),
    })
}

/// A need the AI said nothing about: the capabilities that may cover it, by the links in Jira or
/// else the most similar text (`like` or more). It is missing only where the product has nothing
/// the AI could have been asked about.
fn by_text(need: &Ability, near: &[(usize, f32, bool)], offers: &[Ability], like: f32) -> Match {
    let mut caps: Vec<usize> = near.iter().filter(|x| x.2).map(|x| x.0).collect();
    if caps.is_empty() {
        let best = near.iter().max_by(|a, b| a.1.total_cmp(&b.1));
        caps.extend(best.filter(|x| x.1 >= like).map(|x| x.0));
    }
    let caps = caps.into_iter().map(|i| &offers[i]);
    let (status, how) = match near.is_empty() {
        true => (MISSING, "none"),
        false => (CHECK, "similarity"),
    };
    Match {
        status: status.into(),
        caps: caps.map(|c| (c.id.clone(), c.hash.clone())).collect(),
        how: how.into(),
        hash: need.hash.clone(),
        ..Default::default()
    }
}

/// Groups of `n` things, each like the first of its group.
pub(crate) fn groups(n: usize, like: impl Fn(usize, usize) -> bool) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    for i in 0..n {
        match out.iter_mut().find(|g| like(g[0], i)) {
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

    fn verdict(v: &str, caps: &[&str], delta: &str) -> FitVerdict {
        FitVerdict {
            n: 1,
            verdict: v.into(),
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            quote: "card payment".into(),
            delta: delta.into(),
            kind: "Limit".into(),
        }
    }

    #[test]
    fn a_verdict_counts_only_with_capabilities_that_were_shown() {
        let need = ability("K-1", "Pay by card", "n");
        let offers = [
            ability("P-1", "Card payment", "a"),
            ability("P-2", "x", "b"),
        ];
        let near = [(0usize, 0.9f32, false)];
        let read = |v: &FitVerdict| read_verdict(v, &need, &near, &offers).unwrap();
        let m = read(&verdict("Covered", &["p-1", "P-2"], "nothing"));
        assert_eq!((m.status.as_str(), m.delta.as_str()), (COVERED, ""));
        assert_eq!(m.kind, "");
        assert_eq!(m.caps.keys().collect::<Vec<_>>(), ["P-1"]);
        assert_eq!(m.quote, "card payment");
        // of another number: it was not shown
        assert_eq!(read(&verdict("covered", &["P-2"], "")).status, MISSING);
        let m = read(&verdict(
            "partly covered",
            &["P-1"],
            "Contactless is missing.",
        ));
        assert_eq!(m.status, PARTIAL);
        assert_eq!(m.delta, "Contactless is missing.");
        assert_eq!(m.kind, "limit");
        assert!(read(&verdict("own", &["P-1"], "")).caps.is_empty());
        assert!(read_verdict(&verdict("maybe", &[], ""), &need, &near, &offers).is_none());
    }

    #[test]
    fn what_the_ai_says_nothing_about_is_to_be_checked() {
        let need = ability("K-1", "Pay by card", "n");
        let offers = [ability("P-1", "a", "a"), ability("P-2", "b", "b")];
        let near = [(1usize, 0.1f32, true), (0, 0.4, false)];
        // a link of the team says more than a similar text
        let m = by_text(&need, &near, &offers, 0.3);
        assert_eq!(m.standing(), CHECK);
        assert_eq!(m.caps.keys().collect::<Vec<_>>(), ["P-2"]);
        let m = by_text(&need, &[(0, 0.99, false)], &offers, 0.3);
        assert_eq!(m.standing(), CHECK, "the same words are no proof");
        assert_eq!(m.caps.keys().collect::<Vec<_>>(), ["P-1"]);
        let m = by_text(&need, &[(0, 0.2, false)], &offers, 0.3);
        assert_eq!((m.standing(), m.caps.len()), (CHECK, 0));
        assert_eq!(by_text(&need, &[], &offers, 0.3).standing(), MISSING);
        // results of earlier versions
        let old = Match {
            status: COVERED.into(),
            how: "similarity".into(),
            ..Default::default()
        };
        assert_eq!(old.standing(), CHECK);
    }

    #[test]
    fn only_what_changed_is_compared_again() {
        let r = Relation {
            from: "K".into(),
            to: "P".into(),
            kind: "uses".into(),
            ..Default::default()
        };
        let need = ability("K-1", "Pay by card", "n1");
        let cap = ability("P-1", "Card payment", "c1");
        let offers = HashMap::from([("P-1", &cap)]);
        let mut f = Fit::default();
        assert!(f.is_open(&r, &need, &offers), "never compared");
        let m = Match {
            status: COVERED.into(),
            caps: BTreeMap::from([("P-1".into(), "c1".into())]),
            hash: "n1".into(),
            how: "ai".into(),
            quote: "Card payment".into(),
            ..Default::default()
        };
        f.needs.insert("K-1".into(), m.clone());
        f.offered = BTreeSet::from(["P-1".to_string()]);
        assert!(!f.is_open(&r, &need, &offers));
        // the AI has not judged it, or not said what the delta is about
        let mut half = f.clone();
        let m2 = half.needs.get_mut("K-1").unwrap();
        m2.status = PARTIAL.into();
        assert!(half.is_open(&r, &need, &offers));
        half.needs.get_mut("K-1").unwrap().kind = "limit".into();
        assert!(!half.is_open(&r, &need, &offers));
        half.needs.get_mut("K-1").unwrap().how = "similarity".into();
        assert!(half.is_open(&r, &need, &offers));
        // nothing in the product shows it: asking the same again does not help
        half.needs.get_mut("K-1").unwrap().how = UNPROVEN.into();
        assert!(!half.is_open(&r, &need, &offers));
        // an earlier version did not ask what shows it
        let mut old = f.clone();
        old.needs.get_mut("K-1").unwrap().quote.clear();
        assert!(old.is_open(&r, &need, &offers));
        // the need, or what covers it, was changed
        assert!(f.is_open(&r, &ability("K-1", "Pay by card or phone", "n2"), &offers));
        let changed = ability("P-1", "Card payment up to 50", "c2");
        assert!(f.is_open(&r, &need, &HashMap::from([("P-1", &changed)])));
        // missing: a new capability can cover it
        f.needs.get_mut("K-1").unwrap().status = MISSING.into();
        let new = ability("P-2", "Contactless payment", "c3");
        assert!(!f.is_open(&r, &need, &offers));
        assert!(f.is_open(&r, &need, &HashMap::from([("P-1", &cap), ("P-2", &new)])));
        // what the user decided stays until the need changes
        let by_hand = Match {
            how: "manual".into(),
            status: MISSING.into(),
            ..m
        };
        f.needs.insert("K-1".into(), by_hand);
        assert!(!f.is_open(
            &r,
            &need,
            &HashMap::from([("P-1", &changed), ("P-2", &new)])
        ));
        assert!(f.is_open(&r, &ability("K-1", "Pay by phone", "n2"), &offers));
    }

    #[test]
    fn like_things_are_grouped_around_the_first() {
        let v = [1, 10, 2, 11, 30];
        let g = groups(v.len(), |a, b| i32::abs(v[a] - v[b]) < 3);
        assert_eq!(g, vec![vec![0, 2], vec![1, 3], vec![4]]);
    }
}
