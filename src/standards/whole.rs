//! A standard as a whole: what it is for, whom it binds, and the tests that go across its clauses.
//! Tests of single clauses (`design`, `work`) miss what only shows when several clauses come
//! together: conformance, general rules that hold everywhere, the way of the data through the
//! product, and what a chapter describes without a word like "shall".
//!
//! | test | made from |
//! |---|---|
//! | completeness | the parts of the standard that apply |
//! | conformance levels | the levels of its requirements |
//! | values together | messages and records whose fields use several tables of codes |
//! | general rules, from creation to display | the general chapters (without the AI) |
//! | across clauses | aspects the AI finds in the outline and the general chapters |
//! | descriptions | chapters whose text has no rule (with the AI) |
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::design::{self, clip, line, say, step, Design, Designed};
use super::read::{Chapter, Content, Item, Kind, Part, Strength};
use super::tables::Role;
use super::work::{self, Plan};
use super::Way;
use crate::analyzer::fingerprint;
use crate::models::{Cases, SuggestedTest, TestStep};
use crate::signoff::Lang;
use crate::specplan::DesignedStep;
use crate::store::Store;

/// The start of the keys of these tests.
pub const ALL: &str = "all|";

/// The tests made by fixed rules, and what they show.
pub const FIXED: [(&str, &str); 5] = [
    ("scope", "Every part that applies is implemented"),
    ("levels", "Conformance level"),
    ("general", "General rules"),
    ("throughout", "From creation to display"),
    ("together", "Values of several tables together"),
];

/// How much of the general chapters the AI gets, and of one clause.
const TEXTS: usize = 24_000;
const TEXT: usize = 1_600;
/// Clauses of one aspect, and how much of each.
const CLAUSES: usize = 10;
const CLAUSE: usize = 1_000;
/// Groups of descriptions that get a request.
const GROUPS: usize = 24;
/// Aspects of one answer.
const ASPECTS: usize = 14;

pub const OVERVIEW_SYSTEM: &str = "You are a senior test engineer. A product has to follow a \
standard. The tests of its single clauses are designed separately. Your task is the standard as a \
whole: what it is for, and which general aspects the tests of single clauses would miss. You get \
its outline (H1, H2 …; * marks the parts that apply to the product) and its general texts (T1, T2 \
…).
- purpose: what the standard wants to achieve and for whom, 1-3 sentences.
- applies_to: which products, roles or data have to conform to it, 1-2 sentences.
- conformance: how conformance is defined, for example levels, classes, profiles, or what a product \
  has to declare. Empty if the standard says nothing about it.
- principles: up to 8 rules that hold everywhere in the standard, each as one short sentence, for \
  example an order of precedence, defaults, units, notation, or what is done with values that are \
  missing, optional or not known. Usually they are in the general chapters.
- aspects: 4 to 12 things that a product which follows the standard has to show as a whole and that \
  need several clauses together. Consider: general rules that hold in all parts of the product; the \
  complete way of an item, message or document through the product; the exchange with another \
  product that follows the standard; the same thing being named, coded and shown in the same way \
  everywhere; errors, unknown values, later additions and extensions; other editions and the \
  standards it refers to; conformance as a whole; security, safety, performance, accessibility and \
  documentation, where the standard speaks about them.
  title: what is to be shown, specific to this standard (max 90 characters). kind: general rules, \
  end-to-end, interoperability, consistency, errors, compatibility, conformance, security, safety, \
  performance, usability or documentation. why: what tests of \
  single clauses would miss, one sentence. parts: the marks of the 1 to 8 parts and texts it rests \
  on.
Only what this standard is about: nothing it does not say. Fewer aspects are better than general \
ones that would fit every standard.";

pub const ASPECTS_SYSTEM: &str = "You are a senior test engineer. A product has to follow a \
standard. The rules of its single clauses have their own tests. For every aspect of the standard \
you are given, design the tests that show whether the product follows the standard as a whole in \
this respect:
- 1 to 4 tests for each aspect. A test connects several of its clauses in one realistic course of \
  use, or checks one general rule in different parts of the product. It does not repeat the check \
  of a single clause.
- A clause can also only describe how something is, without a word like \"shall\". What a product \
  that follows the standard must then show or do is tested as well. Explanations, history, reasons \
  and examples get no tests: an aspect may have none.
- clauses: the marks of the clauses the test checks (C1, C2 …).
- Choose a technique: equivalence partitioning, boundary value analysis, decision table \
  (combinations of conditions), state transition, use case or error guessing. At least one test of \
  an aspect about errors or limits is of the type negative.
- title: what is checked, specific (max 120 characters), without the numbers of the clauses.
- preconditions: the state and data needed before step 1. steps: 2-12 concrete steps, each with one \
  action, its data (exact values where the standard gives them) and an expected result a tester can \
  observe. The expected result is what the clauses say, never something the standard does not say.
- When the same steps are carried out with several values or in several parts of the product, write \
  one test with a table: case_columns: the names of its columns, the last one is the expected \
  result. cases: one line for each case, the cells separated by \" | \". Else leave both empty.
- questions: what the standard leaves open and the test needs to know, as short questions to the \
  team. Do not invent an answer. Usually none.
Use the words of the standard for its terms.";

// ------------------------------------------------------------------ what is kept

/// What a standard is about, for one project.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Overview {
    pub purpose: String,
    pub applies_to: String,
    /// How conformance is defined ("": the standard does not say)
    pub conformance: String,
    /// Rules that hold everywhere in it
    pub principles: Vec<String>,
    pub aspects: Vec<Aspect>,
    /// What applied when it was made
    pub of: String,
}

/// Something that needs several clauses together.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Aspect {
    pub id: String,
    /// One of [`KINDS`], or [`DESCRIBED`]
    pub kind: String,
    pub title: String,
    pub why: String,
    /// The clauses it rests on
    pub items: Vec<u32>,
    /// The AI was asked for its tests (it may have none)
    pub asked: bool,
}

/// A chapter that describes something without a rule.
pub const DESCRIBED: &str = "described";
const KINDS: [&str; 12] = [
    "general rules",
    "end-to-end",
    "interoperability",
    "consistency",
    "errors",
    "compatibility",
    "conformance",
    "security",
    "safety",
    "performance",
    "usability",
    "documentation",
];

