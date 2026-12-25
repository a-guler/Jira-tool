//! Which capabilities a need may be about where the two use different words. A project calls things
//! by the names of its own field ("assembly area"), a product by general ones ("shape"), so texts
//! that are alike do not show it. The AI is given the titles of all that the products can do, and
//! says for many needs at once which of them are likely. These are then shown in full, and the
//! comparison decides ([`super::judge`]).
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ask::{Entry, Numbered, Question};
use super::judge::{Asked, How, Target};
use super::near;
use crate::analyzer::Analyzer;
use crate::diagnostics::LISTED;
use crate::limits::estimate_tokens;
use crate::progress::{count, Tracker};

pub const GLANCE_SYSTEM: &str = "You are a systems engineer. Projects build on products that exist \
already. You get a list of what these products can do, and numbered needs of projects. For each \
need, find the capabilities in the list that may provide it or a part of it. Afterwards somebody \
reads these capabilities in full and decides, so name every one that is likely, but none that is \
only about the same subject.
For each need answer, in this order:
- act: what has to be done there, in general words and without the names of the project's own \
  field: a short phrase with what is done, and to what kind of thing. \"Assign a courier to a \
  parcel\" is: assign a person to a record.
- by: the capabilities that may do this or a part of it, by their number in the list (C12), the \
  most likely one first, at most 5. Often there are two or three, as one enters a thing, another \
  one shows it and a third one changes it: name them all. A likely one that is left out is lost, \
  one too many is sorted out later. Empty when none does anything of the kind.
Projects call things by the names of their own field, and products by general ones. So compare what \
is done (enter, draw, show, calculate, send, store, warn) and to what kind of thing (an area, a \
line, a position, a value, a message, a list, a file), not the words. A general capability also \
does every special kind of it, whatever it is called. Terms: what the project means by its words. \
Products: only these are used there.
Answer for every need, by its number, and always with both fields.";

/// Another one when the prompt or the entries change, so that kept answers are not used again.
const VERSION: &str = "glance-2";
/// Needs in one request.
pub const GLANCES_PER_CALL: usize = 40;
/// Characters of a need's text, and of a capability's title.
const NEED: usize = 300;
const TITLE: usize = 160;
/// A title of fewer words says too little: the start of the text is added.
const SHORT: usize = 3;
const MORE: usize = 80;
/// Tokens of the list in one request. A longer one takes several, and each need is asked about
/// with each of them. The second one is for a model whose context window is not known.
const LIST: u64 = 40_000;
const LIST_UNKNOWN: u64 = 12_000;
/// Tokens of a list that is put together for the needs of several projects.
const LIST_OF_FEW: u64 = 6_000;
/// Fewer needs than this go into a request together with those of projects with other products.
const FEW: usize = 20;
/// Capabilities that are taken over per need, of each part of the list.
const NAMED: usize = 5;

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct Likely {
    /// The need's number
    n: u32,
    /// What has to be done, in general words. Said first, so that the capabilities are looked for
    /// by it: the fields of an answer come in the order of the alphabet.
    #[serde(default)]
    act: String,
    /// The capabilities, by their number in the list: C12
    #[serde(default)]
    by: Vec<String>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct LikelyCapabilities {
    items: Vec<Likely>,
}

impl Numbered for Likely {
    type All = LikelyCapabilities;
    fn each(all: LikelyCapabilities) -> Vec<Self> {
        all.items
    }
    fn number(&mut self) -> &mut u32 {
        &mut self.n
    }
    fn is_bare(&self) -> bool {
        self.act.trim().is_empty() && self.by.is_empty()
    }
}

/// What is on a list: capabilities by their place in what the product offers, by product.
type Shelf<'a> = BTreeMap<&'a str, BTreeSet<usize>>;

/// The needs that are asked about with the same list.
struct Group<'a> {
    shelf: Shelf<'a>,
    /// By target and place in `Target::asked`
    needs: Vec<(usize, usize)>,
}

/// A list as it goes into requests.
struct List<'a> {
    /// What each number stands for, from C1 on
    of: Vec<(&'a str, usize)>,
    /// Their titles, for an answer that names them by it
    titles: Vec<String>,
    texts: Vec<Arc<str>>,
}

/// What came of it.
#[derive(Default)]
pub(super) struct Glanced {
    /// Needs without an answer, and why
    pub failed: usize,
    pub why: Option<anyhow::Error>,
}

