//! What of the products does what a need asks for: the question to the AI, and what its answer
//! says about the need and each product.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ask::{Cap, Entry, Numbered, Question};
use super::compare::{Fit, Match};
use super::joint::Joint;
use super::near::{passages, Near};
use super::proof::{is_quoted, UNPROVEN};
use super::read::Ability;
use super::terms::{meanings, Terms};
use super::{kind_of, Item, Relation, CHECK, COVERED, ELSEWHERE, MISSING, OWN, PARTIAL};
use crate::ai::is_named;
use crate::analyzer::clip;
use crate::diagnostics::COMPARED;
use crate::progress::count;

pub const NEED_SYSTEM: &str = "You are a systems engineer. Projects build on products that exist \
already, and you find out what of a project's needs these products provide, and what the project has \
to build itself. You get numbered needs, each with capabilities of the products that may be about it. \
A capability that several needs have is described once, at the top; with the need it has only its \
key and the word above. Judge each need by the capabilities that are listed with it.
For each need answer, in this order:
- act: what has to be done there, in general words and without the names of the project's own field: \
  what is done, and to what kind of thing. \"Assign a courier to a parcel\" is: assign a person to a \
  record.
- alike: the one listed capability that comes closest to this act: its key, what it does in general \
  words, and whether that is the same act, a part of it, or another act. \"X-7 lists records: another \
  act\", \"X-8 changes records: the same act\".
- alike_is: the same in one word: same, part or other.
- by: the capabilities that do the same act or a real part of it, usually one and hardly ever more \
  than three; empty when even the closest one does another act. For each its key, and quote: the words \
  of its title or text that say so, copied exactly and not translated, at most 15 words.
- delta: what these capabilities leave open or do with another limit, format or condition, so that \
  the project has to add or change it: one short sentence that names the behaviour, limit or \
  condition. Empty when nothing is left open.
- kind: what the delta is about: limit (a number such as a capacity, range, time or accuracy), \
  interface (a protocol, format, device or connection to another system), data (its contents, \
  fields or units), environment (the platform, installation, power, climate or network it runs in), \
  function (anything else it does), or none without a delta.
- verdict: covered (the named capabilities do all of it as they are), partial (they do the act or a \
  real part of it, and the project adds or changes the rest), missing (even the closest one does \
  another act: the project has to build it from the ground up), or own (it is not about what a product does but about \
  something only this project has, such as its delivery, its installation site, its training or its \
  paperwork).
- product: for a missing need, the product it would belong to by its subject; else empty.
Judge by what is done, not by the words:
- Projects call things by the names of their own field, and products by general ones. A general \
  capability also does every special kind of it, whatever the project calls it: who can attach any \
  file to a record can attach an inspection report. That the product does not know the project's name \
  for a thing is no reason for missing. When the need asks for more than the general capability does, \
  such as an own symbol, a fixed colour, an attribute or a rule, that is the delta, and the verdict is \
  partial.
- The same word, screen, subject or device is not enough, and neither is something that the project \
  could use on the way: what is done has to be the same. \"Two people approve an invoice\" is missing \
  in a product that lists and exports invoices, and partial in one where one person approves them. To \
  warn of something, to calculate, check, approve or send it is another act than to show, draw, store \
  or export it.
- A delta is a detail of the act: a name, value, limit, format, rule or condition. When what is left \
  open is the act itself, such as the warning or the calculation, the verdict is missing.
- A limit that is as good as the need asks for, or better, covers it: 5 seconds cover \"at least \
  every 10 seconds\", 1000 users cover 200. A weaker limit is partial.
- When the need states a limit, format or condition that the text does not mention, the verdict is \
  partial, and the delta names it.
- A capability may have no more than a title: then the title says what it does. Do not assume what \
  neither says.
- [linked] means that the team linked the two: a hint, not a proof. Terms: what the project means \
  by its words.
Answer for every need, by its number, and always with all fields: act and alike also when the \
verdict is missing.";

pub const DOUBT_SYSTEM: &str = "You are a systems engineer who checks the result of a comparison. \
For each numbered need of a project, capabilities of products were named that are said to do it, \
completely or in part. Some of these results are wrong: the capability only shares a word, a \
subject, a screen or a device with the need, or is something that the project could use on the way. \
A capability that several needs have is described once, at the top; with the need it has only its \
key and the word above.
For each need answer, in this order:
- act: what has to be done there, in general words and without the names of the project's own field: \
  what is done, and to what kind of thing. \"Assign a courier to a parcel\" is: assign a person to a \
  record.