// ------------------------------------------------------------------ the answers of the AI

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct StandardOverview {
    pub purpose: String,
    #[serde(default)]
    pub applies_to: String,
    #[serde(default)]
    pub conformance: String,
    #[serde(default)]
    pub principles: Vec<String>,
    pub aspects: Vec<FoundAspect>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct FoundAspect {
    pub title: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["general rules", "end-to-end", "interoperability", "consistency", "errors", "compatibility", "conformance", "security", "safety", "performance", "usability", "documentation"]))]
    pub kind: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub parts: Vec<String>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct AspectDesign {
    pub aspects: Vec<AspectTests>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct AspectTests {
    pub aspect: String,
    #[serde(default)]
    pub tests: Vec<AspectTest>,
    #[serde(default)]
    pub questions: Vec<String>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct AspectTest {
    pub title: String,
    #[serde(default)]
    pub clauses: Vec<String>,
    #[serde(default)]
    #[schemars(extend("enum" = ["equivalence partitioning", "boundary value analysis", "decision table", "state transition", "use case", "error guessing"]))]
    pub technique: String,
    #[serde(default, rename = "type")]
    #[schemars(extend("enum" = ["functional", "negative", "edge", "security", "performance", "regression"]))]
    pub test_type: String,
    #[serde(default)]
    pub preconditions: String,
    pub steps: Vec<DesignedStep>,
    #[serde(default)]
    pub case_columns: Vec<String>,
    #[serde(default)]
    pub cases: Vec<String>,
}

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($re).expect("a valid pattern"));
    };
}
pattern!(
    ABOUT,
    r"(?i)\b(?:scope|purpose|objectives?|aims?|applicability|field of application|conformance|conformity|compliance|kapsam|amaç|uygunluk|uygulama alanı)\b"
);
pattern!(
    GENERAL,
    r"(?i)^(?:general|common|genel|ortak)$|\b(?:general|common|basic|overall|global|cross-cutting|genel|ortak|temel)\s+(?:\w+\s+){0,2}(?:requirements?|rules?|provisions?|principles?|criteria|conventions?|practices?|aspects?|considerations?|conditions?|behaviou?r|gereksinim\w*|kural\w*|ilke\w*|hüküm\w*|koşul\w*|esas\w*)\b|\bprinciples$|\bilkeler\w*$"
);
// says nothing about what a product does
pattern!(
    AROUND,
    r"(?i)\b(?:references?|bibliography|copyright|notices?|status|acknowledge?ments?|contributors?|authors?|editors?|chairs?|citation|ipr|patents?|iana|namespaces?|revision|history|kaynaklar|kaynakça|teşekkür\w*)\b"
);
pattern!(
    OPENING,
    r"(?i)^(?:introduction|overview|background|concepts?|architecture|giriş|genel bakış|kavramlar|mimari)\b"
);

/// Whether a chapter holds for all others. "5.3 General" only begins chapter 5.
fn is_general(c: &Chapter) -> bool {
    let several = c.title.split_whitespace().count() > 1;
    let high = match c.number.matches('.').count() {
        0 => c.level < 3,
        1 => several,
        _ => false,
    };
    !c.annex && high && GENERAL.is_match(&c.title)
}

/// The words of a text that say what it is about.
fn words(t: &str) -> BTreeSet<String> {
    const COMMON: [&str; 14] = [
        "that", "with", "this", "from", "which", "into", "when", "their", "between", "standard",
        "product", "test", "clause", "için",
    ];
    super::plain(t)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 3 && !COMMON.contains(w))
        // singular and plural, and the endings of Turkish words
        .map(|w| w.chars().take(6).collect())
        .collect()
}

/// The chapters with their ancestors at each level: chapter → the ones it is in, itself last.
fn lines_of(chapters: &[Chapter]) -> HashMap<&str, Vec<&Chapter>> {
    let mut at: Vec<&Chapter> = vec![];
    let mut out = HashMap::new();
    for c in chapters {
        at.retain(|x| x.level < c.level);
        at.push(c);
        out.insert(c.id.as_str(), at.clone());
    }
    out
}

/// The level the parts of a document are at: one heading above all others is its title.
fn first_level(chapters: &[Chapter]) -> u8 {
    let of = |n: u8| {
        let its = chapters.iter().filter(|c| c.part == Part::Main);
        its.filter(|c| c.level == n).count()
    };
    (1..=3).find(|n| of(*n) > 1).unwrap_or(1)
}

/// The part of a level a chapter belongs to.
fn part_at<'a>(line: Option<&Vec<&'a Chapter>>, level: u8) -> Option<&'a Chapter> {
    let line = line?;
    let at = line.iter().rev().find(|c| c.level <= level);
    at.or(line.first()).copied()
}

fn named(c: &Chapter) -> String {
    format!("{} {}", c.number, c.title).trim().to_string()
}

/// "4.1–4.6", or the numbers of a few clauses.
fn span(plan: &Plan, items: &[&Item]) -> String {
    let mut all: Vec<String> = items.iter().map(|i| plan.std.number_of(i)).collect();
    all.dedup();
    match all.len() {
        0..=3 => all.join(", "),
        n => format!("{} – {} ({n})", all[0], all[n - 1]),
    }
}

/// What the overview was made for: another scope or edition may have other aspects.
pub fn scope_of(plan: &Plan) -> String {
    let ids: Vec<&str> = plan.used.chapters.iter().map(String::as_str).collect();
    let ways = serde_json::to_string(&plan.used.ways).unwrap_or_default();
    fingerprint(&[&plan.std.hash, &ways, &ids.join("\u{1f}")])[..12].to_string()
}

// ------------------------------------------------------------------ what the AI is told

/// The outline and the general texts as the AI gets them, with what each mark stands for.
pub struct Told {
    pub text: String,
    /// The general texts alone: clause, page, text
    pub texts: Vec<(String, u32, String)>,
    pub marks: HashMap<String, Vec<u32>>,
}

