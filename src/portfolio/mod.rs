//! Products and projects: who builds on what, what of a product a project uses, how much of the
//! project's needs that covers, and what differs.
//!
//! - **Items** are the followed Jira projects, or parts of one (some of its components), each a
//!   *product* or a *project*. **Relations** say that one uses another, or that a project makes a
//!   product. Both are kept in the app; Jira is not changed. (this file)
//!   A product is made in-house and used by projects and other products; a project is made for a
//!   customer. Variants of the same product or project (web, desktop) are a **family**. ([`family`])
//! - Each item is **read** from Jira: its stories (and the requirements of its specifications),
//!   their tests with the last results, and the NCRs and bugs about them. ([`read`])
//! - A relation is **compared**: every need of the one with the capabilities of the other, by the
//!   links in Jira, the similarity of the texts and the AI. What the user decides stays. ([`compare`])
//!   Where several products each cover a part of a need, the AI judges them together. ([`joint`])
//! - The **views** are made from what was read and compared, without asking Jira or the AI:
//!   needs and deltas, capabilities by project, impact, test scope. ([`views`], [`export`]) All about
//!   one need is in [`requirement`].
//! - When a product has a capability, and when a story is finished, is read from Jira or chosen by
//!   the user. ([`ready`])
//! - For what the products leave open, the AI drafts tests from the delta and the tests of the
//!   products. ([`delta_tests`])
//! - For the wider picture, the capabilities of a product are in **groups**: the components or
//!   epics of Jira, or groups found by the AI. ([`groups`])
//! - The figures of each day are kept, to tell what changed since last month ([`trend`]); how a
//!   project stands at a milestone can be frozen, to tell what changed since then. ([`baseline`])
//! - Projects among themselves: what several develop each for itself and which requests to a product
//!   contradict each other ([`requests`]), which one resembles another ([`alike`]), and how much
//!   testing is left in each ([`effort`]).
pub mod alike;
pub(crate) mod ask;
pub mod baseline;
pub mod compare;
pub mod delta_tests;
pub mod effort;
pub mod export;
pub mod family;
pub mod glance;
pub mod groups;
pub mod joint;
pub mod judge;
pub(crate) mod near;
mod picture;
pub mod proof;
pub mod read;
pub mod ready;
pub mod requests;
pub mod requirement;
pub mod scope;
pub mod steps;
pub mod terms;
pub mod trend;
pub mod views;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::{fingerprint, Analyzer};
use crate::store::Store;

const MAP_KEY: &str = "portfolio";
/// Limits of what is kept.
const MAX_ITEMS: usize = 300;
const MAX_RELATIONS: usize = 2000;
const MAX_NAME: usize = 100;

/// A product or a project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    /// The key of the Jira project, or for a part of one "KEY.abc123"
    pub id: String,
    /// Empty: the name of the Jira project
    pub name: String,
    /// "product" or "project"; empty: not said yet
    pub kind: String,
    /// The key of the Jira project
    pub project: String,
    /// Only the issues with one of these components; empty: all
    pub components: Vec<String>,
    /// What is compared: "stories" or "specs" (the requirements of its specifications); empty:
    /// the stories, or the specifications of a project without stories
    pub basis: String,
    /// Who a project is made for
    pub customer: String,
    /// The products or projects it is a variant with; empty: none
    pub family: String,
    /// When its stories count as finished and available; none: as for all
    pub available: Option<ready::Rule>,
}

impl Item {
    pub fn is_product(&self) -> bool {
        self.kind == "product"
    }
}

/// `from` uses the product `to`, or the project `from` makes the product `to`. The variants of a
/// family are related as well; these relations are not kept but follow from the items.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Relation {
    pub from: String,
    pub to: String,
    /// "uses" or "makes"; "variant": both are of one family; "through": `from` does not use `to`
    /// itself, but a product it uses does, see [`Map::through`]
    pub kind: String,
    /// The version of `to` that is used; empty: the current one
    pub version: String,
    /// The day since when (YYYY-MM-DD), where another version was used before: a test that passed
    /// before that day says nothing about this version
    pub since: String,
    /// Of "through": the items between the two, the one that `from` uses first
    #[serde(skip)]
    pub via: Vec<String>,
}