/// The number of a capability that it starts with: "C12", "12" or "[C12] Draw shapes". A number
/// further back belongs to its title.
fn number(said: &str) -> Option<usize> {
    let start = said.trim_start_matches(|c: char| !c.is_alphanumeric());
    let digits = start.trim_start_matches(['C', 'c']);
    let digits = digits.trim_start_matches([' ', '-', '#', '.']);
    let end = digits.find(|c: char| !c.is_ascii_digit());
    let (digits, rest) = digits.split_at(end.unwrap_or(digits.len()));
    let part_of_a_word = rest.starts_with(char::is_alphanumeric);
    digits.parse().ok().filter(|_| !part_of_a_word)
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn line(at: usize, title: &str, body: &str) -> String {
    let cut = |t: &str, most: usize| match t.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", t[..end].trim_end()),
        None => t.to_string(),
    };
    let title = cut(&flat(title), TITLE);
    let more = match title.split(' ').count() <= SHORT {
        true => cut(&flat(body), MORE),
        false => String::new(),
    };
    let dash = if more.is_empty() { "" } else { " – " };
    format!("C{at} {title}{dash}{more}\n")
}

impl<'a> List<'a> {
    /// `most`: tokens in one request.
    fn new(shelf: &Shelf<'a>, targets: &'a [Target<'a>], most: u64) -> Self {
        let mut list = List {
            of: vec![],
            titles: vec![],
            texts: vec![],
        };
        let (mut text, mut room) = (String::new(), most);
        for (id, places) in shelf {
            let of = |t: &'a Target| t.with.iter().position(|w| w.relation.to == *id);
            // one that asks about nothing has not got its texts ready
            let mut asking = targets.iter().filter(|t| !t.asked.is_empty());
            let Some((t, w)) = asking.find_map(|t| Some((t, of(t)?))) else {
                continue;
            };
            let (offers, start) = (t.with[w].offers, t.start(w));
            let mut order: Vec<usize> = places.iter().copied().collect();
            order.sort_by_key(|k| (offers[*k].area.is_empty(), &offers[*k].area));
            let mut part: Option<&str> = None;
            for k in order {
                let c = &offers[k];
                list.of.push((id, k));
                list.titles.push(flat(&c.text).to_lowercase());
                let line = line(list.of.len(), &c.text, &t.bodies[start + k]);
                let long = estimate_tokens(&line);
                if long > room && !text.is_empty() {
                    list.texts.push(std::mem::take(&mut text).into());
                    (part, room) = (None, most);
                }
                if part.is_none() {
                    text.push_str(&format!("\nCapabilities of {}:\n", t.name(w)));
                }
                if part != Some(&c.area) && !(part.is_none() && c.area.is_empty()) {
                    let name = if c.area.is_empty() { "other" } else { &c.area };
                    text.push_str(&format!("Part: {name}\n"));
                }
                part = Some(&c.area);
                room = room.saturating_sub(long);
                text.push_str(&line);
            }
        }
        if !text.is_empty() {
            list.texts.push(text.into());
        }
        list
    }

    /// The capability an answer names, by its title or its number.
    fn named(&self, said: &str) -> Option<&(&'a str, usize)> {
        let title = flat(said).to_lowercase();
        let by_title = self.titles.iter().position(|t| *t == title);
        self.of
            .get(by_title.or_else(|| number(said)?.checked_sub(1))?)
    }
}

/// The groups in which needs are asked about: those with the same products together, and where
/// there are only few of them, with others while their list stays short.
fn groups<'a>(targets: &'a [Target<'a>], most: u64) -> Vec<Group<'a>> {
    let mut all: Vec<Group> = Vec::new();
    for (t, target) in targets.iter().enumerate() {
        if target.how != How::Uses {
            continue;
        }
        for (i, a) in target.asked.iter().enumerate() {
            let shelf = target.shelf(a);
            let there: usize = shelf.values().map(BTreeSet::len).sum();
            // nothing that is not shown anyway
            if there == 0 || target.same(a).is_some() || (a.sure && there <= a.near.len()) {
                continue;
            }
            match all.iter_mut().find(|g| g.shelf == shelf) {
                Some(g) => g.needs.push((t, i)),
                None => all.push(Group {
                    shelf,
                    needs: vec![(t, i)],
                }),
            }
        }
    }
    let (few, mut out): (Vec<Group>, Vec<Group>) =
        all.into_iter().partition(|g| g.needs.len() < FEW);
    let size = |s: &Shelf| -> u64 {
        // a title has about 15 tokens
        s.values().map(|p| p.len() as u64 * 15).sum()
    };
    let mut shared: Vec<Group> = Vec::new();
    for g in few {
        let fits = |o: &&mut Group| {
            let mut both = o.shelf.clone();
            for (id, places) in &g.shelf {
                both.entry(id).or_default().extend(places);
            }
            o.needs.len() + g.needs.len() <= GLANCES_PER_CALL
                && size(&both) <= LIST_OF_FEW.min(most / 2)
        };
        match shared.iter_mut().find(fits) {
            Some(o) => {
                for (id, places) in g.shelf {
                    o.shelf.entry(id).or_default().extend(places);
                }
                o.needs.extend(g.needs);
            }
            None => shared.push(g),
        }
    }
    out.extend(shared);
    out
}

impl<'a> Target<'a> {
    /// What may be new to a need, of the products it is compared with.
    fn shelf(&'a self, a: &Asked) -> Shelf<'a> {
        let mut out = Shelf::new();
        for &w in &a.with {
            let (id, start) = (self.with[w].relation.to.as_str(), self.start(w));
            let all = 0..self.with[w].offers.len();
            let there = |k: &usize| match &a.only {
                Some(only) => only.contains(&(start + k)),
                None => true,
            };
            let places: BTreeSet<usize> = all.filter(there).collect();
            if !places.is_empty() {
                out.insert(id, places);
            }
        }
        out
    }

    /// The question about a need. `several`: the list has other products as well.
    fn glance(&self, a: &Asked, about: Arc<str>, part: usize, several: bool) -> Entry {
        let mut text = self.words_of(a, NEED);
        if several {
            let names: Vec<String> = a.with.iter().map(|w| self.name(*w)).collect();
            text.push_str(&format!("\nProducts: {}", names.join(", ")));
        }
        let through = if self.through { "^" } else { "" };
        Entry {
            project: self.from.project.clone(),
            name: format!("glance:{}>{through}{}:{part}", self.from.id, a.need.id),
            key: a.need.key.clone(),
            about,
            text,
            ..Entry::default()
        }
    }
}

impl Analyzer {
    /// Add to the candidates of each need what the AI finds likely by the titles of all that the
    /// products can do. A need that is open only for what is new, and has nothing likely there, is
    /// not compared.
    pub(super) async fn glance(&self, targets: &mut [Target<'_>], tracker: &Tracker) -> Glanced {
        let most = match self.s.ai_context_tokens {
            0 => LIST_UNKNOWN,
            n => LIST.min(n / 3),
        };
        let mut named: HashMap<(usize, usize), Vec<usize>> = HashMap::new();
        let mut silent: BTreeSet<(usize, usize)> = BTreeSet::new();
        let mut why = None;
        let mut unknown = 0;
        {
            let targets: &[Target] = targets;
            let mut entries: Vec<Entry> = Vec::new();
            let mut places: Vec<(usize, (usize, usize))> = Vec::new();
            let mut lists: Vec<List> = Vec::new();
            for g in groups(targets, most) {
                let list = List::new(&g.shelf, targets, most);
                for (part, about) in list.texts.iter().enumerate() {
                    for &(t, i) in &g.needs {
                        let a = &targets[t].asked[i];
                        let several = targets[t].shelf(a).len() < g.shelf.len();
                        entries.push(targets[t].glance(a, about.clone(), part, several));
                        places.push((lists.len(), (t, i)));
                    }
                }
                lists.push(list);
            }
            let question = Question {
                system: GLANCE_SYSTEM,
                version: VERSION,
                head: "What the products can do, and needs of projects.\n",
                entry: "Need",
                most: GLANCES_PER_CALL,
                part: crate::diagnostics::LISTED,
            };
            let said = self.ask_about::<Likely>(&question, &entries, tracker).await;
            for (k, (list, at)) in places.into_iter().enumerate() {
                let Some(v) = said.about.get(&k) else {
                    silent.insert(at);
                    continue;
                };
                let t = &targets[at.0];
                let all = named.entry(at).or_default();
                let is_unknown = |x: &&String| lists[list].named(x).is_none();
                unknown += v.by.iter().filter(is_unknown).count();
                let found = v.by.iter().filter_map(|x| lists[list].named(x));
                for (id, k) in found.take(NAMED) {
                    let with = t.asked[at.1].with.iter();
                    let mut with = with.filter(|w| t.with[**w].relation.to == *id);
                    let place = with.next().map(|w| t.start(*w) + k);
                    all.extend(place.filter(|p| !all.contains(p)));
                }
            }
            why = why.or(said.why);
        }
        let likely = named.values().filter(|n| !n.is_empty()).count();
        count(LISTED, "Requirements", named.len());
        count(LISTED, "With a likely capability", likely);
        if unknown > 0 {
            count(LISTED, "Named, but not in the list", unknown);
        }
        for (t, target) in targets.iter_mut().enumerate() {
            target.unsure = silent.iter().any(|x| x.0 == t);
            let mut i = 0;
            target.asked.retain_mut(|a| {
                a.named = named.get(&(t, i)).map(Vec::len);
                let named = named.get(&(t, i)).map_or(&[][..], Vec::as_slice);
                i += 1;
                if !named.is_empty() {
                    a.near = near::with_named(&a.near, named);
                }
                a.sure || !named.is_empty()
            });
        }
        Glanced {
            failed: silent.len(),
            why,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::compare::Fit;
    use super::super::judge::With;
    use super::super::read::Ability;
    use super::super::terms::Terms;
    use super::super::{Item, Relation};
    use super::*;

    fn ability(id: &str, area: &str, text: &str, body: &str) -> Ability {
        Ability {
            id: id.into(),
            key: id.into(),
            text: text.into(),
            body: body.into(),
            area: area.into(),
            ..Default::default()
        }
    }

    fn item(id: &str) -> Item {
        Item {
            id: id.into(),
            name: format!("The {id}"),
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

    struct Case {
        items: Vec<Item>,
        relations: Vec<Relation>,
        map: Vec<Ability>,
        chat: Vec<Ability>,
        needs: Vec<Ability>,
    }

    impl Case {
        fn new(needs: usize) -> Self {
            let n = |i| {
                ability(
                    &format!("K-{i}"),
                    "",
                    &format!("Need {i}"),
                    "What is needed.",
                )
            };
            Case {
                items: ["K", "MAP", "CHAT"].map(item).into(),
                relations: vec![uses("K", "MAP"), uses("K", "CHAT")],
                map: vec![
                    ability("M-1", "Drawing", "Draw all kinds of shapes", "On the map."),
                    ability("M-2", "", "Sign in", "With name and password."),
                    ability(
                        "M-3",
                        "Drawing",
                        "Edit the shapes of others",
                        "With a lock.",
                    ),
                ],
                chat: vec![ability("C-1", "", "Send a message to a group", "")],
                needs: (0..needs).map(n).collect(),
            }
        }

        /// All needs are open, with nothing alike; `with`: the relations that count.
        fn target(&self, with: &[usize]) -> Target<'_> {
            let of = |r: &Relation| if r.to == "MAP" { &self.map } else { &self.chat };
            let with: Vec<With> = (with.iter())
                .map(|r| &self.relations[*r])
                .map(|relation| With {
                    relation,
                    item: self.items.iter().find(|i| i.id == relation.to).unwrap(),
                    offers: of(relation),
                    old: Fit::default(),
                })
                .collect();
            let offers: Vec<(usize, &Ability)> = (with.iter().enumerate())
                .flat_map(|(w, x)| x.offers.iter().map(move |c| (w, c)))
                .collect();
            let asked = |need| Asked {
                need,
                near: vec![],
                with: (0..with.len()).collect(),
                body: need.body.clone(),
                told: vec![],
                only: None,
                sure: true,
                named: None,
            };
            Target {
                how: How::Uses,
                from: &self.items[0],
                needs: &self.needs,
                asked: self.needs.iter().map(asked).collect(),
                bodies: offers.iter().map(|(_, c)| c.body.clone()).collect(),
                offers,
                with,
                terms: Terms::default(),
                unsure: false,
                through: false,
            }
        }
    }

    #[test]
    fn the_list_has_all_titles_by_product_and_part() {
        let case = Case::new(1);
        let targets = [case.target(&[0, 1])];
        let all = groups(&targets, LIST);
        assert_eq!(all.len(), 1);
        let list = List::new(&all[0].shelf, &targets, LIST);
        let [text] = &list.texts[..] else {
            panic!("{:?}", list.texts)
        };
        assert_eq!(
            &**text,
            "\nCapabilities of The CHAT (CHAT):\n\
             C1 Send a message to a group\n\
             \nCapabilities of The MAP (MAP):\n\
             Part: Drawing\n\
             C2 Draw all kinds of shapes\n\
             C3 Edit the shapes of others\n\
             Part: other\n\
             C4 Sign in – With name and password.\n"
        );
        assert_eq!(list.of, [("CHAT", 0), ("MAP", 0), ("MAP", 2), ("MAP", 1)]);
        // one that is too long for a request is asked about in parts, with the same numbers
        let parts = List::new(&all[0].shelf, &targets, 12);
        assert_eq!(parts.of, list.of);
        assert!(parts.texts.len() > 1, "{:?}", parts.texts);
        let named = |t: &Arc<str>| t.starts_with("\nCapabilities of The ");
        assert!(parts.texts.iter().all(named), "{:?}", parts.texts);
        let lines = |l: &[Arc<str>]| -> Vec<String> {
            let all = l.iter().flat_map(|t| t.lines()).map(String::from);
            all.filter(|x| x.starts_with('C') && x[1..2].parse::<u32>().is_ok())
                .collect()
        };
        assert_eq!(lines(&parts.texts), lines(&list.texts));
    }

    #[test]
    fn few_needs_share_a_request_with_those_of_other_products() {
        let (few, many) = (Case::new(2), Case::new(FEW));
        let sizes = |t: &[Target]| -> Vec<(usize, usize)> {
            let of = groups(t, LIST);
            of.iter().map(|g| (g.shelf.len(), g.needs.len())).collect()
        };
        assert_eq!(sizes(&[few.target(&[0]), few.target(&[1])]), [(2, 4)]);
        assert_eq!(
            sizes(&[many.target(&[0]), few.target(&[1])]),
            [(1, FEW), (1, 2)]
        );
        assert_eq!(
            sizes(&[many.target(&[0]), few.target(&[0])]),
            [(1, FEW + 2)]
        );
        // together their list would be long
        let two = [few.target(&[0]), few.target(&[1])];
        assert_eq!(groups(&two, 100).len(), 2);
        // nothing is new for one of them, and all is shown anyway for the other
        let mut t = few.target(&[1]);
        t.asked[0].only = Some(vec![]);
        t.asked[1].near = vec![near::Near {
            at: 0,
            linked: false,
            like: true,
        }];
        assert_eq!(groups(&[t], LIST).len(), 0);
        // only what is new is on the list
        let mut t = few.target(&[0, 1]);
        t.asked[0].only = Some(vec![2]);
        t.asked.truncate(1);
        assert_eq!(
            t.shelf(&t.asked[0]),
            Shelf::from([("MAP", BTreeSet::from([2]))])
        );
    }

    #[test]
    fn a_project_without_open_needs_does_not_matter() {
        let (none, case) = (Case::new(0), Case::new(2));
        let mut done = none.target(&[0]);
        done.bodies.clear();
        let targets = [done, case.target(&[0])];
        let all = groups(&targets, LIST);
        let list = List::new(&all[0].shelf, &targets, LIST);
        assert_eq!(list.of.len(), 3);
    }

    #[test]
    fn numbers_are_read_in_any_form() {
        for said in ["C12", "12", "c12", " C12 Draw 3 shapes", "[C12]", "C-12"] {
            assert_eq!(number(said), Some(12), "{said}");
        }
        for said in [
            "Draw shapes",
            "",
            "Show MIL-STD-2525 symbols",
            "C4I link",
            "3D view",
        ] {
            assert_eq!(number(said), None, "{said}");
        }
    }

    #[test]
    fn a_capability_named_by_its_title_is_found() {
        let k = Case::new(1);
        let targets = [k.target(&[0])];
        let shelf = targets[0].shelf(&targets[0].asked[0]);
        let list = List::new(&shelf, &targets, LIST);
        let first = list.named("C1").copied();
        assert!(first.is_some());
        let title = &k.map[first.unwrap().1].text;
        assert_eq!(list.named(&title.to_uppercase()).copied(), first);
        assert_eq!(list.named("C99"), None);
        assert_eq!(list.named("Draw something else"), None);
    }
}