/// None: nothing of the standard that says anything about it may be sent.
pub fn told(plan: &Plan) -> Option<Told> {
    let std = &plan.std;
    let open: Vec<&Chapter> = std
        .chapters
        .iter()
        .filter(|c| std.may_send(&c.id))
        .collect();
    if open.is_empty() {
        return None;
    }
    let up = lines_of(&std.chapters);
    let mut inside: HashMap<&str, Vec<&Item>> = HashMap::new();
    for i in &plan.all {
        for c in up.get(i.chapter.as_str()).into_iter().flatten() {
            inside.entry(c.id.as_str()).or_default().push(i);
        }
    }
    let mut marks: HashMap<String, Vec<u32>> = HashMap::new();
    // as deep as it stays readable
    let named_ones = |level: u8| {
        let its = open
            .iter()
            .filter(|c| c.level <= level && !c.title.is_empty());
        its.copied().collect::<Vec<_>>()
    };
    let deep = (1..=3).rev().map(named_ones).find(|c| c.len() <= 150);
    let mut outline = deep.unwrap_or_else(|| named_ones(1));
    outline.truncate(200);
    let mut text = String::from("OUTLINE");
    for (n, c) in outline.iter().enumerate() {
        let its = inside.get(c.id.as_str()).map_or(&[][..], Vec::as_slice);
        let must = its
            .iter()
            .flat_map(|i| &i.rules)
            .filter(|r| r.strength == Strength::Must)
            .count();
        let applies = its
            .iter()
            .any(|i| plan.used.has(i) && i.content != Content::Info);
        text.push_str(&format!(
            "\n{}H{} {}{}{}",
            "  ".repeat(c.level.saturating_sub(1) as usize),
            n + 1,
            named(c),
            if applies { " *" } else { "" },
            match must {
                0 => String::new(),
                n => format!(" ({n} mandatory)"),
            }
        ));
        marks.insert(format!("H{}", n + 1), its.iter().map(|i| i.id).collect());
    }
    // the texts that say most about the whole
    let first = first_level(&std.chapters);
    let rank = |i: &Item| -> Option<u8> {
        let its = up.get(i.chapter.as_str())?;
        let own = its.last()?;
        let words = matches!(own.part, Part::Definitions | Part::Abbreviations);
        let around = AROUND.is_match(&own.title) || AROUND.is_match(&i.title);
        if words || around || its.iter().any(|c| c.annex) {
            return None;
        }
        // "Identify Input Purpose" deep inside is no purpose of the standard
        let near = its.iter().filter(|c| c.level < first + 2);
        if near.clone().any(|c| ABOUT.is_match(&c.title)) {
            Some(0)
        } else if its.iter().any(|c| is_general(c)) {
            Some(1)
        } else if own.level < first + 2 && OPENING.is_match(&own.title) {
            Some(2)
        } else {
            None
        }
    };
    let mut found: Vec<(u8, usize)> = vec![];
    let mut begun: HashSet<&str> = HashSet::new();
    for (n, i) in plan.all.iter().enumerate() {
        let words = i.kind == Kind::Clause && i.text.len() >= 40 && std.may_send(&i.chapter);
        if !words {
            continue;
        }
        // how a chapter that applies begins
        let top = part_at(up.get(i.chapter.as_str()), first);
        let begins = top.is_some_and(|c| {
            c.part == Part::Main && !AROUND.is_match(&c.title) && begun.insert(&c.id)
        });
        if let Some(r) = rank(i).or_else(|| begins.then_some(3)) {
            found.push((r, n));
        }
    }
    found.sort();
    let mut left = TEXTS;
    let mut chosen: Vec<usize> = vec![];
    for (_, n) in found {
        let len = plan.all[n].text.len().min(TEXT);
        if len <= left {
            left -= len;
            chosen.push(n);
        }
    }
    chosen.sort();
    if chosen.is_empty() && marks.values().all(Vec::is_empty) {
        return None;
    }
    let mut texts = vec![];
    text.push_str("\n\nGENERAL TEXTS");
    for (n, i) in chosen.iter().map(|n| &plan.all[*n]).enumerate() {
        let said = clip(&i.text, TEXT);
        let at = format!("{} {}", std.number_of(i), i.title)
            .trim()
            .to_string();
        text.push_str(&format!("\n=== T{}: {at}\n{said}", n + 1));
        marks.insert(format!("T{}", n + 1), vec![i.id]);
        texts.push((at, i.page, said));
    }
    Some(Told { text, texts, marks })
}

/// The clauses an aspect rests on: those that were named, else those of the named chapters that
/// have most to do with it.
fn clauses_of(plan: &Plan, a: &FoundAspect, marks: &HashMap<String, Vec<u32>>) -> Vec<u32> {
    let about = words(&format!("{} {}", a.title, a.why));
    let mut points: BTreeMap<u32, usize> = BTreeMap::new();
    for m in a.parts.iter().flat_map(|p| p.split([',', ' ', ';'])) {
        let m = m
            .trim()
            .trim_matches(['[', ']', '(', ')', '.', ':'])
            .to_uppercase();
        for i in marks.get(&m).into_iter().flatten() {
            let p = points.entry(*i).or_default();
            *p = (*p).max(if m.starts_with('T') { 6 } else { 1 });
        }
    }
    let anywhere = points.is_empty();
    let mut scored: Vec<(usize, u32)> = vec![];
    for i in &plan.all {
        let from = points.get(&i.id).copied().unwrap_or(0);
        let says = i.text.len() >= 40 || i.table.is_some();
        if i.kind == Kind::Definition || !says || !plan.std.may_send(&i.chapter) {
            continue;
        }
        if from == 0 && !(anywhere && plan.used.has(i)) {
            continue;
        }
        // of a chapter that does not apply only what is about the whole
        if from < 6 && !plan.used.has(i) {
            continue;
        }
        let own = words(&format!("{} {}", i.title, clip(&i.text, 600)));
        let shared = own.intersection(&about).count();
        if anywhere && shared < 2 {
            continue;
        }
        let binding = match i.rules.iter().map(|r| r.strength).max() {
            Some(Strength::Must) => 2,
            Some(_) => 1,
            None => 0,
        };
        scored.push((from + binding + 2 * shared.min(4), i.id));
    }
    scored.sort_by_key(|(p, i)| (std::cmp::Reverse(*p), *i));
    let mut its: Vec<u32> = scored.into_iter().take(CLAUSES).map(|x| x.1).collect();
    its.sort();
    its
}