impl Relation {
    pub fn makes(&self) -> bool {
        self.kind == "makes"
    }
    pub fn is_variant(&self) -> bool {
        self.kind == "variant"
    }
    pub fn is_through(&self) -> bool {
        self.kind == "through"
    }
    /// What its comparison is kept by.
    pub(crate) fn id(&self) -> String {
        match self.kind.as_str() {
            "variant" => pair(&self.from, &format!("~{}", self.to)),
            "through" => pair(&self.from, &format!("^{}", self.to)),
            _ => pair(&self.from, &self.to),
        }
    }
}

/// The products and projects and their relations.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Map {
    pub items: Vec<Item>,
    pub relations: Vec<Relation>,
    /// Suggested relations that were turned down: "A>B"
    pub dismissed: Vec<String>,
    /// When a story counts as finished and available, where an item has no rule of its own
    pub available: ready::Rule,
}

pub(crate) fn pair(from: &str, to: &str) -> String {
    format!("{from}>{to}")
}

/// A followed Jira project: key and name.
pub type Followed = (String, String);

impl Map {
    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    /// The products that an item only uses through another one: what the products it uses are using
    /// themselves, and so on. Each by the shortest way there, in the version used at its end.
    pub fn through(&self) -> Vec<Relation> {
        let mut of: HashMap<&str, Vec<&Relation>> = HashMap::new();
        for r in &self.relations {
            of.entry(&r.from).or_default().push(r);
        }
        let used = |id: &str| of.get(id).into_iter().flatten().filter(|r| !r.makes());
        let mut out = Vec::new();
        for i in &self.items {
            let direct = of.get(i.id.as_str()).into_iter().flatten();
            let mut seen: HashSet<&str> = direct.map(|r| r.to.as_str()).collect();
            seen.insert(&i.id);
            let mut open: VecDeque<(&str, Vec<String>)> =
                used(&i.id).map(|r| (r.to.as_str(), vec![])).collect();
            while let Some((id, way)) = open.pop_front() {
                let way: Vec<String> = way.into_iter().chain([id.to_string()]).collect();
                for r in used(id) {
                    if seen.insert(&r.to) {
                        open.push_back((&r.to, way.clone()));
                        out.push(Relation {
                            from: i.id.clone(),
                            to: r.to.clone(),
                            kind: "through".into(),
                            version: r.version.clone(),
                            since: r.since.clone(),
                            via: way.clone(),
                        });
                    }
                }
            }
        }
        out
    }

    /// The map of the projects followed now: a project nothing was said about is an item as a
    /// whole, and one that is no longer followed is left out (it is there again when followed).
    pub fn of(&self, followed: &[Followed]) -> Map {
        let mut items = Vec::new();
        for (key, name) in followed {
            // a project whose name is not known (yet) goes by its key
            let name = if name.trim().is_empty() { key } else { name };
            let mine: Vec<&Item> = self.items.iter().filter(|i| &i.project == key).collect();
            if mine.is_empty() {
                items.push(Item {
                    id: key.clone(),
                    name: name.clone(),
                    project: key.clone(),
                    ..Default::default()
                });
            }
            items.extend(mine.into_iter().map(|i| Item {
                name: match i.name.is_empty() {
                    true => name.clone(),
                    false => i.name.clone(),
                },
                ..i.clone()
            }));
        }
        let there: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
        let mut relations = self.relations.clone();
        relations.retain(|r| there.contains(r.from.as_str()) && there.contains(r.to.as_str()));
        Map {
            relations,
            items,
            dismissed: self.dismissed.clone(),
            available: self.available.clone(),
        }
    }