- alike: the one listed capability that comes closest to this act: its key, what it does in general \
  words, and whether that is the same act, a part of it, or another act. \"X-7 lists records: another \
  act\", \"X-8 changes records: the same act\".
- alike_is: the same in one word: same, part or other.
- by: those of the capabilities that do this act or a real part of it; none if there is no such one. \
  For each its key, and quote: the words of its title or text that say so, copied exactly and not \
  translated, at most 15 words.
- delta: what they leave open or do with another limit, format or condition: one short sentence \
  that names the behaviour, limit or condition. Empty when nothing is left open.
- kind: what the delta is about: limit, interface, data, environment or function; none without a \
  delta.
- verdict: covered (they do all of it as they are), partial (they do the act or a real part of it, \
  and the project adds or changes the rest) or missing (they do something else: the project has to \
  build the act itself).
- product: empty.
Ask what the product does according to its title and text, and whether that is what has to be done. A \
project calls things by the names of its own field: a general capability also does every special kind \
of it, and that the product does not know the project's name for a thing is no reason for missing. \
What the need asks for beyond the general capability is the delta. But what is done has to be the \
same: \"two people approve an invoice\" is missing in a product that lists and exports invoices, and \
partial in one where one person approves them. Terms: what the project means by its words. A limit \
that is as good or better covers the need. Do not assume what neither title nor text says. Answer \
for every need, by its number, and always with all fields.";

/// Another one when the prompts or the entries change, so that kept answers are not used again.
const VERSION: &str = "need-4";
/// See `Match::asked`. 3: all fields of an answer are asked for; 4: with the whole text.
pub(super) const ASKED: u32 = 4;
/// What was called missing before that, or compared without the end of a long text, is compared
/// again.
pub(super) const MISSING_SINCE: u32 = 3;
pub(super) const WHOLE_SINCE: u32 = 4;
/// Needs in one request; fewer when their texts are long.
pub const NEEDS_PER_CALL: usize = 20;
/// Characters of a capability's text that are shown with a need.
const PASSAGES: usize = 600;

/// What a need is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum How {
    /// All products that its project uses
    Uses,
    /// The product that was made in the project
    Makes,
    /// Another variant of the same product or project
    Variant,
}

impl How {
    pub const ALL: [How; 3] = [How::Uses, How::Makes, How::Variant];

    pub fn of(r: &Relation) -> Self {
        match r {
            r if r.is_variant() => How::Variant,
            r if r.makes() => How::Makes,
            _ => How::Uses,
        }
    }

    pub fn question(self) -> Question<'static> {
        Question {
            system: NEED_SYSTEM,
            version: VERSION,
            head: match self {
                How::Uses => "Needs of projects, with capabilities of the products they use.\n",
                How::Makes => {
                    "Needs that a project has implemented, with capabilities of the product that \
                     was made from it. The question is whether the product has the same.\n"
                }
                How::Variant => {
                    "Two variants of the same product or project each time: the need is what one of \
                     them does, the capabilities are what the other one does. The question is \
                     whether the other one does the same. covered: the same behaviour. partial: the \
                     same feature with other limits, conditions, data or operation; the delta says \
                     how the first one differs. own: only about the platform of the first one, such \
                     as its installer or the browsers it supports.\n"
                }
            },
            entry: "Need",
            most: NEEDS_PER_CALL,
            part: COMPARED,
        }
    }

    pub fn doubt(self) -> Question<'static> {
        Question {
            system: DOUBT_SYSTEM,
            part: crate::diagnostics::CHECKED,
            ..self.question()
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct NeedVerdict {
    /// The need's number
    n: u32,
    /// What has to be done, in general words. It comes first in an answer, whose fields are in the
    /// order of the alphabet, so that the capabilities are judged by it.
    #[serde(default)]
    act: String,
    /// The capability that comes closest, and what it does
    #[serde(default)]
    alike: String,
    /// Whether that is what has to be done
    #[serde(default)]
    #[schemars(extend("enum" = ["same", "part", "other"]))]
    alike_is: String,
    /// The capabilities that do it or a part of it
    #[serde(default)]
    by: Vec<Named>,
    #[serde(default)]
    delta: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["function", "limit", "interface", "data", "environment", "none"]))]
    kind: String,
    #[schemars(extend("enum" = ["covered", "partial", "missing", "own"]))]
    verdict: String,
    #[serde(default)]
    product: String,
}