/// The overview from the answer. Aspects that have tests already stay.
pub fn overview(plan: &Plan, r: StandardOverview, marks: &HashMap<String, Vec<u32>>) -> Overview {
    let tidy = |t: &str, most: usize| clip(&line(t), most);
    let mut aspects: Vec<Aspect> = kept(plan);
    let mut titles: HashSet<String> = aspects.iter().map(|a| super::plain(&a.title)).collect();
    for a in r.aspects.into_iter().take(ASPECTS) {
        let title = tidy(&a.title, 120);
        let items = clauses_of(plan, &a, marks);
        if title.is_empty() || items.is_empty() || !titles.insert(super::plain(&title)) {
            continue;
        }
        let kind = a.kind.trim().to_lowercase();
        aspects.push(Aspect {
            id: fingerprint(&[&super::plain(&title)])[..8].to_string(),
            kind: KINDS
                .iter()
                .find(|k| **k == kind)
                .unwrap_or(&KINDS[0])
                .to_string(),
            why: tidy(&a.why, 300),
            title,
            items,
            asked: false,
        });
    }
    let principles = r.principles.iter().map(|p| tidy(p, 300));
    Overview {
        purpose: tidy(&r.purpose, 800),
        applies_to: tidy(&r.applies_to, 500),
        conformance: tidy(&r.conformance, 600),
        principles: principles.filter(|p| !p.is_empty()).take(8).collect(),
        aspects,
        of: scope_of(plan),
    }
}

/// The aspects that have tests.
fn kept(plan: &Plan) -> Vec<Aspect> {
    let of = plan.used.overview.iter().flat_map(|o| &o.aspects);
    of.filter(|a| tested(plan, a)).cloned().collect()
}

fn tested(plan: &Plan, a: &Aspect) -> bool {
    let start = format!("{ALL}aspect|{}|", a.id);
    plan.used.tests.keys().any(|k| k.starts_with(&start))
}

/// Whether the AI has to be asked what the standard is about.
pub fn is_due(plan: &Plan) -> bool {
    let of = plan.used.overview.as_ref();
    of.is_none_or(|o| o.of != scope_of(plan))
}

/// The aspects that need tests: those of the overview, and the chapters that describe something
/// without a rule and are in no aspect.
pub fn waiting(plan: &Plan) -> Vec<Aspect> {
    let known = plan.used.overview.iter().flat_map(|o| &o.aspects);
    let mut out: Vec<Aspect> = known
        .clone()
        .filter(|a| !a.asked && !tested(plan, a))
        .cloned()
        .collect();
    let used: HashSet<u32> = known.flat_map(|a| a.items.iter().copied()).collect();
    out.extend(described(plan, &used));
    out
}

/// What the chapters that apply describe without a rule, in groups.
fn described(plan: &Plan, used: &HashSet<u32>) -> Vec<Aspect> {
    let up = lines_of(&plan.std.chapters);
    let its: Vec<&Item> = plan
        .items
        .iter()
        .filter(|i| i.kind == Kind::Clause && i.content == Content::Info && i.table.is_none())
        .filter(|i| {
            i.checks.is_empty()
                && i.text.len() >= 80
                && !used.contains(&i.id)
                && plan.std.may_send(&i.chapter)
        })
        .filter(|i| {
            let line = up.get(i.chapter.as_str()).into_iter().flatten();
            !AROUND.is_match(&i.title)
                && line
                    .clone()
                    .all(|c| c.part == Part::Main && !AROUND.is_match(&c.title))
        })
        .collect();
    let group = |level: u8, its: &[&'_ Item]| {
        let mut out: Vec<(String, Vec<u32>)> = vec![];
        for i in its {
            let c = part_at(up.get(i.chapter.as_str()), level);
            let name = c.map(named).unwrap_or_default();
            match out.last_mut().filter(|g| g.0 == name) {
                Some(g) => g.1.push(i.id),
                None => out.push((name, vec![i.id])),
            }
        }
        out
    };
    let mut groups: Vec<(String, Vec<u32>)> = vec![];
    let first = first_level(&plan.std.chapters);
    for (name, ids) in group(first, &its) {
        if ids.len() <= CLAUSES {
            groups.push((name, ids));
            continue;
        }
        let of: Vec<&Item> = its
            .iter()
            .filter(|i| ids.contains(&i.id))
            .copied()
            .collect();
        for (name, ids) in group(first + 1, &of) {
            groups.extend(ids.chunks(CLAUSES).map(|c| (name.clone(), c.to_vec())));
        }
    }
    let text = |ids: &[u32]| -> usize {
        let of = its.iter().filter(|i| ids.contains(&i.id));
        of.map(|i| i.text.len().min(CLAUSE)).sum()
    };
    let mark = |ids: &[u32]| -> String {
        let of = ids.iter().filter_map(|i| plan.marks.get(i));
        let of: Vec<&str> = of.map(String::as_str).collect();
        fingerprint(&[&of.join("\u{1f}")])[..8].to_string()
    };
    groups.retain(|g| text(&g.1) >= 300);
    // the ones that say most
    if groups.len() > GROUPS {
        let mut sizes: Vec<usize> = groups.iter().map(|g| text(&g.1)).collect();
        sizes.sort_by_key(|n| std::cmp::Reverse(*n));
        let least = sizes[GROUPS - 1];
        groups.retain(|g| text(&g.1) >= least);
        groups.truncate(GROUPS);
    }
    let made = groups.into_iter().map(|(name, items)| Aspect {
        id: format!("d{}", mark(&items)),
        kind: DESCRIBED.into(),
        title: name,
        why: String::new(),
        items,
        asked: false,
    });
    made.collect()
}

/// An aspect as the AI gets it, and its clauses in the order of their marks.
pub fn aspect_text<'a>(plan: &'a Plan, a: &Aspect, name: &str) -> (String, Vec<&'a Item>) {
    let mut t = format!("=== {name}: {}", a.title);
    if a.kind == DESCRIBED {
        t.push_str("\nWhat this part of the standard describes without an explicit rule.");
    } else {
        t.push_str(&format!(" ({})\n{}", a.kind, a.why));
    }
    let its: Vec<&Item> = plan
        .all
        .iter()
        .filter(|i| a.items.contains(&i.id))
        .collect();
    for (n, i) in its.iter().enumerate() {
        t.push_str(&format!(
            "\nC{} {} {}: {}",
            n + 1,
            plan.std.number_of(i),
            i.title,
            clip(&i.text, CLAUSE)
        ));
        t.push_str(&work::table_text(i, 8));
    }
    (t, its)
}