    /// `new`, as it was edited, in place of what is kept for the followed projects.
    pub fn changed(&self, new: &Map, followed: &[Followed]) -> Result<Map> {
        let names: HashMap<&str, &str> = followed
            .iter()
            .map(|(k, n)| (k.as_str(), n.as_str()))
            .collect();
        let mut items: Vec<Item> = Vec::new();
        for i in &new.items {
            let project = i.project.trim().to_uppercase();
            let Some(jira_name) = names.get(project.as_str()) else {
                bail!("{project} is not one of the followed projects");
            };
            if !matches!(i.kind.as_str(), "" | "product" | "project") {
                bail!("an item is a product or a project");
            }
            if !matches!(i.basis.as_str(), "" | "stories" | "specs") {
                bail!("an item is compared by its stories or its specifications");
            }
            let mut components: Vec<String> = i
                .components
                .iter()
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect();
            components.sort();
            components.dedup();
            let name: String = i.name.trim().chars().take(MAX_NAME).collect();
            let whole = components.is_empty();
            if !whole && name.is_empty() {
                bail!("a part of a Jira project needs a name");
            }
            // a part keeps its id when it is renamed
            let id = match i.id.trim() {
                _ if whole => project.clone(),
                id if id.starts_with(&format!("{project}.")) => id.to_string(),
                _ => {
                    let what = format!("{name}{}", components.join("|"));
                    format!("{project}.{}", &fingerprint(&[&project, &what])[..6])
                }
            };
            let short = |t: &str| t.trim().chars().take(MAX_NAME).collect::<String>();
            let old = self.item(&id);
            if items.iter().any(|x| x.id == id) {
                bail!("{} is listed twice", if whole { &project } else { &name });
            }
            items.push(Item {
                id,
                name: match whole && (name == *jira_name || name == project) {
                    true => String::new(),
                    false => name,
                },
                kind: i.kind.clone(),
                project,
                components,
                basis: i.basis.clone(),
                customer: match i.is_product() {
                    true => String::new(),
                    false => short(&i.customer),
                },
                family: short(&i.family),
                // chosen on a page of its own, see `ready`
                available: old.and_then(|o| o.available.clone()),
            });
        }
        if items.len() > MAX_ITEMS {
            bail!("at most {MAX_ITEMS} products and projects");
        }
        // a new part is named by the id the page gave it
        let renamed: HashMap<&str, &str> = new
            .items
            .iter()
            .zip(&items)
            .map(|(old, new)| (old.id.as_str(), new.id.as_str()))
            .collect();
        let mut relations: Vec<Relation> = Vec::new();
        for r in &new.relations {
            let (Some(from), Some(to)) = (renamed.get(r.from.as_str()), renamed.get(r.to.as_str()))
            else {
                continue; // of an item that was taken out
            };
            if from == to {
                bail!("an item cannot use itself");
            }
            if !matches!(r.kind.as_str(), "uses" | "makes") {
                bail!("a relation is \"uses\" or \"makes\"");
            }
            if relations.iter().any(|x| x.from == *from && x.to == *to) {
                continue;
            }
            let version: String = match r.kind.as_str() {
                "uses" => r.version.trim().chars().take(MAX_NAME).collect(),
                _ => String::new(),
            };
            let old = (self.relations.iter()).find(|x| x.from == *from && x.to == *to);
            relations.push(Relation {
                since: since(old, &version, r.since.trim()),
                version,
                from: from.to_string(),
                to: to.to_string(),
                kind: r.kind.clone(),
                via: vec![],
            });
        }
        // what belongs to projects that are not followed now stays as it is
        let other = |project: &str| !names.contains_key(project);
        let theirs: Vec<Item> = self
            .items
            .iter()
            .filter(|i| other(&i.project))
            .cloned()
            .collect();
        let of_other = |id: &str| {
            theirs.iter().any(|i| i.id == id) || {
                let project = id.split('.').next().unwrap_or(id);
                other(project)
            }
        };
        relations.extend(
            self.relations
                .iter()
                .filter(|r| of_other(&r.from) || of_other(&r.to))
                .cloned(),
        );
        if relations.len() > MAX_RELATIONS {
            bail!("at most {MAX_RELATIONS} relations");
        }
        // an item with nothing said about it needs no entry
        items.retain(|i| {
            let said = [&i.name, &i.kind, &i.basis, &i.customer, &i.family];
            i.id != i.project || i.available.is_some() || said.iter().any(|t| !t.is_empty())
        });
        items.extend(theirs);
        let mut dismissed = new.dismissed.clone();
        dismissed.truncate(MAX_RELATIONS);
        Ok(Map {
            items,
            relations,
            dismissed,
            available: self.available.clone(),
        })
    }
}