impl NeedVerdict {
    /// "It does the same" and "nothing does it". A part of it can be there when what matters, such
    /// as the warning, is not.
    pub fn contradicts(&self) -> bool {
        let is = |t: &str, x: &str| t.trim().replace([' ', '-'], "_").eq_ignore_ascii_case(x);
        (is(&self.verdict, "missing") || is(&self.verdict, "not_covered"))
            && is(&self.alike_is, "same")
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
struct Named {
    key: String,
    /// The words of its text that say so
    #[serde(default)]
    quote: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct ProductMatches {
    items: Vec<NeedVerdict>,
}

impl Numbered for NeedVerdict {
    type All = ProductMatches;
    fn each(all: ProductMatches) -> Vec<Self> {
        all.items
    }
    fn number(&mut self) -> &mut u32 {
        &mut self.n
    }
    fn is_bare(&self) -> bool {
        let empty = |t: &str| t.trim().is_empty();
        let words = [&self.act, &self.alike, &self.delta];
        self.by.is_empty() && words.iter().all(|t| empty(t))
    }
}

/// What needs are compared with: one product, or variant.
pub(super) struct With<'a> {
    pub relation: &'a Relation,
    pub item: &'a Item,
    pub offers: &'a [Ability],
    pub old: Fit,
}

/// A need to ask about.
pub(super) struct Asked<'a> {
    pub need: &'a Ability,
    /// The capabilities it may be about, by their place in `Target::offers`
    pub near: Vec<Near>,
    /// The products it is compared with; the user has decided about the others
    pub with: Vec<usize>,
    /// Its text without standard sentences
    pub body: String,
    /// The terms it uses, see [`super::terms`]
    pub told: Vec<String>,
    /// It is open only for these, which are new, by their place in `Target::offers`
    pub only: Option<Vec<usize>>,
    /// It is compared also when the AI finds nothing likely by its title
    pub sure: bool,
    /// How many capabilities the AI named in the list of all of them; None: it was not asked
    pub named: Option<usize>,
}

/// The needs of an item, and all they are compared with.
pub(super) struct Target<'a> {
    pub how: How,
    pub from: &'a Item,
    pub needs: &'a [Ability],
    pub with: Vec<With<'a>>,
    /// What all of them offer, each with the place in `with`
    pub offers: Vec<(usize, &'a Ability)>,
    /// Their texts without standard sentences
    pub bodies: Vec<String>,
    pub asked: Vec<Asked<'a>>,
    pub terms: Terms,
    /// The AI did not answer which capabilities are likely, for some of the needs
    pub unsure: bool,
    /// The products are not used by the item itself, but by the products it uses
    pub through: bool,
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Target<'_> {
    /// Where the capabilities of a product start in `offers`.
    pub fn start(&self, with: usize) -> usize {
        self.with[..with].iter().map(|w| w.offers.len()).sum()
    }

    /// What a need says, with at most so many characters of its text, and the terms it uses.
    pub fn words_of(&self, a: &Asked, most: usize) -> String {
        let mut text = flat(&a.need.text);
        if !a.need.area.is_empty() {
            text.push_str(&format!(" (part: {})", a.need.area));
        }
        let body = clip(&flat(&a.body), most);
        if !body.is_empty() {
            text.push_str(" | ");
            text.push_str(&body);
        }
        if !a.told.is_empty() {
            text.push_str(&format!("\nTerms: {}", a.told.join("; ")));
        }
        text
    }

    pub fn name(&self, with: usize) -> String {
        let i = self.with[with].item;
        match i.name == i.id {
            true => i.id.clone(),
            false => format!("{} ({})", i.name, i.id),
        }
    }

    /// The question about a need; `shown`: only these of its candidates.
    pub fn entry(&self, a: &Asked, shown: Option<&[usize]>) -> Entry {
        let n = a.need;
        let mut text = self.words_of(a, usize::MAX);
        let several = a.with.len() > 1;
        if several {
            let names: Vec<String> = a.with.iter().map(|w| self.name(*w)).collect();
            text.push_str(&format!("\nProducts: {}", names.join(", ")));
        }
        text.push_str("\nCapabilities:");
        let lead = text.clone();
        let mut caps = Vec::new();
        // the second look is at few capabilities, and at all they say
        let most = if shown.is_some() {
            usize::MAX
        } else {
            PASSAGES
        };
        let about = format!("{} {} {}", n.text, a.body, meanings(&a.told));
        for x in &a.near {
            if shown.is_some_and(|s| !s.contains(&x.at)) {
                continue;
            }
            let (w, c) = self.offers[x.at];
            let product = &self.with[w].item;
            let of = |several: bool| match (several, c.area.is_empty()) {
                (true, true) => format!(" (of {})", product.name),
                (true, false) => format!(" (of {}, part: {})", product.name, c.area),
                (false, true) => String::new(),
                (false, false) => format!(" (part: {})", c.area),
            };
            let linked = if x.linked { " [linked]" } else { "" };
            let title = clip(&flat(&c.text), 200);
            let body = passages(&self.bodies[x.at], &about, most);
            let line = format!(
                "- {}: {title}{}{linked} | {}",
                c.key,
                of(several),
                flat(&body)
            );
            text.push_str(&format!("\n{line}"));
            caps.push(Cap {
                of: product.id.clone(),
                id: c.id.clone(),
                key: c.key.clone(),
                title: format!("{title}{}", of(true)),
                body: self.bodies[x.at].clone(),
                most,
                linked: x.linked,
                line,
            });
        }
        let to = match self.how {
            How::Uses => String::new(),
            _ => format!(">{}", self.with[0].relation.to),
        };
        let to = if self.through { ">^".into() } else { to };
        let again = if shown.is_some() { "doubt" } else { "fit" };
        Entry {
            project: self.from.project.clone(),
            name: format!("{again}:{}>{}{to}", self.from.id, n.id),
            key: n.key.clone(),
            text,
            lead,
            caps,
            ..Entry::default()
        }
    }

    /// The capability of `near` that an answer means: by its key or its title, or else the only one
    /// whose text has the quoted words.
    fn meant(&self, a: &Asked, b: &Named) -> Option<usize> {
        let of = |at: usize| self.offers[at].1;
        let shown = || a.near.iter().map(|x| x.at);
        let title = flat(&b.key).to_lowercase();
        let titled = |at: &usize| flat(&of(*at).text).to_lowercase() == title;
        shown()
            .find(|at| is_named(&of(*at).key, &b.key))
            .or_else(|| shown().find(titled))
            .or_else(|| {
                let mut saying = shown().filter(|at| is_quoted(&b.quote, of(*at)));
                saying.next().filter(|_| saying.next().is_none())
            })
    }

    /// What the AI says about a need, with capabilities it was shown. None: nothing usable.
    pub fn read(&self, a: &Asked, v: &NeedVerdict) -> Option<Finding> {
        let said = v.verdict.trim().to_lowercase().replace([' ', '-'], "_");
        let status = match said.as_str() {
            "covered" | "fully_covered" => COVERED,
            "partial" | "partly" | "partially" | "partially_covered" | "partly_covered" => PARTIAL,
            "missing" | "not_covered" => MISSING,
            "own" | "project_specific" | "project_own" => OWN,
            _ => return None,
        };
        let mut by: Vec<(usize, String)> = Vec::new();
        let meant: Vec<Option<usize>> = v.by.iter().map(|b| self.meant(a, b)).collect();
        for x in &a.near {
            let of = v.by.iter().zip(&meant).filter(|(_, m)| **m == Some(x.at));
            let mut quotes = of.map(|(b, _)| b);
            if let Some(first) = quotes.next() {
                let mut quote = first.quote.trim().trim_matches('"').to_string();
                quotes.for_each(|b| quote = format!("{quote} … {}", b.quote.trim()));
                by.push((x.at, clip(&quote, 300)));
            }
        }
        // provided by nothing that was shown is no result: neither that it is there nor that it is not
        if (status == COVERED || status == PARTIAL) && by.is_empty() {
            count(COMPARED, "Provided, but by no known capability", 1);
            return None;
        }
        // a person has to look
        if v.contradicts() {
            count(COMPARED, "Not provided, but a capability does it", 1);
            return None;
        }
        if status == MISSING && v.alike_is.trim().eq_ignore_ascii_case("part") {
            count(
                COMPARED,
                "Not provided, but a capability does a part of it",
                1,
            );
        }
        if status == MISSING || status == OWN {
            by.clear();
        }
        let differs = status == PARTIAL || status == MISSING;
        let product = v.product.trim();
        let named = |w: &&usize| {
            let i = self.with[**w].item;
            is_named(&i.name, product) || is_named(&i.id, product)
        };
        let product = match status == MISSING && !product.is_empty() {
            true => a.with.iter().find(named).copied(),
            false => None,
        };
        Some(Finding {
            status,
            by,
            delta: match differs {
                true => clip(v.delta.trim(), 500),
                false => String::new(),
            },
            kind: if differs { kind_of(&v.kind) } else { "" },
            product,
            how: "ai",
            alike: clip(&flat(&v.alike), 300),
            odd: v.alike_is.trim().eq_ignore_ascii_case("other"),
        })
    }

    /// Whether to look again at what the AI found: it contradicts itself, it quotes nothing of a capability it names, or
    /// none of them is even alike and nobody linked it.
    pub fn is_doubtful(&self, a: &Asked, f: &Finding) -> bool {
        let near = |at: usize| a.near.iter().find(|x| x.at == at);
        let alike = |x: &(usize, String)| near(x.0).is_some_and(|x| x.like || x.linked);
        let clear = f.by.iter().all(|b| self.quoted(b)) && f.by.iter().any(alike);
        !f.by.is_empty() && (f.odd || !clear)
    }

    fn quoted(&self, (at, quote): &(usize, String)) -> bool {
        is_quoted(quote, self.offers[*at].1)
    }

    /// The finding after the second look: what is still not quoted does not count.
    pub fn proven(&self, mut f: Finding) -> Finding {
        if f.by.iter().any(|b| self.quoted(b)) {
            f.by.retain(|b| self.quoted(b));
        } else if !f.by.is_empty() {
            f.how = UNPROVEN;
        }
        f
    }

    /// Of a need that says the same as a capability, word for word.
    pub fn same(&self, a: &Asked) -> Option<Finding> {
        let same = |x: &&Near| super::near::is_same(a.need, self.offers[x.at].1);
        let x = a.near.iter().find(same)?;
        Some(Finding {
            status: COVERED,
            by: vec![(x.at, clip(&self.offers[x.at].1.text, 300))],
            how: "same",
            ..Finding::default()
        })
    }

    /// Of a need the AI said nothing about: the capabilities that may cover it, by the links in
    /// Jira or else the most similar text. It is missing only where the products have nothing the
    /// AI could have been asked about.
    pub fn by_text(&self, a: &Asked) -> Finding {
        let mut by: Vec<usize> = a.near.iter().filter(|x| x.linked).map(|x| x.at).collect();
        if by.is_empty() {
            by.extend(a.near.iter().find(|x| x.like).map(|x| x.at));
        }
        let (status, how) = match a.near.is_empty() {
            true => (MISSING, "none"),
            false => (CHECK, "similarity"),
        };
        Finding {
            status,
            by: by.into_iter().map(|at| (at, String::new())).collect(),
            how,
            ..Finding::default()
        }
    }

    /// A finding as it is kept with each product, and what they do together where it takes several.
    pub fn records(&self, a: &Asked, f: &Finding) -> (Vec<(usize, Match)>, Option<Joint>) {
        let of = |w: usize| f.by.iter().filter(move |b| self.offers[b.0].0 == w);
        let mut doing: Vec<usize> = a.with.clone();
        doing.retain(|w| of(*w).next().is_some());
        let shared = f.how == "ai" && doing.len() > 1;
        let concerns = |w: usize| match (doing.is_empty(), f.product) {
            (false, _) => doing.contains(&w),
            (true, Some(p)) => p == w,
            (true, None) => true,
        };
        let record = |w: usize| {
            let mut m = Match {
                hash: a.need.hash.clone(),
                terms: a.told.clone(),
                how: f.how.into(),
                asked: if f.how == "ai" { ASKED } else { 0 },
                ..Match::default()
            };
            if !concerns(w) {
                m.status = ELSEWHERE.into();
                return (w, m);
            }
            m.status = if shared { PARTIAL } else { f.status }.into();
            m.delta = f.delta.clone();
            m.kind = f.kind.into();
            let mut quotes = Vec::new();
            for (at, quote) in of(w) {
                let c = self.offers[*at].1;
                m.caps.insert(c.id.clone(), c.hash.clone());
                quotes.extend(Some(quote.as_str()).filter(|q| !q.is_empty()));
            }
            if f.status == MISSING && f.how == "ai" {
                m.alike = f.alike.clone();
                let of = a.near.iter().map(|x| self.offers[x.at]);
                let mine = of.filter(|(at, _)| *at == w);
                m.seen = mine.map(|(_, c)| c.id.clone()).collect();
            }
            m.quote = clip(&quotes.join(" … "), 300);
            if shared {
                m.how = SHARED.into();
            }
            (w, m)
        };
        let joint = shared.then(|| Joint {
            status: f.status.into(),
            delta: f.delta.clone(),
            kind: f.kind.into(),
            how: "ai".into(),
            of: String::new(),
        });
        (a.with.iter().map(|w| record(*w)).collect(), joint)
    }
}

/// How a match is marked where it takes several products to do what a need asks for.
pub const SHARED: &str = "shared";

/// What is known about a need after the AI was asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Finding {
    pub status: &'static str,
    /// The capabilities that do it, by their place in `Target::offers`, with the words that say so
    pub by: Vec<(usize, String)>,
    pub delta: String,
    pub kind: &'static str,
    /// The product that a missing need belongs to
    pub product: Option<usize>,
    /// See `Match::how`
    pub how: &'static str,
    /// The capability that comes closest, in the AI's words
    pub alike: String,
    /// The AI matched a capability although it called the closest one something else
    pub odd: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ability(id: &str, text: &str, body: &str) -> Ability {
        Ability {
            id: id.into(),
            key: id.into(),
            text: text.into(),
            body: body.into(),
            hash: format!("h-{id}"),
            ..Default::default()
        }
    }