/// What the AI is told about the standard when it writes the tests of a clause.
pub fn context(o: &Overview) -> String {
    let mut t = String::new();
    for (name, text) in [
        ("Its purpose", &o.purpose),
        ("It applies to", &o.applies_to),
        ("Conformance", &o.conformance),
    ] {
        if !text.is_empty() {
            t.push_str(&format!("{name}: {text}\n"));
        }
    }
    if !o.principles.is_empty() {
        let its: Vec<String> = o.principles.iter().map(|p| format!("- {p}")).collect();
        t.push_str(&format!(
            "Rules that hold everywhere in it:\n{}\n",
            its.join("\n")
        ));
    }
    t
}

// ------------------------------------------------------------------ by fixed rules

/// The tests of the whole that need no AI. `alone`: the AI writes none across clauses.
pub fn fixed(plan: &Plan, alone: bool) -> Vec<Designed> {
    let d = plan.design();
    let mut out = vec![];
    out.extend(complete(plan, &d));
    out.extend(levels(plan, &d));
    out.extend(together(plan, &d, alone));
    if alone {
        out.extend(everywhere(plan, &d));
        out.extend(throughout(plan, &d));
    }
    out.iter_mut().for_each(|t| t.by_ai = false);
    out
}

fn test(
    title: String,
    scenario: String,
    steps: Vec<TestStep>,
    cases: Option<Cases>,
) -> SuggestedTest {
    SuggestedTest {
        title,
        scenario,
        test_type: "functional".into(),
        priority: "High".into(),
        steps,
        cases: cases.filter(|c| !c.rows.is_empty()),
        ..Default::default()
    }
}

/// The clauses that say what the standard covers, and whom it binds.
fn about<'a>(plan: &'a Plan, what: &regex::Regex) -> Vec<&'a Item> {
    let near = first_level(&plan.std.chapters) + 2;
    let says = |c: &Chapter| {
        c.level < near && !c.annex && what.is_match(&c.title) && !AROUND.is_match(&c.title)
    };
    let titled = |i: &&Item| {
        let chapter = plan.std.chapter(&i.chapter);
        i.kind == Kind::Clause && !i.text.is_empty() && chapter.is_some_and(says)
    };
    plan.all.iter().filter(titled).take(3).collect()
}

/// Every part that applies is there at all.
fn complete(plan: &Plan, d: &Design) -> Option<Designed> {
    let l = plan.lang;
    let up = lines_of(&plan.std.chapters);
    let parts = |level: u8| {
        let mut out: Vec<(&str, String, Vec<&Item>)> = vec![];
        for i in plan.items.iter().filter(|i| i.content != Content::Info) {
            let Some(c) = part_at(up.get(i.chapter.as_str()), level) else {
                continue;
            };
            match out.iter_mut().find(|p| p.0 == c.id) {
                Some(p) => p.2.push(i),
                None => out.push((&c.id, named(c), vec![i])),
            }
        }
        out
    };
    let first = first_level(&plan.std.chapters);
    let deep = parts(first + 1);
    let its = if deep.len() <= 50 { deep } else { parts(first) };
    if its.len() < 3 {
        return None;
    }
    let rows = its.iter().take(50).map(|(_, name, items)| {
        let must = items.iter().flat_map(|i| &i.rules);
        let must = must.filter(|r| r.strength == Strength::Must).count();
        // without numbers there is nothing to name but the chapter itself
        let at = match span(plan, items) {
            at if at == *name => items.len().to_string(),
            at => at,
        };
        vec![name.clone(), at, must.to_string()]
    });
    let cases = Cases {
        columns: vec![
            say!(l, "Part of the standard", "Standardın bölümü"),
            say!(l, "Clauses that apply", "Geçerli maddeler"),
            say!(l, "Mandatory rules", "Zorunlu kurallar"),
        ],
        rows: rows.collect(),
    };
    let steps = vec![
        step(
            say!(l, "For each part of the standard in the case table, find the function, output or document of the product that implements it.", "Durum tablosundaki her bölüm için ürünün bunu karşılayan işlevini, çıktısını veya belgesini bulun."),
            say!(l, "Every part has its counterpart in the product. A part without one is recorded as a deviation, with the reason.", "Her bölümün üründe bir karşılığı vardır. Karşılığı olmayan bölüm, gerekçesiyle birlikte sapma olarak kaydedilir."),
        ),
        step(
            say!(l, "Use each of these functions once with typical data.", "Bu işlevlerin her birini tipik verilerle bir kez kullanın."),
            say!(l, "The result corresponds to the part of the standard named in the table.", "Sonuç, tabloda adı geçen bölüme uygundur."),
        ),
    ];
    let t = test(
        say!(
            l,
            "every part of the standard that applies is implemented",
            "standardın geçerli her bölümü üründe karşılanıyor"
        ),
        say!(
            l,
            "Completeness: the whole scope of the standard, not single clauses",
            "Bütünlük: tek tek maddeler değil, standardın tüm kapsamı"
        ),
        steps,
        Some(cases),
    );
    Some(d.across(format!("{ALL}scope"), &about(plan, &ABOUT), t))
}

/// The levels of the requirements ("L1", "AA"), or their classes.
fn levels(plan: &Plan, d: &Design) -> Option<Designed> {
    pattern!(
        CONFORM,
        r"(?i)\b(?:conformance|conformity|compliance|levels?|uygunluk|seviye(?:ler)?i?)\b"
    );
    let l = plan.lang;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for i in &plan.items {
        for v in i.level.split(',').map(str::trim).filter(|v| !v.is_empty()) {
            *counts.entry(v.to_string()).or_default() += 1;
        }
    }
    if counts.len() < 2 || counts.len() > 12 {
        return None;
    }
    let rows = counts.iter().map(|(v, n)| vec![v.clone(), n.to_string()]);
    let cases = Cases {
        columns: vec![
            say!(l, "Level", "Seviye"),
            say!(l, "Requirements that apply", "Geçerli gereksinimler"),
        ],
        rows: rows.collect(),
    };
    let steps = vec![
        step(
            say!(l, "Find out which level the product claims, for example in its documentation or declaration of conformity.", "Ürünün hangi seviyeyi beyan ettiğini belirleyin; örneğin belgelerinden veya uygunluk beyanından."),
            say!(l, "The level is stated clearly, with the edition of the standard.", "Seviye, standardın sürümüyle birlikte açıkça belirtilmiştir."),
        ),
        step(
            say!(l, "Look up the results of all requirements of this level and of the levels it includes in the conformance matrix.", "Uygunluk matrisinde bu seviyenin ve içerdiği seviyelerin tüm gereksinimlerinin sonuçlarına bakın."),
            say!(l, "Every requirement has a result and is met. Exceptions are documented with their reason.", "Her gereksinimin bir sonucu vardır ve karşılanmıştır. İstisnalar gerekçeleriyle belgelenmiştir."),
        ),
    ];
    let t = test(
        say!(l, "all requirements of the claimed level are met", "beyan edilen seviyenin tüm gereksinimleri karşılanıyor"),
        say!(l, "Conformance as a whole: a level is reached only when all of its requirements are met", "Bir bütün olarak uygunluk: bir seviyeye ancak tüm gereksinimleri karşılanınca ulaşılır"),
        steps,
        Some(cases),
    );
    Some(d.across(format!("{ALL}levels"), &about(plan, &CONFORM), t))
}