pub fn saved_map(store: &Store) -> Result<Map> {
    Ok(store
        .get_setting(MAP_KEY)?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}
/// Since when the version of a relation is used: the day that was entered (`day`), or today when
/// the version is changed. `old`: the relation as it was.
fn since(old: Option<&Relation>, version: &str, day: &str) -> String {
    let before = old.filter(|o| !o.version.is_empty());
    let entered = crate::dates::day(day).is_some() && !old.is_some_and(|o| o.since == day);
    match before {
        _ if version.is_empty() => String::new(),
        Some(o) if o.version != version && !entered => crate::dates::today().to_string(),
        _ if crate::dates::day(day).is_some() => day.chars().take(10).collect(),
        _ => String::new(),
    }
}

pub fn save_map(store: &Store, new: &Map, followed: &[Followed]) -> Result<Map> {
    let mut out = Map::default();
    store.change_setting(MAP_KEY, |old| {
        let old: Map = old
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let kept = old.changed(new, followed)?;
        out = kept.of(followed);
        Ok(json!(kept))
    })?;
    Ok(out)
}

/// Turn down a suggested relation.
pub fn dismiss(store: &Store, from: &str, to: &str) -> Result<()> {
    store.change_setting(MAP_KEY, |old| {
        let mut m: Map = old
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let p = pair(from, to);
        if !m.dismissed.contains(&p) && m.dismissed.len() < MAX_RELATIONS {
            m.dismissed.push(p);
        }
        Ok(json!(m))
    })?;
    Ok(())
}

/// What was read of an item: "portfolio:side:<id>".
pub(crate) fn side_key(id: &str) -> String {
    format!("portfolio:side:{id}")
}
/// The groups of a product, where they are not those of Jira.
pub(crate) fn groups_key(id: &str) -> String {
    format!("portfolio:groups:{id}")
}
/// The comparison of a relation: "portfolio:fit:<from>><to>".
pub(crate) fn fit_key(r: &Relation) -> String {
    format!("portfolio:fit:{}", r.id())
}
/// Needs of several projects that ask a product for the same: "portfolio:asks:<id>"; stories
/// that several variants have but not the first one of their family: "portfolio:asks:~<family>"; or
/// the same needs of all projects that no product provides: "portfolio:asks:*".
pub(crate) fn asks_key(id: &str) -> String {
    format!("portfolio:asks:{id}")
}
/// What the products an item uses cover together.
pub(crate) fn joint_key(id: &str) -> String {
    format!("portfolio:joint:{id}")
}

/// Which requests of projects to a product contradict each other.
pub(crate) fn clash_key(id: &str) -> String {
    format!("portfolio:clashes:{id}")
}

/// Where a need stands. The order is the one between several products: the best counts.
pub const COVERED: &str = "covered";
/// Covered, but only from a later version than the one that is used
pub const LATER: &str = "later";
/// Covered by what is not finished in the product yet
pub const UNFINISHED: &str = "unfinished";
pub const PARTIAL: &str = "partial";
/// Only this project's: nothing a product would offer
pub const OWN: &str = "own";
pub const MISSING: &str = "missing";
/// A product may cover it: similar wording or a link says so, but the AI has not judged it
pub const CHECK: &str = "check";
/// Not compared yet
pub const OPEN: &str = "open";
/// It does not concern this product: another one does it, or is the one that should. Only between a
/// need and one product; none of the states a need as a whole has
pub const ELSEWHERE: &str = "elsewhere";
pub const STATES: [&str; 8] = [
    COVERED, LATER, UNFINISHED, PARTIAL, MISSING, CHECK, OWN, OPEN,
];

/// Whether a product does all of a need: now, in a later version or once it is finished.
pub(crate) fn is_whole(status: &str) -> bool {
    matches!(status, COVERED | LATER | UNFINISHED)
}

/// What a delta is about.
pub const KINDS: [&str; 5] = ["function", "limit", "interface", "data", "environment"];

/// The kind of a delta as the AI or a page names it; what is not known is about the function.
pub(crate) fn kind_of(word: &str) -> &'static str {
    let w = word.trim().to_lowercase();
    KINDS.iter().find(|k| **k == w).unwrap_or(&KINDS[0])
}