    fn item(id: &str, name: &str) -> Item {
        Item {
            id: id.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    fn uses(to: &str) -> Relation {
        Relation {
            from: "K".into(),
            to: to.into(),
            kind: "uses".into(),
            ..Default::default()
        }
    }

    /// A kiosk that uses a shop with a cart and a map, and a payment service.
    struct Kiosk {
        items: [Item; 3],
        relations: [Relation; 2],
        need: Ability,
        shop: [Ability; 2],
        pay: [Ability; 1],
    }

    impl Kiosk {
        fn new() -> Self {
            Kiosk {
                items: [
                    item("K", "Kiosk"),
                    item("S", "Web Shop"),
                    item("P", "Payment"),
                ],
                relations: [uses("S"), uses("P")],
                need: ability("K-1", "Pay for a cart", "Collect products and pay by card."),
                shop: [
                    ability("S-1", "Shopping cart", "Products are collected in a cart."),
                    ability("S-2", "Map of the shops", "Shops are shown on a map."),
                ],
                pay: [ability(
                    "P-1",
                    "Card payment",
                    "Customers pay by credit card.",
                )],
            }
        }

        fn target(&self) -> Target<'_> {
            let with = |i: usize, offers| With {
                relation: &self.relations[i],
                item: &self.items[i + 1],
                offers,
                old: Fit::default(),
            };
            let shop = self.shop.iter().map(|c| (0, c));
            Target {
                how: How::Uses,
                from: &self.items[0],
                needs: std::slice::from_ref(&self.need),
                with: vec![with(0, &self.shop), with(1, &self.pay)],
                offers: shop.chain(self.pay.iter().map(|c| (1, c))).collect(),
                bodies: (self.shop.iter().chain(&self.pay))
                    .map(|c| c.body.clone())
                    .collect(),
                asked: vec![],
                terms: Terms::default(),
                unsure: false,
                through: false,
            }
        }

        /// With all capabilities shown but the map alike, and the card payment linked.
        fn asked(&self) -> Asked<'_> {
            let near = |at: usize| Near {
                at,
                linked: at == 2,
                like: at == 0,
            };
            Asked {
                need: &self.need,
                near: vec![near(0), near(1), near(2)],
                with: vec![0, 1],
                body: self.need.body.clone(),
                told: vec![],
                only: None,
                sure: true,
                named: None,
            }
        }
    }