/// Steps that take an item all the way through the product.
fn way_through(plan: &Plan, values: bool) -> Vec<TestStep> {
    let l = plan.lang;
    let has = |w: Way| plan.used.ways.contains(&w);
    let mut out = vec![];
    if has(Way::Creates) {
        out.push(match values {
            true => step(
                say!(l, "For each case, create an item in the product with all values of the case at once.", "Her durum için üründe, durumun tüm değerlerini bir arada içeren bir öğe oluşturun."),
                say!(l, "The item can be saved with all of its values.", "Öğe tüm değerleriyle kaydedilebilir."),
            ),
            false => step(
                say!(l, "Create an item in the product that uses as many parts of the standard as possible.", "Üründe, standardın olabildiğince çok bölümünü kullanan bir öğe oluşturun."),
                say!(l, "The item can be saved.", "Öğe kaydedilebilir."),
            ),
        });
    }
    if has(Way::Writes) {
        out.push(step(
            say!(
                l,
                "Have the product write or send the item, and record the data.",
                "Ürünün öğeyi yazmasını veya göndermesini sağlayın ve veriyi kaydedin."
            ),
            say!(
                l,
                "The data follows the standard and holds everything the item contains.",
                "Veri standarda uygundur ve öğenin tüm içeriğini taşır."
            ),
        ));
    }
    if has(Way::Reads) || out.is_empty() {
        out.push(match values && !has(Way::Writes) {
            true => step(
                say!(l, "Supply the product with one data set for each case that contains all values of the case.", "Ürüne her durum için, durumun tüm değerlerini içeren bir veri kümesi verin."),
                say!(l, "The product accepts the data and interprets every value as the standard defines it.", "Ürün veriyi kabul eder ve her değeri standartta tanımlandığı gibi yorumlar."),
            ),
            false => step(
                say!(l, "Have the product read the data, and also data of another product that follows the standard.", "Ürünün bu veriyi ve standarda uyan başka bir ürünün verisini okumasını sağlayın."),
                say!(l, "Both are accepted and understood in the same way.", "İkisi de kabul edilir ve aynı biçimde yorumlanır."),
            ),
        });
    }
    if has(Way::Shows) {
        out.push(step(
            say!(
                l,
                "Open the item in every place where the product shows it.",
                "Öğeyi ürünün gösterdiği her yerde açın."
            ),
            say!(
                l,
                "It is shown everywhere in the same way and as the standard defines it.",
                "Her yerde aynı ve standartta tanımlandığı biçimde gösterilir."
            ),
        ));
    }
    out.push(step(
        say!(
            l,
            "Compare the item at the end with what was entered or supplied.",
            "Sonundaki öğeyi girilen veya verilen içerikle karşılaştırın."
        ),
        say!(
            l,
            "Nothing was lost, added or changed on the way.",
            "Yol boyunca hiçbir şey kaybolmamış, eklenmemiş veya değişmemiştir."
        ),
    ));
    out
}

/// The values of a table of codes: "NEW (New)".
fn values(i: &Item) -> Vec<String> {
    let Some(t) = &i.table else { return vec![] };
    let cell = |r| (t.code_of(r), t.name_of(r));
    let all = t.rows.iter().map(cell).filter(|(c, _)| !c.is_empty());
    let all = all.map(|(c, n)| match n.is_empty() || n == c {
        true => c,
        false => format!("{c} ({})", clip(&n, 60)),
    });
    all.collect()
}

/// The tables of codes that apply.
fn coded(plan: &Plan) -> Vec<&Item> {
    let codes = |i: &&Item| {
        i.content == Content::Codes
            && i.table.as_ref().is_some_and(|t| {
                let codes = t.rows.iter().filter(|r| !t.code_of(r).is_empty()).count();
                codes >= 2 && t.columns.iter().any(|c| c.role == Role::Code)
            })
    };
    plan.items.iter().filter(codes).collect()
}

/// A name without its spelling and the words around it: "ConnectorType enum" → "connectortype".
fn core(t: &str) -> String {
    pattern!(
        SORT,
        r"(?i)\b(?:enum(?:eration)?|codes?|tables?|class|values?|list|types?|kod(?:lar)?ı?|tablosu|değer(?:ler)?i?|listesi)\b"
    );
    let of = SORT.replace_all(t, " ");
    let it = of.chars().filter(|c| c.is_alphanumeric());
    it.flat_map(char::to_lowercase).collect()
}

/// The fields of a message or record whose values are in tables of their own: field, table.
fn linked<'a>(plan: &Plan, fields: &Item, tables: &[&'a Item]) -> Vec<(String, &'a Item)> {
    let Some(t) = &fields.table else {
        return vec![];
    };
    let known: Vec<(String, String, &Item)> = tables
        .iter()
        .map(|i| (core(&i.title), plan.std.number_of(i).to_lowercase(), *i))
        .collect();
    let named = |text: &str, number: &str| {
        let text = text.to_lowercase();
        let mut at = text.match_indices(number);
        // "table a-i" is not in "table a-ii"
        at.any(|(n, _)| !text[n + number.len()..].starts_with(|c: char| c.is_alphanumeric()))
    };
    let typed = t.columns.iter().any(|c| c.role == Role::Type);
    let mut out: Vec<(String, &Item)> = vec![];
    for r in &t.rows {
        let name = match t.name_of(r) {
            n if n.is_empty() => t.code_of(r),
            n => n,
        };
        // "status" of type "SessionStatus": the type says it, not the name
        let its = t.columns.iter().zip(&r.cells);
        let its = its.filter(|(c, _)| !typed || !matches!(c.role, Role::Code | Role::Name));
        let its: Vec<String> = its.map(|(_, t)| core(t)).collect();
        let of = known.iter().find(|(title, number, _)| {
            let referred = number.starts_with("tab") && r.cells.iter().any(|c| named(c, number));
            referred || (title.len() > 3 && its.contains(title))
        });
        if let Some((_, _, i)) =
            of.filter(|k| !name.is_empty() && !out.iter().any(|o| o.1.id == k.2.id))
        {
            out.push((clip(&line(&name), 60), i));
        }
    }
    out
}