pub(crate) fn rank(status: &str) -> u8 {
    match status {
        COVERED => 7,
        LATER => 6,
        UNFINISHED => 5,
        PARTIAL => 4,
        CHECK => 3,
        OWN => 2,
        MISSING => 1,
        _ => 0,
    }
}

/// How often each state occurs, by name.
pub(crate) fn tally<'a>(states: impl Iterator<Item = &'a str>) -> Value {
    let mut n: BTreeMap<&str, usize> = STATES.iter().map(|s| (*s, 0)).collect();
    let mut total = 0;
    for s in states {
        *n.entry(s).or_default() += 1;
        total += 1;
    }
    // what only the project has and what was not judged says nothing about the product
    let asked = total - n[OWN] - n[OPEN] - n[CHECK];
    let pct = (asked > 0).then(|| (100.0 * n[COVERED] as f64 / asked as f64).round());
    let mut v = json!(n);
    v["total"] = json!(total);
    v["asked"] = json!(asked);
    v["pct"] = json!(pct);
    v
}

impl Analyzer {
    /// The products and projects of the followed Jira projects.
    pub fn portfolio_map(&self, followed: &[Followed]) -> Result<Map> {
        Ok(saved_map(&self.store)?.of(followed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn followed() -> Vec<Followed> {
        vec![
            ("SHOP".into(), "Web Shop".into()),
            ("KIOSK".into(), "Store Kiosk".into()),
        ]
    }

    fn item(id: &str, kind: &str) -> Item {
        Item {
            id: id.into(),
            project: id.split('.').next().unwrap().into(),
            kind: kind.into(),
            ..Default::default()
        }
    }

    fn uses(from: &str, to: &str) -> Relation {
        Relation {
            from: from.into(),
            to: to.into(),
            kind: "uses".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_new_version_is_used_since_today_or_the_day_that_was_entered() {
        let used = |version: &str, day: &str| Relation {
            version: version.into(),
            since: day.into(),
            ..uses("K", "S")
        };
        let today = crate::dates::today().to_string();
        let old = used("2.3", "");
        assert_eq!(since(Some(&old), "2.3", ""), "");
        assert_eq!(since(Some(&old), "2.4", ""), today);
        assert_eq!(since(Some(&old), "2.4", "2026-05-01"), "2026-05-01");
        assert_eq!(since(Some(&old), "2.4", "soon"), today);
        // the first version that is named says nothing about earlier ones
        assert_eq!(since(Some(&used("", "")), "2.4", ""), "");
        assert_eq!(since(None, "2.4", ""), "");
        // it stays until the next version, and can be corrected
        let old = used("2.4", "2026-05-01");
        assert_eq!(since(Some(&old), "2.4", "2026-05-01"), "2026-05-01");
        assert_eq!(since(Some(&old), "2.4", "2026-04-11"), "2026-04-11");
        assert_eq!(since(Some(&old), "2.5", "2026-05-01"), today);
        assert_eq!(since(Some(&old), "", "2026-05-01"), "");
    }

    #[test]
    fn what_is_used_through_others_is_found_once_and_never_the_item_itself() {
        let items = ["A", "B", "C", "D", "E"].map(|id| item(id, "product"));
        // A uses B, B uses C and D, D uses E; and in a circle C uses A
        let mut m = Map {
            items: items.into(),
            relations: [("A", "B"), ("B", "C"), ("B", "D"), ("D", "E"), ("C", "A")]
                .map(|(from, to)| uses(from, to))
                .into(),
            ..Default::default()
        };
        m.relations[3].version = "2.0".into();
        let of = |m: &Map, id: &str| -> Vec<(String, String)> {
            let all = m.through().into_iter().filter(|r| r.from == id);
            all.map(|r| (r.to, r.via.join(" "))).collect()
        };
        let found = |to: &str, via: &str| (to.to_string(), via.to_string());
        let all = [found("C", "B"), found("D", "B"), found("E", "B D")];
        assert_eq!(of(&m, "A"), all);
        assert_eq!(m.through()[2].version, "2.0");
        assert_eq!(m.through()[2].id(), "A>^E");
        assert_eq!(
            of(&m, "C"),
            [found("B", "A"), found("D", "A B"), found("E", "A B D")]
        );
        assert!(of(&m, "E").is_empty());
        // what it uses itself is no longer used through another one
        m.relations.push(uses("A", "D"));
        assert_eq!(of(&m, "A"), [found("C", "B"), found("E", "D")]);
    }

    #[test]
    fn a_followed_project_is_an_item_without_being_set_up() {
        let m = Map::default().of(&followed());
        assert_eq!(m.items.len(), 2);
        assert_eq!(
            (m.items[0].id.as_str(), m.items[0].name.as_str()),
            ("SHOP", "Web Shop")
        );
        assert_eq!(m.items[0].kind, "");
    }

    #[test]
    fn a_project_without_a_known_name_goes_by_its_key() {
        let shown = Map::default().of(&[("SHOP".into(), " ".into())]);
        assert_eq!(shown.items[0].name, "SHOP");
        // the key is no name of its own: once Jira tells the name, that one is shown
        let kept = Map::default().changed(&shown, &[("SHOP".into(), String::new())]);
        assert_eq!(kept.unwrap().of(&followed()).items[0].name, "Web Shop");
    }

    #[test]
    fn parts_of_a_jira_project_get_an_id_of_their_own_and_keep_it() {
        let part = Item {
            id: "new-1".into(),
            name: "Checkout".into(),
            kind: "product".into(),
            project: "SHOP".into(),
            components: vec!["Checkout".into(), " Cart ".into()],
            ..Default::default()
        };
        let m = Map {
            items: vec![part, item("KIOSK", "project")],
            relations: vec![uses("KIOSK", "new-1")],
            ..Default::default()
        };
        let kept = Map::default().changed(&m, &followed()).unwrap();
        let id = kept.items[0].id.clone();
        assert!(id.starts_with("SHOP."), "{id}");
        assert_eq!(kept.items[0].components, ["Cart", "Checkout"]);
        assert_eq!(kept.relations[0].to, id);
        // renamed: the same item, with what was compared of it
        let mut again = kept.of(&followed());
        assert_eq!(again.items.len(), 2, "the whole project is no item now");
        again.items[0].name = "Checkout module".into();
        let kept = kept.changed(&again, &followed()).unwrap();
        assert_eq!(kept.items[0].id, id);
        assert_eq!(kept.relations.len(), 1);
    }

    #[test]
    fn what_is_said_about_a_project_no_longer_followed_is_kept() {
        let m = Map {
            items: vec![item("SHOP", "product"), item("KIOSK", "project")],
            relations: vec![uses("KIOSK", "SHOP")],
            ..Default::default()
        };
        let kept = Map::default().changed(&m, &followed()).unwrap();
        let only_shop = &followed()[..1];
        let shown = kept.of(only_shop);
        assert_eq!((shown.items.len(), shown.relations.len()), (1, 0));
        let kept = kept.changed(&shown, only_shop).unwrap();
        let shown = kept.of(&followed());
        assert_eq!((shown.items.len(), shown.relations.len()), (2, 1));
        assert_eq!(shown.item("KIOSK").unwrap().kind, "project");
    }

    #[test]
    fn a_relation_goes_with_its_item_and_wrong_ones_are_refused() {
        let mut m = Map {
            items: vec![item("SHOP", "product")],
            relations: vec![uses("KIOSK", "SHOP")],
            ..Default::default()
        };
        let kept = Map::default().changed(&m, &followed()).unwrap();
        assert!(kept.relations.is_empty());
        m.relations = vec![uses("SHOP", "SHOP")];
        assert!(Map::default().changed(&m, &followed()).is_err());
        m.items[0].kind = "thing".into();
        assert!(Map::default().changed(&m, &followed()).is_err());
        m.items = vec![item("OTHER", "product")];
        assert!(Map::default().changed(&m, &followed()).is_err());
    }

    #[test]
    fn the_share_leaves_out_what_only_the_project_has() {
        let v = tally([COVERED, COVERED, PARTIAL, MISSING, OWN, OPEN].into_iter());
        assert_eq!(v["asked"], 4);
        assert_eq!(v["pct"], 50.0);
        assert_eq!(tally([OWN].into_iter())["pct"], Value::Null);
    }
}