    fn says(v: serde_json::Value) -> NeedVerdict {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_question_shows_the_need_with_what_may_do_it() {
        let k = Kiosk::new();
        let (t, a) = (k.target(), k.asked());
        let e = t.entry(&a, None);
        assert_eq!(
            e.text,
            "Pay for a cart | Collect products and pay by card.\n\
             Products: Web Shop (S), Payment (P)\n\
             Capabilities:\n\
             - S-1: Shopping cart (of Web Shop) | Products are collected in a cart.\n\
             - S-2: Map of the shops (of Web Shop) | Shops are shown on a map.\n\
             - P-1: Card payment (of Payment) [linked] | Customers pay by credit card."
        );
        assert_eq!((e.key.as_str(), e.name.as_str()), ("K-1", "fit:K>K-1"));
        // the second look: only what was named
        let e = t.entry(&a, Some(&[1]));
        assert!(e.text.contains("S-2") && !e.text.contains("S-1"));
        assert_eq!(e.name, "doubt:K>K-1");
    }

    #[test]
    fn a_verdict_counts_only_with_capabilities_that_were_shown() {
        let k = Kiosk::new();
        let (t, mut a) = (k.target(), k.asked());
        let read = |a: &Asked, v| t.read(a, &says(v));
        let pay = json!([{"key": "p-1 (Card payment)", "quote": "\"pay by credit card\""}]);
        let f = json!({"n": 1, "verdict": "Covered", "by": pay, "delta": "nothing", "kind": "x"});
        let f = read(&a, f).unwrap();
        assert_eq!(f.status, COVERED);
        assert_eq!(f.by, [(2, "pay by credit card".to_string())]);
        assert_eq!((f.delta.as_str(), f.kind), ("", ""));
        let f = json!({"n": 1, "verdict": "partly covered", "by": pay,
            "delta": "Contactless is missing.", "kind": "Limit"});
        let f = read(&a, f).unwrap();
        assert_eq!((f.status, f.kind), (PARTIAL, "limit"));
        assert_eq!(f.delta, "Contactless is missing.");
        // named by its title, or only by its words
        for key in ["Card  payment", "the second one"] {
            let by = json!([{"key": key, "quote": "customers pay by credit card"}]);
            let f = read(&a, json!({"n": 1, "verdict": "covered", "by": by})).unwrap();
            assert_eq!((f.status, f.by[0].0), (COVERED, 2), "{key}");
        }
        // "it does the same" and "nothing does it" contradict each other
        let v = |alike: &str, verdict: &str| {
            json!({"n": 1, "alike": "P-1: pays", "alike_is": alike,
            "verdict": verdict, "by": pay})
        };
        assert!(read(&a, v("same", "missing")).is_none());
        assert_eq!(read(&a, v("Part", "missing")).unwrap().status, MISSING);
        let f = read(&a, v("other", "missing")).unwrap();
        assert_eq!((f.status, f.alike.as_str()), (MISSING, "P-1: pays"));
        for (alike, doubtful) in [("same", false), ("", false), ("other", true)] {
            let f = read(&a, v(alike, "partial")).unwrap();
            assert_eq!(t.is_doubtful(&a, &f), doubtful, "{alike}");
        }
        // in every form that a model may answer in
        let schema = crate::ai::json_schema_for::<ProductMatches>();
        for by in [
            json!([{"key": "P-1", "quote": "pay by credit card"}]),
            json!([{"capability": "P-1", "quote": "pay by credit card"}]),
            json!([{"key": "P-1: Card payment (part: Pay)", "quote": ""}]),
            json!(["P-1"]),
            json!("P-1"),
            json!({"key": "P-1", "quote": "pay by credit card"}),
        ] {
            let v = json!({"items": [{"act": "pay", "n": 1, "by": by, "delta": "",
                "kind": "none", "verdict": "covered", "product": ""}]});
            let got = crate::answer::read::<ProductMatches>(&v.to_string(), &schema);
            let f = got.ok().and_then(|r| t.read(&a, &r.value.items[0]));
            let f = f.unwrap_or_else(|| panic!("not understood: {by}"));
            assert_eq!((f.status, f.by[0].0), (COVERED, 2), "{by}");
        }
        // it was not shown, or nothing is named: that does not say that it is missing
        a.near.pop();
        assert!(read(&a, json!({"n": 1, "verdict": "covered", "by": pay})).is_none());
        assert!(read(&a, json!({"n": 1, "verdict": "partial"})).is_none());
        let own = json!({"n": 1, "verdict": "own", "by": [{"key": "S-1"}]});
        assert!(read(&a, own).unwrap().by.is_empty());
        assert!(read(&a, json!({"n": 1, "verdict": "maybe"})).is_none());
    }

    #[test]
    fn what_is_not_quoted_or_not_alike_is_looked_at_again() {
        let k = Kiosk::new();
        let (t, a) = (k.target(), k.asked());
        let f = |by: &[(usize, &str)]| Finding {
            status: COVERED,
            by: by.iter().map(|(at, q)| (*at, q.to_string())).collect(),
            how: "ai",
            ..Default::default()
        };
        let doubtful = |by| t.is_doubtful(&a, &f(by));
        assert!(!doubtful(&[(0, "products are collected in a cart")]));
        assert!(doubtful(&[(0, "")]), "nothing quoted");
        assert!(doubtful(&[(0, "pay with a phone")]), "not its words");
        assert!(doubtful(&[(1, "shops are shown on a map")]), "not alike");
        assert!(!doubtful(&[(2, "customers pay by credit card")]), "linked");
        assert!(!doubtful(&[]), "nothing is claimed");
        // what is quoted stays, and without any quote it is to be checked
        let f = t.proven(f(&[(0, "collected in a cart"), (1, "pay with a phone")]));
        assert_eq!((f.by.len(), f.how), (1, "ai"));
        let f = Finding {
            by: vec![(1, "pay with a phone".into())],
            ..f
        };
        assert_eq!(t.proven(f).how, UNPROVEN);
    }

    #[test]
    fn what_the_ai_says_nothing_about_is_to_be_checked() {
        let k = Kiosk::new();
        let (t, mut a) = (k.target(), k.asked());
        // a link of the team says more than a similar text
        let f = t.by_text(&a);
        assert_eq!((f.status, f.by[0].0, f.how), (CHECK, 2, "similarity"));
        a.near.pop();
        assert_eq!(t.by_text(&a).by[0].0, 0);
        a.near.remove(0);
        assert_eq!((t.by_text(&a).status, t.by_text(&a).by.len()), (CHECK, 0));
        a.near.clear();
        assert_eq!((t.by_text(&a).status, t.by_text(&a).how), (MISSING, "none"));
    }

    #[test]
    fn each_product_gets_its_part_of_a_finding() {
        let k = Kiosk::new();
        let (t, a) = (k.target(), k.asked());
        let states = |r: &[(usize, Match)]| -> Vec<(usize, String)> {
            r.iter().map(|(w, m)| (*w, m.status.clone())).collect()
        };
        let both = json!({"n": 1, "verdict": "covered", "by": [
            {"key": "S-1", "quote": "collected in a cart"},
            {"key": "P-1", "quote": "pay by credit card"}]});
        let f = t.read(&a, &says(both)).unwrap();
        let (r, joint) = t.records(&a, &f);
        assert_eq!(states(&r), [(0, PARTIAL.into()), (1, PARTIAL.into())]);
        assert_eq!(
            (r[0].1.how.as_str(), joint.unwrap().status.as_str()),
            (SHARED, COVERED)
        );
        assert_eq!(r[1].1.caps.keys().collect::<Vec<_>>(), ["P-1"]);
        assert_eq!(r[1].1.quote, "pay by credit card");
        // one does it: the other one is not concerned
        let one = json!({"n": 1, "verdict": "covered", "by": [{"key": "P-1", "quote": "pay"}]});
        let (r, joint) = t.records(&a, &t.read(&a, &says(one)).unwrap());
        assert_eq!(states(&r), [(0, ELSEWHERE.into()), (1, COVERED.into())]);
        assert!(joint.is_none());
        // missing: the product it belongs to, or all when that is not known
        let of = |product: &str| {
            let v = json!({"n": 1, "verdict": "missing", "product": product, "delta": "No NFC."});
            states(&t.records(&a, &t.read(&a, &says(v)).unwrap()).0)
        };
        assert_eq!(of("Payment"), [(0, ELSEWHERE.into()), (1, MISSING.into())]);
        // what it was compared with stays known
        let v = says(json!({"n": 1, "verdict": "missing", "delta": "No NFC."}));
        let (r, _) = t.records(&a, &t.read(&a, &v).unwrap());
        assert_eq!(
            (r[0].1.seen.len(), r[1].1.seen.as_slice()),
            (2, &["P-1".to_string()][..])
        );
        assert_eq!(r[0].1.asked, ASKED);
        assert_eq!(
            of("something else"),
            [(0, MISSING.into()), (1, MISSING.into())]
        );
    }

    #[test]
    fn the_same_text_needs_no_ai() {
        let mut k = Kiosk::new();
        assert!(k.target().same(&k.asked()).is_none());
        k.need = ability("K-1", "Card  payment", "Customers pay by credit card");
        let f = k.target().same(&k.asked()).unwrap();
        assert_eq!((f.status, f.by[0].0, f.how), (COVERED, 2, "same"));
    }
}