/// Values of several tables in one item: each table alone is tested by its own tests.
fn together(plan: &Plan, d: &Design, alone: bool) -> Vec<Designed> {
    const TESTS: usize = 6;
    let tables = coded(plan);
    let records = plan.items.iter().filter(|i| i.content == Content::Fields);
    let records = records.map(|i| (i, linked(plan, i, &tables)));
    let mut records: Vec<_> = records.filter(|(_, its)| its.len() > 1).collect();
    // the ones that use most of the tables
    records.sort_by_key(|(_, its)| std::cmp::Reverse(its.len()));
    let mut out = vec![];
    for (i, its) in records.into_iter().take(TESTS) {
        let name = match i.title.is_empty() {
            true => plan.std.number_of(i),
            false => line(&i.title),
        };
        out.extend(combined(plan, d, &name, Some(i), &its));
    }
    if !out.is_empty() || !alone {
        return out;
    }
    // nothing says which tables belong to one item: those of one chapter may
    let up = lines_of(&plan.std.chapters);
    let first = first_level(&plan.std.chapters);
    struct Group<'a> {
        name: String,
        tables: Vec<(String, &'a Item)>,
        looks: Vec<String>,
    }
    let mut groups: Vec<Group> = vec![];
    for i in tables {
        let top = part_at(up.get(i.chapter.as_str()), first);
        let name = top.map(named).unwrap_or_default();
        let title = match i.title.is_empty() {
            true => plan.std.number_of(i),
            false => clip(&line(&i.title), 80),
        };
        let looks = shape(i);
        match groups.iter_mut().find(|g| g.name == name) {
            // codes that look alike are the values of one field, or its alternatives
            Some(g) if g.looks.contains(&looks) => {}
            Some(g) => {
                g.tables.push((title, i));
                g.looks.push(looks);
            }
            None => groups.push(Group {
                name,
                tables: vec![(title, i)],
                looks: vec![looks],
            }),
        }
    }
    let its = groups.iter().filter(|g| g.tables.len() > 1).take(TESTS);
    out.extend(its.filter_map(|g| combined(plan, d, &g.name, None, &g.tables)));
    out
}

/// What most codes of a table look like: "A001" → "A000".
fn shape(i: &Item) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for r in i.table.iter().flat_map(|t| &t.rows) {
        let code = i.table.as_ref().map(|t| t.code_of(r)).unwrap_or_default();
        let sort = |c: char| match c {
            c if c.is_numeric() => '0',
            c if c.is_uppercase() => 'A',
            c if c.is_alphabetic() => 'a',
            c => c,
        };
        *counts.entry(code.chars().map(sort).collect()).or_default() += 1;
    }
    let most = counts.into_iter().max_by_key(|x| x.1);
    most.map(|x| x.0).unwrap_or_default()
}

/// A test of items that have a value of each table at once.
fn combined(
    plan: &Plan,
    d: &Design,
    name: &str,
    record: Option<&Item>,
    its: &[(String, &Item)],
) -> Option<Designed> {
    const COLUMNS: usize = 6;
    const ROWS: usize = 5;
    let l = plan.lang;
    let its = &its[..its.len().min(COLUMNS)];
    let columns: Vec<Vec<String>> = its.iter().map(|(_, i)| values(i)).collect();
    // the first, the last and values between them, so that no two rows are alike
    let pick = |v: &Vec<String>, n: usize| {
        let last = v.len() - 1;
        v[(n * last).div_ceil(ROWS - 1).min(last)].clone()
    };
    let most = columns.iter().map(Vec::len).max()?.min(ROWS);
    let step = |n: usize| {
        if most > 1 {
            n * (ROWS - 1) / (most - 1)
        } else {
            0
        }
    };
    let rows = (0..most).map(|n| columns.iter().map(|v| pick(v, step(n))).collect::<Vec<_>>());
    let mut rows: Vec<Vec<String>> = rows.collect();
    rows.dedup();
    let title = match name.is_empty() {
        true => say!(
            l,
            "values of several tables keep their meaning in one item",
            "birden çok tablonun değerleri tek öğede anlamını koruyor"
        ),
        false => say!(
            l,
            "values of \"{}\" keep their meaning together in one item",
            "\"{}\" değerleri tek öğede birlikte anlamını koruyor",
            clip(name, 90)
        ),
    };
    let mut t = test(
        title,
        say!(
            l,
            "End-to-end: values of several tables at once, through all functions of the product",
            "Uçtan uca: birden çok tablonun değerleri, ürünün tüm işlevleri boyunca birlikte"
        ),
        way_through(plan, true),
        Some(Cases {
            columns: its.iter().map(|x| x.0.clone()).collect(),
            rows,
        }),
    );
    t.preconditions = say!(l, "Where the standard rules out a combination of the case table, use the nearest one it allows.", "Standart, durum tablosundaki bir kombinasyona izin vermiyorsa izin verilen en yakın kombinasyonu kullanın.");
    let all: Vec<&Item> = record.into_iter().chain(its.iter().map(|x| x.1)).collect();
    let of: Vec<&str> = all.iter().map(|i| plan.mark(i)).collect();
    let key = format!("{ALL}together|{}", &fingerprint(&[&of.join("\u{1f}")])[..8]);
    Some(d.across(key, &all, t))
}

/// The rules of the general chapters, to be checked in all parts of the product.
fn everywhere(plan: &Plan, d: &Design) -> Vec<Designed> {
    const ROWS: usize = 25;
    let l = plan.lang;
    let up = lines_of(&plan.std.chapters);
    let general = |i: &&Item| {
        let its = up.get(i.chapter.as_str());
        i.table.is_none()
            && its.is_some_and(|c| !c.iter().any(|c| c.annex) && c.iter().any(|c| is_general(c)))
    };
    let its: Vec<&Item> = plan.items.iter().filter(general).collect();
    let rules: Vec<(&Item, Vec<String>)> = its
        .iter()
        .flat_map(|i| {
            let row = |r: &&super::read::Rule| {
                (
                    *i,
                    vec![line(&r.text), plan.std.number_of(i), d.force(r.strength)],
                )
            };
            d.rules(i).iter().map(row).collect::<Vec<_>>()
        })
        .collect();
    // where all chapters are general there is nothing else to check them in
    if rules.len() < 2 || its.len() == plan.items.len() {
        return vec![];
    }
    let several = rules.len() > ROWS;
    let mut out = vec![];
    for (n, part) in rules.chunks(ROWS).take(4).enumerate() {
        let mut of: Vec<&Item> = part.iter().map(|x| x.0).collect();
        of.dedup_by_key(|i| i.id);
        let title = say!(
            l,
            "general rules hold in every part of the product",
            "genel kurallar ürünün her bölümünde geçerli"
        );
        let t = test(
            match several {
                true => format!("{title} ({})", n + 1),
                false => title,
            },
            say!(l, "General requirements apply to all others: each is checked in several parts of the product", "Genel gereksinimler diğerlerinin tümü için geçerlidir: her biri ürünün birkaç bölümünde kontrol edilir"),
            vec![
                step(
                    say!(l, "Choose at least three functions of the product that implement different parts of the standard.", "Ürünün, standardın farklı bölümlerini karşılayan en az üç işlevini seçin."),
                    say!(l, "The functions and the parts they implement are recorded.", "İşlevler ve karşıladıkları bölümler kaydedilir."),
                ),
                step(
                    say!(l, "Use each function and check every rule of the case table in its input, output and display.", "Her işlevi kullanın ve durum tablosundaki her kuralı girdide, çıktıda ve gösterimde kontrol edin."),
                    say!(l, "Every rule is met in all functions, in the same way.", "Her kural tüm işlevlerde aynı biçimde karşılanır."),
                ),
            ],
            Some(Cases {
                columns: vec![say!(l, "Rule", "Kural"), say!(l, "Clause", "Madde"), say!(l, "Strength", "Bağlayıcılık")],
                rows: part.iter().map(|x| x.1.clone()).collect(),
            }),
        );
        let key = match n {
            0 => format!("{ALL}general"),
            n => format!("{ALL}general|{}", n + 1),
        };
        out.push(d.across(key, &of, t));
    }
    out
}

/// One item through all that the product does.
fn throughout(plan: &Plan, d: &Design) -> Option<Designed> {
    let l = plan.lang;
    let ways = plan
        .used
        .ways
        .iter()
        .filter(|w| **w != Way::Follows)
        .count();
    if ways < 2 {
        return None;
    }
    let t = test(
        say!(
            l,
            "an item keeps its content on its whole way through the product",
            "bir öğe, üründeki tüm yolu boyunca içeriğini koruyor"
        ),
        say!(
            l,
            "End-to-end: all functions of the product that use the standard, one after the other",
            "Uçtan uca: ürünün standardı kullanan tüm işlevleri art arda"
        ),
        way_through(plan, false),
        None,
    );
    Some(d.across(format!("{ALL}throughout"), &about(plan, &ABOUT), t))
}

// ------------------------------------------------------------------ the tests of an answer

/// The tests of an aspect as they are kept.
pub fn designed(plan: &Plan, a: &Aspect, its: &[&Item], tests: Vec<AspectTest>) -> Vec<Designed> {
    let d = plan.design();
    let mut out = vec![];
    for (n, t) in tests.into_iter().enumerate() {
        let steps = crate::specplan::steps_of(t.steps);
        if t.title.trim().is_empty() || steps.is_empty() {
            continue;
        }
        let of: BTreeSet<usize> = t
            .clauses
            .iter()
            .flat_map(|c| crate::specplan::numbers(c))
            .collect();
        let named = its
            .iter()
            .enumerate()
            .filter(|(n, _)| of.contains(&(n + 1)));
        let named: Vec<&Item> = named.map(|x| *x.1).collect();
        let named = if named.is_empty() {
            its.to_vec()
        } else {
            named
        };
        let strongest = named
            .iter()
            .flat_map(|i| &i.rules)
            .map(|r| r.strength)
            .max();
        let kind = crate::specplan::or(&t.test_type, "functional").to_lowercase();
        let about = match a.kind.as_str() {
            DESCRIBED => a.title.clone(),
            _ => format!("{}: {}", a.title, a.why),
        };
        out.push(d.across(
            format!("{ALL}aspect|{}|{n}", a.id),
            &named,
            SuggestedTest {
                title: t.title.trim().to_string(),
                scenario: clip(about.trim_end_matches([':', ' ']), 600),
                test_type: kind,
                priority: design::priority(strongest.unwrap_or(Strength::Should)).into(),
                preconditions: t.preconditions.trim().to_string(),
                cases: work::cases_of(&t.case_columns, &t.cases),
                steps,
                ..Default::default()
            },
        ));
    }
    out
}

impl Store {
    /// Remember that the AI was asked for the tests of an aspect.
    pub(super) fn aspect_asked(&self, project: &str, id: &str, a: &Aspect) -> Result<()> {
        self.change_use(project, id, |u| {
            let o = u.overview.get_or_insert_with(Default::default);
            match o.aspects.iter_mut().find(|x| x.id == a.id) {
                Some(x) => x.asked = true,
                None => o.aspects.push(Aspect {
                    asked: true,
                    ..a.clone()
                }),
            }
            Ok(())
        })
    }

    /// Forget the overview and the tests across clauses, with their drafts that nobody has
    /// changed or approved.
    pub fn drop_whole(&self, project: &str, id: &str) -> Result<()> {
        self.drop_tests(project, id, |k, _| k.starts_with(ALL))?;
        self.change_use(project, id, |u| {
            let has = |a: &Aspect| {
                let start = format!("{ALL}aspect|{}|", a.id);
                u.tests.keys().any(|k| k.starts_with(&start))
            };
            if let Some(o) = &mut u.overview {
                o.aspects.retain(|a| has(a));
                o.of = String::new();
            }
            Ok(())
        })
    }
}
