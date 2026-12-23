//! Tests from what a standard says, by fixed rules: the same standard always gives the same tests,
//! and every value in them is in the standard or made from it. Written rules get concrete steps from
//! the AI (`work`); without it they get a template.
//!
//! | content | tests |
//! |---|---|
//! | codes, values | every allowed value; values that are not allowed |
//! | fields | length, type, required or not, order |
//! | limits | at, just inside and just outside each limit |
//! | conditions | a decision table, or every pair of values |
//! | procedures | the steps in order; steps left out or swapped |
//! | pictures | comparison with the picture in the standard |
//! | written rules | one test that the rule is met, one that it is not broken; or the test that the standard itself gives (`checks`) |
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use super::checks::{self, Given};
use super::read::{Content, Item, Kind, Rule, Strength};
use super::tables::{self, Role, Table};
use super::{Crop, Question, Standard, Way};
use crate::models::{Cases, StandardSource, SuggestedTest, TestStep};
use crate::signoff::Lang;

/// Cases in one test: values, and pictures that are compared by eye.
const VALUES: usize = 50;
const PICTURES: usize = 25;
/// Pages of pictures with one test.
const PAGES: usize = 12;

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("a valid pattern"));
    };
}
macro_rules! say {
    ($l:expr, $en:literal, $tr:literal $(, $a:expr)* $(,)?) => {
        match $l {
            Lang::En => format!($en $(, $a)*),
            Lang::Tr => format!($tr $(, $a)*),
        }
    };
}

pub(super) use say;

/// A test with what it is made from.
#[derive(Debug, Clone)]
pub struct Designed {
    /// The same for the same test when the design runs again
    pub key: String,
    pub items: Vec<u32>,
    pub test: SuggestedTest,
    pub by_ai: bool,
}

pub struct Design<'a> {
    pub std: &'a Standard,
    pub ways: &'a BTreeSet<Way>,
    pub from: Strength,
    pub lang: Lang,
    /// What each item is known by ([`marks`])
    pub marks: &'a BTreeMap<u32, String>,
    /// The tests the standard gives itself, by the number of their clause
    pub given: &'a BTreeMap<String, Vec<Given>>,
    /// What the product does with a value the standard does not list ("": not answered yet)
    pub open: &'a str,
}

/// The question every table of codes raises.
pub const NOT_LISTED: &str = "not-listed";

/// What is said about a value.
struct Said {
    title: String,
    scenario: String,
    kind: &'static str,
    priority: &'static str,
    preconditions: String,
    steps: Vec<TestStep>,
    cases: Option<Cases>,
    pictures: Vec<Crop>,
    page: u32,
}

impl Default for Said {
    fn default() -> Self {
        Self {
            title: String::new(),
            scenario: String::new(),
            kind: "functional",
            priority: "High",
            preconditions: String::new(),
            steps: vec![],
            cases: None,
            pictures: vec![],
            page: 0,
        }
    }
}

pub(super) fn step(action: String, expected: String) -> TestStep {
    TestStep {
        action,
        expected,
        data: String::new(),
    }
}

/// The start of a text that is too long for its place.
pub(super) fn clip(t: &str, most: usize) -> String {
    match t.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", t[..at].trim_end()),
        None => t.to_string(),
    }
}

/// The text on one line.
pub(super) fn line(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What each item is known by when its document is read again: never the same for two.
pub fn marks(items: &[Item]) -> BTreeMap<u32, String> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut one = |i: &Item| {
        let m = mark(i);
        let n = seen.entry(m.clone()).or_default();
        *n += 1;
        let m = if *n == 1 { m } else { format!("{m}#{n}") };
        (i.id, m.replace('|', "/"))
    };
    items.iter().map(&mut one).collect()
}

fn mark(i: &Item) -> String {
    let kind = super::word_of(&i.kind);
    match i.number.is_empty() {
        false if i.kind != Kind::Definition => format!("{kind}:{}", i.number),
        _ => format!("{kind}:{}:{}", i.chapter, line(&i.title)),
    }
}

/// The importance of a test for a rule.
pub fn priority(s: Strength) -> &'static str {
    match s {
        Strength::Must => "High",
        Strength::Should => "Medium",
        Strength::May => "Low",
    }
}

impl Design<'_> {
    fn has(&self, w: Way) -> bool {
        self.ways.contains(&w)
    }

    /// "MIL-STD-2525C TABLE A-III"
    fn at(&self, i: &Item) -> String {
        let n = self.std.number_of(i);
        match n.is_empty() {
            true => self.std.name.clone(),
            false => format!("{} {n}", self.std.name),
        }
    }

    /// What an item is called: its title, else its number, else where it is.
    fn name(&self, i: &Item) -> String {
        let chapter = || {
            self.std
                .chapter(&i.chapter)
                .map(|c| c.title.clone())
                .unwrap_or_default()
        };
        let mut names = [line(&i.title), self.std.number_of(i), chapter()].into_iter();
        names
            .find(|n| !n.is_empty())
            .unwrap_or_else(|| say!(self.lang, "Page {}", "Sayfa {}", i.page))
    }

    fn make(&self, i: &Item, what: &str, s: Said) -> Designed {
        let test = SuggestedTest {
            title: s.title,
            scenario: s.scenario,
            test_type: s.kind.into(),
            priority: s.priority.into(),
            preconditions: s.preconditions,
            steps: s.steps,
            cases: s.cases.filter(|c| !c.rows.is_empty()),
            ..Default::default()
        };
        let mut d = self.written(i, what, test);
        d.by_ai = false;
        if let Some(of) = &mut d.test.source {
            of.pictures = s.pictures;
            if s.page > 0 {
                of.page = s.page;
            }
        }
        d
    }

    /// A test for an item, with its clause in the title and as its source.
    pub fn written(&self, i: &Item, what: &str, t: SuggestedTest) -> Designed {
        let label = |t: &str| t.split_whitespace().collect::<Vec<_>>().join("-");
        Designed {
            key: format!(
                "{}|{what}",
                self.marks.get(&i.id).map_or("", String::as_str)
            ),
            items: vec![i.id],
            by_ai: true,
            test: SuggestedTest {
                title: clip(&format!("{}: {}", self.at(i), line(&t.title)), 200),
                labels: vec![label(&self.std.name)],
                source: Some(StandardSource {
                    standard: self.std.id.clone(),
                    name: self.std.name.clone(),
                    chapter: i.chapter.clone(),
                    also: vec![],
                    clause: self.std.number_of(i),
                    page: i.page,
                    pictures: vec![],
                }),
                ..t
            },
        }
    }

    /// The tests for an item. `rules`: also those for its written rules (false: the AI writes them).
    pub fn tests(&self, i: &Item, rules: bool) -> Vec<Designed> {
        let mut out = vec![];
        if let Some(t) = &i.table {
            match i.content {
                Content::Codes | Content::Fields => {
                    out.extend(self.values(i, t));
                    match self.lengths(i, t) {
                        l if l.is_empty() => out.extend(self.fields(i, t)),
                        l => out.extend(l),
                    }
                }
                Content::Pictures => out.extend(self.symbols(i, t)),
                Content::Values | Content::Rules | Content::Limits | Content::Conditions => {
                    match positions(t) {
                        f if f.len() > 1 => out.extend(self.combined(i, &f)),
                        _ => out.extend(self.rows(i, t)),
                    }
                }
                Content::Procedure => out.extend(self.rows(i, t)),
                Content::Info => {}
            }
            if rules {
                out.extend(self.table_rules(i, &self.open(i)));
            }
            return out;
        }
        if i.content == Content::Info {
            return out;
        }
        if i.kind == Kind::Figure || i.content == Content::Pictures {
            out.push(self.figure(i));
        }
        let its = self.rules(i);
        // limits and steps in the text are worked out from the text
        out.extend(self.limits(i, &its));
        out.extend(self.procedure(i));
        // the AI starts from the tests the standard gives, for what it writes
        let open = self.open(i);
        let given = self.given(i);
        if !rules && open.is_empty() {
            out.extend(given.clone());
        }
        if rules {
            match i.content {
                _ if !given.is_empty() => out.extend(given),
                Content::Conditions => out.extend(self.conditions(i, &open)),
                _ => out.extend(self.templates(i, &open)),
            }
        }
        out
    }

    /// The rules of an item that no fixed rule makes a test of, with their place in
    /// [`Design::rules`]: they need the AI, or a template.
    pub fn open<'i>(&self, i: &'i Item) -> Vec<(usize, &'i Rule)> {
        let its = self.rules(i);
        if i.content == Content::Info || its.is_empty() {
            return vec![];
        }
        if i.table.is_some() {
            // the rows of the others are cases of a test already
            let coded = matches!(i.content, Content::Codes | Content::Fields);
            return its.into_iter().enumerate().filter(|_| coded).collect();
        }
        if !self.procedure(i).is_empty() {
            return vec![];
        }
        let limited = !self.limits(i, &its).is_empty();
        let all = its.into_iter().enumerate();
        all.filter(|(_, r)| !limited || limits_of(&r.text).is_empty())
            .collect()
    }

    /// A test across several clauses, with all of them as its source.
    pub fn across(&self, key: String, items: &[&Item], t: SuggestedTest) -> Designed {
        let mut clauses: Vec<String> = vec![];
        let mut chapters: Vec<String> = vec![];
        for i in items {
            let n = self.std.number_of(i);
            if !n.is_empty() && !clauses.contains(&n) {
                clauses.push(n);
            }
            if !chapters.contains(&i.chapter) {
                chapters.push(i.chapter.clone());
            }
        }
        let more = clauses.len() > 5;
        clauses.truncate(5);
        let mut clause = clauses.join(", ");
        if more {
            clause.push_str(" …");
        }
        let chapter = match chapters.is_empty() {
            true => String::new(),
            false => chapters.remove(0),
        };
        Designed {
            key,
            items: items.iter().map(|i| i.id).collect(),
            by_ai: true,
            test: SuggestedTest {
                title: clip(&format!("{}: {}", self.std.name, line(&t.title)), 200),
                labels: vec![self
                    .std
                    .name
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join("-")],
                source: Some(StandardSource {
                    standard: self.std.id.clone(),
                    name: self.std.name.clone(),
                    chapter,
                    also: chapters,
                    clause,
                    page: items.iter().map(|i| i.page).find(|p| *p > 0).unwrap_or(0),
                    pictures: vec![],
                }),
                ..t
            },
        }
    }

    /// The rules of an item that get tests, the binding ones first.
    pub fn rules<'i>(&self, i: &'i Item) -> Vec<&'i Rule> {
        let mut its: Vec<&Rule> = i.rules.iter().filter(|r| r.strength >= self.from).collect();
        its.sort_by_key(|r| std::cmp::Reverse(r.strength));
        its
    }

    /// What the standard leaves open for an item.
    pub fn questions(&self, i: &Item) -> Vec<Question> {
        let coded = matches!(i.content, Content::Codes | Content::Fields) && i.table.is_some();
        if !coded {
            return vec![];
        }
        // the same for all tables: asked once
        vec![Question {
            id: NOT_LISTED.into(),
            item: i.id,
            at: self.std.number_of(i),
            text: say!(
                self.lang,
                "How should the product handle a value that the standard does not list: reject the data, display it as unknown, or use a default?",
                "Ürün, standartta yer almayan bir değeri nasıl işlemelidir: veriyi reddetmeli mi, bilinmeyen olarak mı göstermeli, varsayılan bir değer mi kullanmalı?",
            ),
            answer: String::new(),
        }]
    }

    // ------------------------------------------------------------ allowed values

    fn value_steps(&self) -> Vec<TestStep> {
        let l = self.lang;
        let mut out = vec![];
        if self.has(Way::Creates) {
            out.push(step(
                say!(l, "Create an item in the product and select each value from the case table in turn.", "Üründe bir öğe oluşturun ve durum tablosundaki değerleri sırayla seçin."),
                say!(l, "Every value can be selected and saved.", "Tablodaki her değer seçilebilir ve kaydedilebilir."),
            ));
        }
        if self.has(Way::Writes) {
            out.push(step(
                say!(
                    l,
                    "Have the product write or send data for each case.",
                    "Her durum için ürünün veri yazmasını veya göndermesini sağlayın."
                ),
                say!(
                    l,
                    "The data contains exactly the value given in the case table.",
                    "Veri, durum tablosunda verilen değerin aynısını içerir."
                ),
            ));
        }
        if self.has(Way::Reads) || self.ways.iter().all(|w| *w == Way::Follows) {
            out.push(step(
                say!(
                    l,
                    "Supply the product with data containing each value from the case table.",
                    "Ürüne durum tablosundaki her değeri içeren veri verin."
                ),
                say!(
                    l,
                    "The product accepts each value and interprets it as defined in the table.",
                    "Ürün her değeri kabul eder ve tabloda yazan anlamda kullanır."
                ),
            ));
        }
        if self.has(Way::Shows) {
            out.push(step(
                say!(
                    l,
                    "Open an item with each value from the case table in the product.",
                    "Üründe durum tablosundaki her değere sahip bir öğe açın."
                ),
                say!(
                    l,
                    "The product displays each value as defined in the table.",
                    "Ürün her değer için tabloda yazanı gösterir."
                ),
            ));
        }
        out
    }

    /// Every allowed value of a table of codes, and values that are not allowed.
    fn values(&self, i: &Item, t: &Table) -> Vec<Designed> {
        let l = self.lang;
        let coded: Vec<usize> = (0..t.rows.len())
            .filter(|n| !t.code_of(&t.rows[*n]).is_empty())
            .collect();
        if coded.is_empty() {
            return vec![];
        }
        let columns = |role: &Role| !matches!(role, Role::Code | Role::Picture | Role::Skip);
        let others: Vec<usize> = (0..t.columns.len())
            .filter(|c| columns(&t.columns[*c].role))
            .take(12)
            .collect();
        let head: Vec<&str> = t
            .columns
            .iter()
            .filter(|c| c.role == Role::Code)
            .map(|c| c.name.as_str())
            .collect();
        let code_name = match head[..] {
            [one] => one.to_string(),
            _ => say!(l, "Code", "Kod"),
        };
        let mut names = vec![code_name];
        names.extend(others.iter().map(|c| t.columns[*c].name.clone()));
        let paged = coded.iter().any(|n| t.rows[*n].page > 0);
        if paged {
            names.push(say!(l, "Page", "Sayfa"));
        }
        let mut out = vec![];
        for (label, rows) in groups(t, &coded, VALUES, usize::MAX) {
            let cases = rows.iter().map(|n| {
                let r = &t.rows[*n];
                let mut row = vec![t.code_of(r)];
                row.extend(others.iter().map(|c| clip(&line(&r.cells[*c]), 300)));
                if paged {
                    row.push(r.page.to_string());
                }
                row
            });
            let title = say!(
                l,
                "every value of \"{}\" is supported",
                "\"{}\" içindeki her değer destekleniyor",
                self.name(i)
            );
            out.push(self.make(
                i,
                &format!("values|{label}"),
                Said {
                    title: match label.is_empty() {
                        true => title,
                        false => format!("{title} ({label})"),
                    },
                    scenario: say!(
                        l,
                        "All {} values defined by the standard",
                        "Standardın burada izin verdiği {} değerin tümü",
                        rows.len()
                    ),
                    steps: self.value_steps(),
                    page: t.rows[rows[0]].page,
                    cases: Some(Cases {
                        columns: names.clone(),
                        rows: cases.collect(),
                    }),
                    ..Default::default()
                },
            ));
        }
        let codes: Vec<String> = coded.iter().map(|n| t.code_of(&t.rows[*n])).collect();
        let broken = not_listed(&codes, l);
        if !broken.is_empty() {
            out.push(self.make(
                i,
                NOT_LISTED,
                Said {
                    title: say!(l, "values not listed in \"{}\" are rejected", "\"{}\" içinde olmayan değerler kabul edilmiyor", self.name(i)),
                    scenario: say!(l, "Values derived from listed ones that the standard does not define", "Listedeki değerlerden türetilen, standardın izin vermediği değerler"),
                    kind: "negative",
                    steps: vec![step(
                        say!(l, "Enter each value from the case table, or supply the product with data containing it.", "Durum tablosundaki her değeri girin veya ürüne bu değeri içeren veri verin."),
                        match self.open {
                            "" => say!(l, "The product does not treat the value as valid: it reports the value, continues to operate, and other data is not affected.", "Ürün değeri geçerli saymaz: bildirir, çalışmaya devam eder ve diğer veriler etkilenmez."),
                            known => known.to_string(),
                        },
                    )],
                    cases: Some(Cases {
                        columns: vec![say!(l, "Value", "Değer"), say!(l, "Reason it is invalid", "Neden geçersiz")],
                        rows: broken,
                    }),
                    ..Default::default()
                },
            ));
        }
        out
    }

    // ------------------------------------------------------------ pictures

    /// Compare what the product draws with the pictures of a table.
    fn symbols(&self, i: &Item, t: &Table) -> Vec<Designed> {
        let l = self.lang;
        let drawn: Vec<usize> = (0..t.rows.len())
            .filter(|n| !t.rows[*n].pictures.is_empty())
            .collect();
        let cols: Vec<usize> = {
            let its: BTreeSet<usize> = drawn
                .iter()
                .flat_map(|n| t.rows[*n].pictures.iter().map(|p| p.0))
                .collect();
            its.into_iter()
                .filter(|c| t.columns.get(*c).is_some_and(|c| c.role != Role::Skip))
                .collect()
        };
        let several = cols.len() > 1;
        let title_of = |r: &tables::Row| {
            let named = t.name_of(r);
            let first = || {
                r.cells
                    .iter()
                    .map(|c| line(c))
                    .find(|c| !c.is_empty())
                    .unwrap_or_default()
            };
            line(&if named.is_empty() { first() } else { named })
        };
        // drawing rules and explanations that stand with the name
        let told = |r: &tables::Row| {
            t.at(Role::Name)
                .or(t.at(Role::Description))
                .map(|c| about(&r.cells[c]))
                .unwrap_or_default()
        };
        // what is written with a picture: a code, a size
        let written = drawn.iter().any(|n| {
            t.rows[*n]
                .pictures
                .iter()
                .any(|p| !t.rows[*n].cells[p.0].trim().is_empty())
        });
        let mut out = vec![];
        for (label, rows) in groups(t, &drawn, PICTURES, PAGES) {
            let mut cases: Vec<Vec<String>> = vec![];
            let mut pages: BTreeMap<u32, (f32, f32)> = BTreeMap::new();
            let mut before = String::new();
            let explained = rows.iter().any(|n| !told(&t.rows[*n]).1.is_empty());
            for n in &rows {
                let r = &t.rows[*n];
                let its: BTreeSet<usize> = r
                    .pictures
                    .iter()
                    .map(|p| p.0)
                    .filter(|c| cols.contains(c))
                    .collect();
                let (name, mut text) = told(r);
                let name = if name.is_empty() { title_of(r) } else { name };
                // the same text stands with each form of a symbol: once is enough
                if text == before {
                    text.clear();
                } else {
                    before = text.clone();
                }
                for c in its {
                    let mut row = vec![clip(&name, 200)];
                    if several {
                        row.push(line(&t.columns[c].name));
                    }
                    if written {
                        row.push(clip(&line(&r.cells[c]), 200));
                    }
                    if explained {
                        row.push(clip(&std::mem::take(&mut text), 1500));
                    }
                    row.push(r.page.to_string());
                    cases.push(row);
                }
                let y = pages.entry(r.page).or_insert((r.y.0, r.y.1));
                *y = (y.0.min(r.y.0), y.1.max(r.y.1));
            }
            let mut columns = vec![say!(l, "Symbol", "Sembol")];
            if several {
                columns.push(say!(l, "Form", "Biçim"));
            }
            if written {
                columns.push(say!(l, "Accompanying text", "Yanında yazan"));
            }
            if explained {
                columns.push(say!(
                    l,
                    "Description in the standard",
                    "Standardın açıklaması"
                ));
            }
            columns.push(say!(l, "Page", "Sayfa"));
            let pictures: Vec<Crop> = pages
                .iter()
                .filter(|(p, _)| **p > 0)
                .map(|(p, y)| Crop {
                    page: *p,
                    place: [0.0, (y.0 - 3.0).max(0.0), 10_000.0, y.1 + 3.0],
                })
                .collect();
            let title = say!(
                l,
                "\"{}\" matches the standard",
                "\"{}\" standarttaki gibi görünüyor",
                self.name(i)
            );
            out.push(self.make(
                i,
                &format!("pictures|{label}"),
                Said {
                    title: match label.is_empty() {
                        true => title,
                        false => format!("{title} ({label})"),
                    },
                    scenario: say!(
                        l,
                        "Visual comparison of {} symbols with the standard",
                        "{} çizimin standartla karşılaştırılması",
                        cases.len()
                    ),
                    steps: self.picture_steps(explained),
                    page: t.rows[rows[0]].page,
                    cases: Some(Cases {
                        columns,
                        rows: cases,
                    }),
                    pictures,
                    ..Default::default()
                },
            ));
        }
        out
    }

    fn picture_steps(&self, explained: bool) -> Vec<TestStep> {
        let l = self.lang;
        let same = say!(l, "It matches the picture in the standard in shape, colours, line styles, proportions and text placement.", "Standarttaki resimle aynı görünür: biçim, renkler, çizgi türleri, oranlar ve metinlerin yeri.");
        let mut out = vec![];
        if self.has(Way::Creates) {
            out.push(step(
                say!(
                    l,
                    "Create each case in the product.",
                    "Her durumu üründe oluşturun."
                ),
                say!(l, "Each case can be created.", "Her durum oluşturulabilir."),
            ));
        }
        out.push(step(
            say!(
                l,
                "Display each case in the product and compare it with the picture in the standard.",
                "Her durumu üründe gösterin ve standarttaki resimle karşılaştırın."
            ),
            same.clone(),
        ));
        if explained {
            out.push(step(
                say!(l, "Check each case against its description in the standard: placement, size, orientation and meaning.", "Her durumu standardın açıklamasıyla karşılaştırın: yerleştirme, boyut, yön ve anlam."),
                say!(l, "The product behaves as described.", "Ürün metinde yazanı yapar."),
            ));
        }
        if self.has(Way::Writes) {
            out.push(step(
                say!(
                    l,
                    "Print or export the view and repeat the comparison.",
                    "Görünümü yazdırın veya dışa aktarın ve yeniden karşılaştırın."
                ),
                same,
            ));
        }
        out
    }

    fn figure(&self, i: &Item) -> Designed {
        let l = self.lang;
        self.make(
            i,
            "picture",
            Said {
                title: say!(
                    l,
                    "\"{}\" matches the figure",
                    "\"{}\" şekildeki gibi gösteriliyor",
                    self.name(i)
                ),
                scenario: say!(
                    l,
                    "Visual comparison with the figure in the standard",
                    "Standarttaki şekille karşılaştırma"
                ),
                priority: "Medium",
                steps: self.picture_steps(false),
                pictures: i
                    .place
                    .map(|place| Crop {
                        page: i.page,
                        place,
                    })
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        )
    }

    // ------------------------------------------------------------ fields

    /// Fields at the ends of what they may hold, and beyond.
    fn fields(&self, i: &Item, t: &Table) -> Vec<Designed> {
        let l = self.lang;
        let its = fields_of(t);
        let known = its.iter().filter(|f| f.known()).count();
        if known == 0 || known * 4 < its.len() {
            return vec![];
        }
        let (mut good, mut bad): (Vec<Vec<String>>, Vec<Vec<String>>) = (vec![], vec![]);
        for f in &its {
            let mut ok = |v: String, why: String| good.push(vec![f.name.clone(), v, why]);
            let mut no = |v: String, why: String| bad.push(vec![f.name.clone(), v, why]);
            let chars = |n: usize| sample(f.form, n, l);
            if let Some((min, max)) = f.length {
                let min = min.max(1);
                if min < max {
                    ok(
                        chars(min),
                        say!(l, "Minimum length: {}", "En kısa: {}", min),
                    );
                }
                ok(
                    chars(max),
                    say!(l, "Maximum length: {}", "En uzun: {}", max),
                );
                no(
                    chars(max + 1),
                    say!(
                        l,
                        "One character too long ({} instead of {})",
                        "Bir karakter uzun ({} yerine {})",
                        max + 1,
                        max
                    ),
                );
                if min > 1 {
                    no(
                        chars(min - 1),
                        say!(
                            l,
                            "One character too short ({} instead of {})",
                            "Bir karakter kısa ({} yerine {})",
                            min - 1,
                            min
                        ),
                    );
                }
            }
            let digits = |v: f64, d: usize| format!("{v:.d$}");
            let (lo, hi) = (f.min, f.max);
            for (v, d, down) in [(lo, f.decimals, true), (hi, f.decimals, false)] {
                let Some(v) = v else { continue };
                let step = 10f64.powi(-(d as i32));
                let (a, b) = match down {
                    true => (
                        say!(l, "Minimum value", "En düşük"),
                        say!(l, "Below the minimum", "En düşüğün altında"),
                    ),
                    false => (
                        say!(l, "Maximum value", "En yüksek"),
                        say!(l, "Above the maximum", "En yükseğin üstünde"),
                    ),
                };
                ok(digits(v, d), a);
                no(digits(if down { v - step } else { v + step }, d), b);
            }
            match f.form {
                Form::Digits => no(
                    "12A4".into(),
                    say!(l, "Letter in a numeric field", "Sayı içinde harf"),
                ),
                Form::Letters => no(
                    "AB3D".into(),
                    say!(l, "Digit in an alphabetic field", "Harfler arasında rakam"),
                ),
                _ => {}
            }
            let nothing = || say!(l, "(empty)", "(boş)");
            match f.required {
                Some(true) => no(nothing(), say!(l, "Mandatory field", "Zorunludur")),
                Some(false) => ok(nothing(), say!(l, "Optional field", "İsteğe bağlıdır")),
                None => {}
            }
        }
        let columns =
            |last: String| vec![say!(l, "Field", "Alan"), say!(l, "Value", "Değer"), last];
        let mut out = vec![];
        if !good.is_empty() {
            for (n, rows) in good.chunks(100).enumerate() {
                out.push(self.make(
                    i,
                    &format!("fields|{n}"),
                    Said {
                        title: parted(say!(l, "fields of \"{}\" accept their minimum and maximum lengths and values", "\"{}\" alanları en kısa, en uzun ve uç değerleri kabul ediyor", self.name(i)), n, good.len() > 100),
                        scenario: say!(l, "Boundary values of each field", "Her alanın alabileceği uç değerler"),
                        kind: "edge",
                        steps: vec![step(
                            say!(l, "Enter the value from the case table in each field, or supply the product with data containing it.", "Her alanı durum tablosundaki değerle doldurun veya ürüne bu değeri içeren veri verin."),
                            say!(l, "The product accepts the value and stores it unchanged.", "Ürün değeri kabul eder ve değiştirmeden saklar."),
                        )],
                        cases: Some(Cases { columns: columns(say!(l, "Reason it is valid", "Neden geçerli")), rows: rows.to_vec() }),
                        ..Default::default()
                    },
                ));
            }
        }
        for (n, rows) in bad.chunks(100).enumerate() {
            out.push(self.make(
                i,
                &format!("fields-wrong|{n}"),
                Said {
                    title: parted(say!(l, "fields of \"{}\" reject values that are too long, of the wrong type or missing", "\"{}\" alanları çok uzun, yanlış türde veya eksik değerleri reddediyor", self.name(i)), n, bad.len() > 100),
                    scenario: say!(l, "Values just outside the limits of each field", "Her alanın sınırlarının hemen dışındaki değerler"),
                    kind: "negative",
                    steps: vec![step(
                        say!(l, "Enter the value from the case table in each field, or supply the product with data containing it.", "Her alanı durum tablosundaki değerle doldurun veya ürüne bu değeri içeren veri verin."),
                        say!(l, "The product rejects the value, identifies the field and does not truncate the value silently.", "Ürün değeri kabul etmez, alanı belirtir ve değeri sessizce kısaltmaz."),
                    )],
                    cases: Some(Cases { columns: columns(say!(l, "Reason it is invalid", "Neden geçersiz")), rows: rows.to_vec() }),
                    ..Default::default()
                },
            ));
        }
        if (self.has(Way::Writes) || self.has(Way::Reads))
            && its.len() > 1
            && i.content == Content::Fields
        {
            let rows = its
                .iter()
                .enumerate()
                .map(|(n, f)| vec![(n + 1).to_string(), f.name.clone()]);
            out.push(self.make(
                i,
                "order",
                Said {
                    title: say!(l, "fields of \"{}\" are in the specified order", "\"{}\" alanları standarttaki sırada", self.name(i)),
                    scenario: say!(l, "Order of all fields", "Tüm alanların sırası"),
                    steps: vec![step(
                        say!(l, "Have the product write data with all fields; then supply it with data in which two fields are swapped.", "Ürünün tüm alanları içeren veri yazmasını sağlayın; ardından iki alanın yer değiştirdiği bir veriyi ürüne verin."),
                        say!(l, "The product writes the fields in the order given in the case table and reports the data with the wrong order.", "Ürün alanları durum tablosundaki sırada yazar ve sırası yanlış veriyi bildirir."),
                    )],
                    cases: Some(Cases { columns: vec![say!(l, "Position", "Sıra"), say!(l, "Field", "Alan")], rows: rows.collect() }),
                    ..Default::default()
                },
            ));
        }
        out
    }

    /// A table that gives the length of each field for several kinds of data: "20", "-" for none.
    fn lengths(&self, i: &Item, t: &Table) -> Vec<Designed> {
        let l = self.lang;
        let its = lengths_of(i, t);
        if its.is_empty() {
            return vec![];
        }
        let (mut good, mut bad): (Vec<Vec<String>>, Vec<Vec<String>>) = (vec![], vec![]);
        for x in &its {
            for (n, of) in &x.by_length {
                let of = of.join(", ");
                good.push(vec![
                    x.name.clone(),
                    of.clone(),
                    sample(Form::Any, *n, l),
                    say!(l, "Maximum length: {}", "En uzun: {}", n),
                ]);
                bad.push(vec![
                    x.name.clone(),
                    of,
                    sample(Form::Any, n + 1, l),
                    say!(
                        l,
                        "One character too long ({} instead of {})",
                        "Bir karakter uzun ({} yerine {})",
                        n + 1,
                        n
                    ),
                ]);
            }
            if !x.none.is_empty() {
                bad.push(vec![
                    x.name.clone(),
                    x.none.join(", "),
                    sample(Form::Any, 1, l),
                    say!(
                        l,
                        "The standard does not define this field here",
                        "Standartta burada böyle bir alan yok"
                    ),
                ]);
            }
        }
        let columns = |last: String| {
            vec![
                say!(l, "Field", "Alan"),
                say!(l, "For", "Tür"),
                say!(l, "Value", "Değer"),
                last,
            ]
        };
        let one = |what: &str,
                   title: String,
                   kind: &'static str,
                   expected: String,
                   last: String,
                   rows: Vec<Vec<String>>| {
            let several = rows.len() > 100;
            let parts: Vec<Vec<Vec<String>>> = rows.chunks(100).map(<[_]>::to_vec).collect();
            let made = parts.into_iter().enumerate().map(|(n, rows)| {
                self.make(
                    i,
                    &format!("{what}|{n}"),
                    Said {
                        title: parted(title.clone(), n, several),
                        scenario: say!(l, "Length of each field for each type of data", "Her veri türü için her alanın uzunluğu"),
                        kind,
                        steps: vec![step(
                            say!(l, "Enter the value from the case table in the field for the specified type of data.", "Alanı, belirtilen veri türü için durum tablosundaki değerle doldurun."),
                            expected.clone(),
                        )],
                        cases: Some(Cases { columns: columns(last.clone()), rows }),
                        ..Default::default()
                    },
                )
            });
            made.collect::<Vec<_>>()
        };
        let mut out = one(
            "fields",
            say!(
                l,
                "fields of \"{}\" accept their maximum length",
                "\"{}\" alanları en uzun değerleri kabul ediyor",
                self.name(i)
            ),
            "edge",
            say!(
                l,
                "The product accepts the value and displays or sends it in full.",
                "Ürün değeri kabul eder ve tamamını gösterir veya gönderir."
            ),
            say!(l, "Reason it is valid", "Neden geçerli"),
            good,
        );
        out.extend(one(
            "fields-wrong",
            say!(
                l,
                "fields of \"{}\" reject values that are too long",
                "\"{}\" alanları çok uzun değerleri reddediyor",
                self.name(i)
            ),
            "negative",
            say!(
                l,
                "The product rejects the value or indicates that only part of it is shown.",
                "Ürün değeri kabul etmez veya yalnızca bir bölümünü gösterdiğini belirtir."
            ),
            say!(l, "Reason it is invalid", "Neden geçersiz"),
            bad,
        ));
        out
    }

    // ------------------------------------------------------------ other tables

    /// A table that is neither codes nor fields: the product agrees with each row.
    fn rows(&self, i: &Item, t: &Table) -> Vec<Designed> {
        let l = self.lang;
        let used: Vec<usize> = (0..t.columns.len())
            .filter(|c| !matches!(t.columns[*c].role, Role::Skip))
            .take(14)
            .collect();
        let rows: Vec<usize> = (0..t.rows.len())
            .filter(|n| t.rows[*n].cells.iter().any(|c| !c.trim().is_empty()))
            .collect();
        let make = |(label, rows): (String, Vec<usize>)| {
            let cases = rows.iter().map(|n| {
                used.iter()
                    .map(|c| clip(&line(&t.rows[*n].cells[*c]), 400))
                    .collect()
            });
            let title = say!(
                l,
                "the product complies with \"{}\"",
                "ürün \"{}\" ile uyumlu",
                self.name(i)
            );
            self.make(
                i,
                &format!("rows|{label}"),
                Said {
                    title: match label.is_empty() {
                        true => title,
                        false => format!("{title} ({label})"),
                    },
                    scenario: say!(l, "Each row of the table", "Tablonun her satırı"),
                    steps: vec![step(
                        say!(
                            l,
                            "Check the product against each row of the case table.",
                            "Ürünü durum tablosunun her satırıyla karşılaştırın."
                        ),
                        say!(
                            l,
                            "The product behaves as specified in the row.",
                            "Ürün satırda yazanı yapar."
                        ),
                    )],
                    page: t.rows[rows[0]].page,
                    cases: Some(Cases {
                        columns: used.iter().map(|c| t.columns[*c].name.clone()).collect(),
                        rows: cases.collect(),
                    }),
                    ..Default::default()
                },
            )
        };
        groups(t, &rows, VALUES, usize::MAX)
            .into_iter()
            .map(make)
            .collect()
    }

    /// Fields that are used together, such as the parts of a code: each pair of their values once.
    fn combined(&self, i: &Item, f: &[Parts]) -> Vec<Designed> {
        let l = self.lang;
        let counts: Vec<usize> = f.iter().map(|f| f.values.len()).collect();
        let rows = pairs(&counts);
        let every: usize = counts.iter().product();
        let columns: Vec<String> = f.iter().map(|f| f.name.clone()).collect();
        let cell = |(c, v): (usize, &usize)| {
            let (code, name) = &f[c].values[*v];
            format!("{code} ({name})")
        };
        let cases = rows
            .iter()
            .map(|r| r.iter().enumerate().map(cell).collect())
            .collect();
        vec![self.make(
            i,
            "combined",
            Said {
                title: say!(l, "combinations of the values of \"{}\" are supported", "\"{}\" değerleri birlikte çalışıyor", self.name(i)),
                scenario: say!(
                    l,
                    "Pairwise coverage: every pair of values of two fields occurs at least once, {} cases instead of {} combinations",
                    "İki alanın her değer çifti en az bir kez yer alır: {1} kombinasyon yerine {0} durum",
                    rows.len(),
                    every
                ),
                steps: self.value_steps(),
                cases: Some(Cases { columns, rows: cases }),
                ..Default::default()
            },
        )]
    }

    // ------------------------------------------------------------ written rules

    /// The numbers in the rules of a clause: at, just inside and just outside each of them.
    fn limits(&self, i: &Item, rules: &[&Rule]) -> Vec<Designed> {
        let l = self.lang;
        let mut rows: Vec<Vec<String>> = vec![];
        let mut told: Vec<String> = vec![];
        let mut strongest = Strength::May;
        for r in rules {
            let its = limits_of(&r.text);
            if its.is_empty() {
                continue;
            }
            strongest = strongest.max(r.strength);
            told.push(line(&r.text));
            let n = told.len().to_string();
            for x in its {
                let show = |v: f64| format!("{v:.*}{}", x.decimals, x.unit_text());
                let step = 10f64.powi(-(x.decimals as i32));
                let (yes, no) = (
                    say!(l, "Allowed", "İzinli"),
                    say!(l, "Not allowed", "İzinsiz"),
                );
                for (v, inclusive, out) in [(x.low, x.low_in, -step), (x.high, x.high_in, step)] {
                    let Some(v) = v else { continue };
                    let at = if inclusive { &yes } else { &no };
                    rows.push(vec![
                        n.clone(),
                        show(v + out),
                        say!(l, "Just outside", "Hemen dışında"),
                        no.clone(),
                    ]);
                    rows.push(vec![
                        n.clone(),
                        show(v),
                        say!(l, "At the limit", "Sınırda"),
                        at.clone(),
                    ]);
                    rows.push(vec![
                        n.clone(),
                        show(v - out),
                        say!(l, "Just inside", "Hemen içinde"),
                        yes.clone(),
                    ]);
                }
            }
        }
        if rows.is_empty() {
            return vec![];
        }
        let rules: Vec<String> = told
            .iter()
            .enumerate()
            .map(|(n, t)| format!("{}. {t}", n + 1))
            .collect();
        vec![self.make(
            i,
            "limits",
            Said {
                title: say!(l, "limits of \"{}\" are met", "\"{}\" sınırlarına uyuluyor", self.name(i)),
                scenario: say!(l, "Boundary values: at, just inside and just outside each limit", "Her sınırın üzerinde, hemen içinde ve hemen dışında değerler"),
                kind: "edge",
                priority: priority(strongest),
                preconditions: format!("{}\n{}", say!(l, "Rules of the standard:", "Standardın kuralları:"), rules.join("\n")),
                steps: vec![step(
                    say!(l, "Set the quantity that the rule limits to each value from the case table. If the product itself determines the quantity, measure it instead.", "Kuralın konusunu durum tablosundaki her değere getirin. Ürünün kendi belirlediği bir büyüklük ise bunun yerine ölçülür."),
                    say!(l, "The product accepts the values marked as allowed and rejects or reports the others. A measured value is within the limit.", "Ürün izinli değerleri kabul eder, diğerlerini reddeder veya bildirir. Ölçülen değer sınırın içindedir."),
                )],
                cases: Some(Cases {
                    columns: vec![say!(l, "Rule", "Kural"), say!(l, "Value", "Değer"), say!(l, "Position", "Yeri"), say!(l, "Expected", "Beklenen")],
                    rows,
                }),
                ..Default::default()
            },
        )]
    }

    /// The steps in a text: in order, and with steps left out or swapped.
    fn procedure(&self, i: &Item) -> Vec<Designed> {
        let l = self.lang;
        if i.content != Content::Procedure {
            return vec![];
        }
        let its = steps_in(&i.text);
        if its.len() < 2 {
            return vec![];
        }
        let short: Vec<String> = its.iter().map(|s| clip(s, 100)).collect();
        let done = say!(
            l,
            "The step is completed as described in the standard.",
            "Adım, standartta anlatıldığı gibi tamamlanır."
        );
        let mut rows: Vec<Vec<String>> = vec![];
        for (n, s) in short.iter().enumerate().take(10) {
            rows.push(vec![
                say!(l, "Step {} omitted", "{}. adım atlanır", n + 1),
                s.clone(),
            ]);
        }
        for n in 0..short.len().saturating_sub(1).min(9) {
            rows.push(vec![
                say!(
                    l,
                    "Steps {} and {} swapped",
                    "{}. ve {}. adımlar yer değiştirir",
                    n + 1,
                    n + 2
                ),
                format!("{} / {}", short[n + 1], short[n]),
            ]);
        }
        vec![
            self.make(
                i,
                "steps",
                Said {
                    title: say!(l, "\"{}\" is performed in the specified order", "\"{}\" standarttaki sırayla yürütülüyor", self.name(i)),
                    scenario: say!(l, "All {} steps in sequence", "Sırayla {} adımın tümü", its.len()),
                    steps: its.iter().map(|s| step(clip(s, 1000), done.clone())).collect(),
                    ..Default::default()
                },
            ),
            self.make(
                i,
                "steps-wrong",
                Said {
                    title: say!(l, "\"{}\": omitted or misordered steps are detected", "\"{}\": atlanan veya sırası değişen adımlar fark ediliyor", self.name(i)),
                    scenario: say!(l, "Each step omitted once, and each pair of consecutive steps swapped", "Her adım bir kez atlanır, her iki adım yer değiştirir"),
                    kind: "negative",
                    steps: vec![step(
                        say!(l, "Perform the procedure with the deviation given in each case.", "Yordamı her durumdaki değişiklikle yürütün."),
                        say!(l, "The product stops or reports the deviation and does not remain in an undefined state.", "Ürün devam etmez veya eksik olanı bildirir. Tanımsız bir durumda kalmaz."),
                    )],
                    cases: Some(Cases { columns: vec![say!(l, "Deviation", "Değişiklik"), say!(l, "Step", "Adım")], rows }),
                    ..Default::default()
                },
            ),
        ]
    }

    /// Rules with conditions: every way they can hold together.
    fn conditions(&self, i: &Item, rules: &[(usize, &Rule)]) -> Vec<Designed> {
        let l = self.lang;
        let mut out = vec![];
        for (n, r) in rules.iter().copied() {
            let ifs = conditions_in(&r.text);
            if ifs.is_empty() {
                out.extend(self.template(i, r, n));
                continue;
            }
            if let [one] = &ifs[..] {
                out.push(self.condition(i, r, n, one));
                continue;
            }
            let counts = vec![2usize; ifs.len()];
            let rows = match ifs.len() {
                1..=3 => every(&counts),
                _ => pairs(&counts),
            };
            let (yes, no) = (say!(l, "Yes", "Evet"), say!(l, "No", "Hayır"));
            let cases = rows.iter().map(|x| {
                let mut row: Vec<String> = x
                    .iter()
                    .map(|v| if *v == 0 { yes.clone() } else { no.clone() })
                    .collect();
                row.push(match x.iter().all(|v| *v == 0) {
                    true => say!(l, "The rule applies", "Kural geçerli"),
                    false => say!(
                        l,
                        "To be determined from the text of the rule",
                        "Kuralın metniyle kontrol edilmeli"
                    ),
                });
                row
            });
            let mut columns: Vec<String> = ifs.iter().map(|c| clip(c, 120)).collect();
            columns.push(say!(l, "Expected", "Beklenen"));
            out.push(self.make(
                i,
                &format!("conditions|{n}"),
                Said {
                    title: say!(
                        l,
                        "{} (conditions)",
                        "{} (koşullar)",
                        clip(&line(&r.text), 110)
                    ),
                    scenario: say!(
                        l,
                        "Decision table: the conditions of the rule met and not met",
                        "Kuralın koşulları: sağlanan ve sağlanmayan"
                    ),
                    priority: priority(r.strength),
                    preconditions: self.rule_text(r),
                    steps: vec![step(
                        say!(
                            l,
                            "Create the situation given in each case.",
                            "Ürünü durum tablosundaki her duruma getirin."
                        ),
                        say!(
                            l,
                            "The product applies the rule if and only if its conditions are met.",
                            "Ürün, koşulları sağlandığında kurala uyar; yalnızca o zaman."
                        ),
                    )],
                    cases: Some(Cases {
                        columns,
                        rows: cases.collect(),
                    }),
                    ..Default::default()
                },
            ));
        }
        out
    }

    /// A rule with one condition: once it holds, once it does not.
    fn condition(&self, i: &Item, r: &Rule, n: usize, when: &str) -> Designed {
        let l = self.lang;
        self.make(
            i,
            &format!("conditions|{n}"),
            Said {
                title: clip(&line(&r.text), 110),
                scenario: say!(
                    l,
                    "The rule with its condition met and not met",
                    "Kural: koşulu sağlandığında ve sağlanmadığında"
                ),
                priority: priority(r.strength),
                preconditions: self.rule_text(r),
                steps: vec![
                    step(
                        say!(l, "Create the condition: {}", "Koşulu sağlayın: {}", when),
                        line(&r.text),
                    ),
                    step(
                        say!(
                            l,
                            "Create a situation in which the condition is not met: {}",
                            "Koşulun sağlanmadığı bir durum oluşturun: {}",
                            when
                        ),
                        say!(
                            l,
                            "The product does not apply the rule.",
                            "Ürün kuralı uygulamaz."
                        ),
                    ),
                ],
                ..Default::default()
            },
        )
    }

    fn rule_text(&self, r: &Rule) -> String {
        format!(
            "{} {}",
            say!(self.lang, "Rule of the standard:", "Standardın kuralı:"),
            line(&r.text)
        )
    }

    /// The tests the standard itself gives for a clause.
    fn given(&self, i: &Item) -> Vec<Designed> {
        let l = self.lang;
        let rules = self.rules(i);
        let its = self.given.get(&i.number).filter(|_| !rules.is_empty());
        let its = its.map_or(&[][..], Vec::as_slice);
        let strength = rules.iter().map(|r| r.strength).max();
        let mut out = vec![];
        for (n, g) in its.iter().enumerate() {
            let title = match g.aim.is_empty() {
                true => say!(
                    l,
                    "test method of the standard: {}",
                    "standardın test yöntemi: {}",
                    self.name(i)
                ),
                false => clip(&g.aim, 110),
            };
            // "Check that X": X is what has to be seen
            let mut steps: Vec<TestStep> = vec![];
            for s in &g.steps {
                let seen = checks::seen(s);
                let done = || {
                    say!(
                        l,
                        "The step is completed as described in the standard.",
                        "Adım, standartta anlatıldığı gibi tamamlanır."
                    )
                };
                steps.push(step(clip(s, 1000), seen.unwrap_or_else(done)));
            }
            let judged = g.result.join("\n");
            let scenario = match judged.is_empty() {
                true => say!(
                    l,
                    "From the test method that the standard gives for this clause",
                    "Standardın bu madde için verdiği test yönteminden"
                ),
                false => say!(
                    l,
                    "Assessment according to the standard: {}",
                    "Standarda göre değerlendirme: {}",
                    clip(&judged, 800)
                ),
            };
            let mut before = g.before.clone();
            before.extend(rules.iter().map(|r| self.rule_text(r)));
            out.push(self.make(
                i,
                &format!("given|{}", n + 1),
                Said {
                    title: parted(title, n, its.len() > 1),
                    scenario,
                    priority: priority(strength.unwrap_or(Strength::Should)),
                    preconditions: clip(&before.join("\n"), 3000),
                    steps,
                    ..Default::default()
                },
            ));
        }
        out
    }

    fn templates(&self, i: &Item, rules: &[(usize, &Rule)]) -> Vec<Designed> {
        let one = |(n, r): &(usize, &Rule)| self.template(i, r, *n);
        rules.iter().flat_map(one).collect()
    }

    /// The rules in the cells of a table, as the cases of one test.
    fn table_rules(&self, i: &Item, rules: &[(usize, &Rule)]) -> Vec<Designed> {
        let l = self.lang;
        let mut out = vec![];
        for (n, its) in rules.chunks(VALUES).enumerate() {
            let title = say!(
                l,
                "rules stated in \"{}\" are met",
                "\"{}\" içindeki kurallara uyuluyor",
                self.name(i)
            );
            let rows = its
                .iter()
                .map(|(_, r)| vec![line(&r.text), self.force(r.strength)]);
            out.push(self.make(
                i,
                &match n {
                    0 => "rule|table".to_string(),
                    n => format!("rule|table|{}", n + 1),
                },
                Said {
                    title: parted(title, n, rules.len() > VALUES),
                    scenario: say!(l, "Rules in the descriptions of the table", "Tablodaki açıklamalarda yer alan kurallar"),
                    priority: priority(its.iter().map(|r| r.1.strength).max().unwrap_or(Strength::Should)),
                    steps: vec![
                        step(
                            say!(l, "For each case, prepare data for the element that the rule names, once as the rule says and once against it.", "Her durum için kuralın adını verdiği öğeye ait veriyi hazırlayın: bir kez kurala uygun, bir kez aykırı."),
                            say!(l, "Both data sets exist.", "İki veri kümesi de hazırdır."),
                        ),
                        step(
                            say!(l, "Process both with the product.", "İkisini de ürünle işleyin."),
                            say!(l, "The data that follows the rule is accepted, the other is rejected or reported.", "Kurala uygun veri kabul edilir, diğeri reddedilir veya bildirilir."),
                        ),
                    ],
                    cases: Some(Cases {
                        columns: vec![say!(l, "Rule", "Kural"), say!(l, "Strength", "Bağlayıcılık")],
                        rows: rows.collect(),
                    }),
                    ..Default::default()
                },
            ));
        }
        out
    }

    /// How binding a rule is, in words.
    pub fn force(&self, s: Strength) -> String {
        let l = self.lang;
        match s {
            Strength::Must => say!(l, "Mandatory", "Zorunlu"),
            Strength::Should => say!(l, "Recommended", "Tavsiye"),
            Strength::May => say!(l, "Optional", "İsteğe bağlı"),
        }
    }

    /// A rule that is met and not broken. The concrete steps are for the reviewer to add.
    fn template(&self, i: &Item, r: &Rule, n: usize) -> Vec<Designed> {
        let l = self.lang;
        let short = clip(&line(&r.text), 110);
        let note = say!(
            l,
            "Template: add the product-specific steps",
            "Şablon: ürüne özel adımları ekleyin"
        );
        vec![
            self.make(
                i,
                &format!("rule|{n}|met"),
                Said {
                    title: short.clone(),
                    scenario: note.clone(),
                    priority: priority(r.strength),
                    preconditions: self.rule_text(r),
                    steps: vec![
                        step(
                            say!(l, "Create the situation that the rule refers to.", "Ürünü kuralın konu ettiği duruma getirin."),
                            say!(l, "The situation exists.", "Durum sağlanır."),
                        ),
                        step(
                            say!(l, "Use the function that the rule refers to.", "Kuralın konu ettiği işlevi kullanın."),
                            line(&r.text),
                        ),
                    ],
                    ..Default::default()
                },
            ),
            self.make(
                i,
                &format!("rule|{n}|broken"),
                Said {
                    title: say!(l, "violation is prevented: {}", "ihlal önleniyor: {}", short),
                    scenario: note,
                    kind: "negative",
                    priority: priority(r.strength),
                    preconditions: self.rule_text(r),
                    steps: vec![step(
                        say!(l, "Attempt to use the product in a way that violates the rule, or remove a precondition of the rule.", "Ürünü kuralı ihlal edecek biçimde kullanmayı deneyin veya kuralın gerektirdiği şeyi kaldırın."),
                        say!(l, "The product prevents or reports the violation and produces no output that violates the rule.", "Ürün buna izin vermez veya bildirir ve kuralı ihlal eden bir çıktı üretmez."),
                    )],
                    ..Default::default()
                },
            ),
        ]
    }
}

fn parted(t: String, n: usize, several: bool) -> String {
    match several {
        true => format!("{t} ({})", n + 1),
        false => t,
    }
}

// ---------------------------------------------------------------- groups of rows

/// The rows of a table in groups of at most `most` rows and `pages` pages, each with its name:
/// by the headings inside the table, by a hierarchy ("WAR.GRD.UNT"), else in order.
pub fn groups(t: &Table, rows: &[usize], most: usize, pages: usize) -> Vec<(String, Vec<usize>)> {
    if rows.is_empty() {
        return vec![];
    }
    let page_count = |r: &[usize]| {
        r.iter()
            .map(|n| t.rows[*n].page)
            .collect::<BTreeSet<_>>()
            .len()
    };
    let fits = |r: &[usize]| r.len() <= most && page_count(r) <= pages;
    if fits(rows) {
        return vec![(String::new(), rows.to_vec())];
    }
    let headed = rows
        .iter()
        .filter(|n| !t.rows[**n].group.is_empty())
        .count()
        * 10
        >= rows.len() * 9;
    let path = |n: usize| -> Vec<String> {
        let r = &t.rows[n];
        if headed {
            return vec![line(&r.group)];
        }
        let first = r
            .cells
            .iter()
            .map(|c| tables::bare(c))
            .find(|c| !c.is_empty())
            .unwrap_or_default();
        line(first.lines().next().unwrap_or_default())
            .split('.')
            .map(|p| p.trim().to_string())
            .collect()
    };
    let paths: BTreeMap<usize, Vec<String>> = rows.iter().map(|n| (*n, path(*n))).collect();
    let dotted = paths
        .values()
        .filter(|p| {
            p.len() > 1
                && p.iter()
                    .all(|x| !x.is_empty() && x.len() < 24 && !x.contains(' '))
        })
        .count();
    let mut out: Vec<(String, Vec<usize>)> = vec![];
    if headed || dotted * 10 >= rows.len() * 8 {
        split(&paths, rows, 0, &fits, &mut out);
    } else {
        out.push((String::new(), rows.to_vec()));
    }
    // small neighbours go together
    let mut joined: Vec<(Vec<String>, Vec<usize>)> = vec![];
    for (name, its) in out {
        match joined.last_mut() {
            Some((names, r)) if fits(&[r.as_slice(), its.as_slice()].concat()) => {
                r.extend(its);
                names.push(name);
            }
            _ => joined.push((vec![name], its)),
        }
    }
    let mut out = vec![];
    for (mut names, its) in joined {
        names.retain(|n| !n.is_empty());
        let name = match &names[..] {
            [] => String::new(),
            [one] => one.clone(),
            [first, .., last] => format!("{first} – {last}"),
        };
        if fits(&its) {
            out.push((name, its));
            continue;
        }
        // still too many: in order
        let mut part: Vec<usize> = vec![];
        let mut n = 0;
        let mut push = |part: &mut Vec<usize>| {
            n += 1;
            let label = if name.is_empty() {
                n.to_string()
            } else {
                format!("{name} {n}")
            };
            out.push((label, std::mem::take(part)));
        };
        for r in its {
            part.push(r);
            if !fits(&part) {
                part.pop();
                push(&mut part);
                part.push(r);
            }
        }
        push(&mut part);
    }
    out
}

fn split(
    paths: &BTreeMap<usize, Vec<String>>,
    rows: &[usize],
    deep: usize,
    fits: &dyn Fn(&[usize]) -> bool,
    out: &mut Vec<(String, Vec<usize>)>,
) {
    let mut parts: Vec<(String, Vec<usize>)> = vec![];
    for n in rows {
        let p = &paths[n];
        let name = p.get(..=deep).unwrap_or(p).join(".");
        match parts.last_mut() {
            Some((k, r)) if *k == name => r.push(*n),
            _ => parts.push((name, vec![*n])),
        }
    }
    let deeper = |r: &[usize]| r.iter().any(|n| paths[n].len() > deep + 1);
    for (name, r) in parts {
        match !fits(&r) && deeper(&r) {
            true => split(paths, &r, deep + 1, fits, out),
            false => out.push((name, r)),
        }
    }
}

// ---------------------------------------------------------------- values that are not allowed

/// Values the list does not have, made from those it has: (value, what is wrong with it).
pub fn not_listed(codes: &[String], l: Lang) -> Vec<Vec<String>> {
    let have: HashSet<&str> = codes.iter().map(String::as_str).collect();
    // the one with the fewest open places ("*" stands for any value)
    let Some(base) = codes
        .iter()
        .filter(|c| !c.is_empty())
        .min_by_key(|c| c.matches('*').count())
    else {
        return vec![];
    };
    if codes.iter().any(|c| c.chars().count() > 40) {
        return vec![];
    }
    let mut out: Vec<Vec<String>> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    let mut add = |v: String, why: String| {
        if !have.contains(v.as_str()) && seen.insert(v.clone()) {
            out.push(vec![v, why]);
        }
    };
    add(String::new(), say!(l, "Empty", "Boş"));
    let numbers: Option<Vec<i64>> = codes.iter().map(|c| c.parse().ok()).collect();
    if let Some(n) = numbers.filter(|n| n.len() > 1) {
        let wide = codes.iter().map(String::len).min().unwrap_or(1);
        let show = |v: i64| format!("{v:0wide$}");
        let (lo, hi) = (
            n.iter().min().copied().unwrap_or(0),
            n.iter().max().copied().unwrap_or(0),
        );
        add(
            show(lo - 1),
            say!(l, "One below the minimum", "En düşüğün bir altı"),
        );
        add(
            show(hi + 1),
            say!(l, "One above the maximum", "En yükseğin bir üstü"),
        );
        if let Some(gap) = (lo..hi).find(|v| !n.contains(v)) {
            add(
                show(gap),
                say!(l, "Not defined by the standard", "Standartta kullanılmıyor"),
            );
        }
        add(
            "A".into(),
            say!(l, "Letter instead of a number", "Sayı yerine harf"),
        );
        return out;
    }
    let signs: Vec<char> = base.chars().collect();
    let same = codes.iter().all(|c| c.chars().count() == signs.len());
    if signs.len() > 1 || same {
        let short: String = signs[..signs.len() - 1].iter().collect();
        add(
            short,
            say!(
                l,
                "One character too short: {}",
                "Bir karakter kısa: {}",
                base
            ),
        );
        add(
            format!("{base}{}", signs[signs.len() - 1]),
            say!(
                l,
                "One character too long: {}",
                "Bir karakter uzun: {}",
                base
            ),
        );
    }
    let low = base.to_lowercase();
    if low != *base {
        add(
            low,
            say!(
                l,
                "Lower case instead of upper case: {}",
                "Büyük harf yerine küçük harf: {}",
                base
            ),
        );
    }
    if same {
        for at in 0..signs.len().min(20) {
            let used: BTreeSet<char> = codes.iter().filter_map(|c| c.chars().nth(at)).collect();
            if used.contains(&'*') || signs[at] == '*' {
                continue;
            }
            let from = match signs[at] {
                c if c.is_ascii_digit() => "9876543210",
                _ => "ZYXWVUTSRQPONMLKJIHGFEDCBA",
            };
            let Some(new) = from.chars().find(|c| !used.contains(c)) else {
                continue;
            };
            let mut v = signs.clone();
            v[at] = new;
            add(
                v.iter().collect(),
                say!(
                    l,
                    "\"{}\" is not used at position {}",
                    "\"{}\", {}. konumda hiç kullanılmaz",
                    new,
                    at + 1
                ),
            );
        }
    }
    out
}

// ---------------------------------------------------------------- fields

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Digits,
    Letters,
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub form: Form,
    /// Characters: the fewest and the most
    pub length: Option<(usize, usize)>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub decimals: usize,
    pub required: Option<bool>,
}

impl Field {
    fn known(&self) -> bool {
        self.length.is_some()
            || self.min.is_some()
            || self.max.is_some()
            || self.required.is_some()
            || self.form != Form::Any
    }
}

fn number(t: &str) -> Option<(f64, usize)> {
    pattern!(ONE, r"[-+−]?\d+(?:[.,]\d+)?");
    let m = ONE.find(t)?.as_str().replace(',', ".").replace('−', "-");
    let d = m.split_once('.').map_or(0, |x| x.1.len());
    Some((m.parse().ok()?, d))
}

/// "20", "1-20", "max. 20", "20 characters", "AN..35", "6N"
fn length_of(t: &str) -> Option<(usize, usize)> {
    pattern!(RANGE, r"(\d{1,5})\s*(?:-|–|to|\.\.+|/|ile)\s*(\d{1,5})");
    pattern!(
        UP_TO,
        r"(?i)(?:max|up to|≤|\.\.|en (?:çok|fazla)|azami)\D{0,12}(\d{1,5})|(\d{1,5})\s*(?:max|or (?:less|fewer))"
    );
    pattern!(ONE, r"\d{1,5}");
    let n = |m: Option<regex::Match>| m.and_then(|m| m.as_str().parse::<usize>().ok());
    if let Some(c) = RANGE.captures(t) {
        let (a, b) = (n(c.get(1))?, n(c.get(2))?);
        return (a <= b && b > 0).then_some((a, b));
    }
    if let Some(c) = UP_TO.captures(t) {
        return n(c.get(1).or(c.get(2))).filter(|b| *b > 0).map(|b| (0, b));
    }
    n(ONE.find(t)).filter(|b| *b > 0).map(|b| (b, b))
}

fn form_of(t: &str) -> Form {
    pattern!(
        ANY,
        r"(?i)alpha\s*-?\s*num|\ban\b|text|string|free|karakter|metin|alfan[uü]m"
    );
    pattern!(
        DIGITS,
        r"(?i)\bnum(eric|ber)?\b|integer|\bint\b|digit|decimal|\bn\b|\d+n\b|\bn\.*\d+|sayı|rakam|nümerik"
    );
    pattern!(
        LETTERS,
        r"(?i)alpha(betic)?\b|letters?|\ba\b|\d+a\b|\ba\.*\d+|harf"
    );
    if ANY.is_match(t) {
        Form::Any
    } else if DIGITS.is_match(t) {
        Form::Digits
    } else if LETTERS.is_match(t) {
        Form::Letters
    } else {
        Form::Any
    }
}

/// "AN20", "N(5)", "varchar 35", "max 12 digits": a type with its length.
fn sized_type(t: &str) -> bool {
    pattern!(
        SIZED,
        r"(?i)^\W*(?:(?:an|a|n|x|ns|ans|char(?:acters?)?|varchar|string|text|num\w*|alpha\w*|int\w*|digits?|metin|sayı\w*)\W*(?:\d+|\.\.+\d+)|(?:max\w*|up to|≤)?\W*\d+(?:\s*(?:-|–|to|\.\.+)\s*\d+)?\s*(?:an|a|n|x|char\w*|digits?|letters?|num\w*|alpha\w*|karakter|hane)\b)"
    );
    t.chars().count() <= 40 && SIZED.is_match(t)
}

/// The fields a table describes.
pub fn fields_of(t: &Table) -> Vec<Field> {
    // "… maximum of 20 characters" in the description
    pattern!(
        SAID,
        r"(?i)(?:(?:max(?:imum)?|up to|at most|en (?:çok|fazla)|azami)\D{0,30}(\d{1,4})\s*-?\s*(?:alphanumeric |numeric )?(?:char|digit|letter|karakter|hane))|(?:(\d{1,4})\s*-?\s*(?:alphanumeric |numeric )?(?:char|digit|letter|karakter|hane)\w*)"
    );
    pattern!(
        YES,
        r"(?i)^\s*(m|r|y|yes|x|1|mandatory|required|always|zorunlu|evet|e)\s*$|\bmandatory\b|\brequired\b|zorunlu"
    );
    pattern!(
        NO,
        r"(?i)^\s*(o|n|no|0|c|optional|conditional|isteğe bağlı|opsiyonel|hayır|h)\s*$|\boptional\b|isteğe bağlı"
    );
    let cell =
        |r: &tables::Row, role: Role| t.at(role).map(|c| line(&r.cells[c])).unwrap_or_default();
    let mut out = vec![];
    for r in &t.rows {
        let name = t.name_of(r);
        let code = t.code_of(r);
        let name = match (code.is_empty(), name.is_empty()) {
            (false, false) if code != name && code.chars().count() < 12 => format!("{code} {name}"),
            (_, false) => name,
            _ => code,
        };
        if name.is_empty() {
            continue;
        }
        let (len, ty, about) = (
            cell(r, Role::Length),
            cell(r, Role::Type),
            cell(r, Role::Description),
        );
        let length = length_of(&len).or_else(|| match t.at(Role::Length) {
            Some(_) => None,
            None => {
                let in_type = sized_type(&ty).then(|| length_of(&ty)).flatten();
                in_type.or_else(|| {
                    let c = SAID.captures(&about)?;
                    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse().ok());
                    n(1).map(|b| (0, b)).or(n(2).map(|b: usize| (b, b)))
                })
            }
        });
        let (min, max) = (number(&cell(r, Role::Min)), number(&cell(r, Role::Max)));
        let must = cell(r, Role::Required);
        out.push(Field {
            name: clip(&line(&name), 120),
            form: match form_of(&ty) {
                _ if ty.chars().count() > 40 => Form::Any,
                Form::Any => form_of(&len),
                f => f,
            },
            length: length.filter(|(_, b)| *b < 10_000),
            min: min.map(|x| x.0),
            max: max.map(|x| x.0),
            decimals: min.iter().chain(&max).map(|x| x.1).max().unwrap_or(0),
            required: match (NO.is_match(&must), YES.is_match(&must)) {
                (true, _) => Some(false),
                (_, true) => Some(true),
                _ => None,
            },
        });
    }
    out
}

/// The lengths of a field: for which kinds of data each of them is, and where it does not exist.
#[derive(Debug, Clone, PartialEq)]
pub struct Lengths {
    pub name: String,
    pub by_length: BTreeMap<usize, Vec<String>>,
    pub none: Vec<String>,
}

/// The lengths in a table with one column for each kind of data.
pub fn lengths_of(i: &Item, t: &Table) -> Vec<Lengths> {
    pattern!(ABOUT, r"(?i)\blengths?\b|characters?\b|uzunlu|karakter");
    pattern!(CELL, r"^(\d{1,3})?[*A-Z]{0,2}[²³¹⁴⁵⁰*]?$|^[-–—]$");
    pattern!(LONG, r"^(\d{1,3})[²³¹⁴⁵⁰*]?$");
    if !ABOUT.is_match(&i.title) && !t.columns.iter().any(|c| ABOUT.is_match(&c.name)) {
        return vec![];
    }
    let small = |c: usize| {
        let cells: Vec<String> = t.rows.iter().map(|r| line(&r.cells[c])).collect();
        t.columns[c].role == Role::Other
            && cells.iter().filter(|x| CELL.is_match(x)).count() * 10 >= cells.len() * 9
            && cells.iter().any(|x| LONG.is_match(x))
    };
    let kinds: Vec<usize> = (0..t.columns.len()).filter(|c| small(*c)).collect();
    if kinds.len() < 2 {
        return vec![];
    }
    let mut out = vec![];
    for r in &t.rows {
        let (code, name) = (t.code_of(r), t.name_of(r));
        let mut x = Lengths {
            name: clip(&line(&format!("{code} {name}")), 120),
            by_length: BTreeMap::new(),
            none: vec![],
        };
        for c in &kinds {
            let cell = line(&r.cells[*c]);
            let kind = t.columns[*c].name.clone();
            if let Some(n) = LONG
                .captures(&cell)
                .and_then(|m| m[1].parse().ok())
                .filter(|n| *n > 0)
            {
                x.by_length.entry(n).or_default().push(kind);
            } else if matches!(cell.as_str(), "-" | "–" | "—") {
                x.none.push(kind);
            }
        }
        if !x.by_length.is_empty() {
            out.push(x);
        }
    }
    out
}

/// The name in a cell and the text that explains it: "BLOCK … Parameters: 1. Anchor points …".
fn about(cell: &str) -> (String, String) {
    let lines: Vec<&str> = cell
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let prose = |l: &&str| {
        l.chars().count() > 34
            && l.chars().filter(|c| c.is_lowercase()).count() * 2 > l.chars().count()
    };
    match lines.iter().position(prose) {
        Some(at) if at > 0 => {
            // a heading right before it belongs to the text
            let at = if at > 1 && lines[at - 1].ends_with(':') {
                at - 1
            } else {
                at
            };
            (lines[..at].join(" "), lines[at..].join(" "))
        }
        _ => (lines.join(" "), String::new()),
    }
}

/// A value of `n` characters.
fn sample(form: Form, n: usize, l: Lang) -> String {
    let from = match form {
        Form::Digits => "1234567890",
        Form::Letters => "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        Form::Any => "A1B2C3D4E5F6G7H8J9K0",
    };
    match (n, form) {
        (0..=40, _) => from.chars().cycle().take(n).collect(),
        (_, Form::Digits) => say!(l, "{} digits", "{} rakam", n),
        (_, Form::Letters) => say!(l, "{} letters", "{} harf", n),
        _ => say!(l, "{} characters", "{} karakter", n),
    }
}

// ---------------------------------------------------------------- parts that go together

/// A part of a code or message with the values it can have.
#[derive(Debug, Clone, PartialEq)]
pub struct Parts {
    pub name: String,
    pub values: Vec<(String, String)>,
}

/// The parts in a table whose cells list values: "P - PENDING", one in each line.
pub fn positions(t: &Table) -> Vec<Parts> {
    pattern!(VALUE, r"^\s*([A-Z0-9*#+/-]{1,6})\s+[-–—=:]\s+(\S.*)$");
    let mut out: Vec<Parts> = vec![];
    for c in 0..t.columns.len() {
        let mut name = line(t.columns[c].name.rsplit(" / ").next().unwrap_or_default());
        for r in &t.rows {
            let text = r.cells[c].trim();
            if text.is_empty() {
                continue;
            }
            let mut values: Vec<(String, String)> = vec![];
            let mut other = 0;
            for l in text.lines().filter(|l| !l.trim().is_empty()) {
                match (VALUE.captures(l), values.last_mut()) {
                    (Some(x), _) => values.push((x[1].to_string(), x[2].trim().to_string())),
                    // a name that goes on in the next line
                    (None, Some(v)) => {
                        v.1.push(' ');
                        v.1.push_str(l.trim());
                    }
                    (None, None) => other += 1,
                }
            }
            match values.is_empty() || other > 0 {
                true => name = line(text),
                false => out.push(Parts {
                    name: clip(&name, 80),
                    values,
                }),
            }
        }
    }
    let listed = out.iter().filter(|p| p.values.len() > 1).count();
    match listed > 1 && out.iter().all(|p| p.values.len() <= 60) {
        true => out,
        false => vec![],
    }
}

/// Every combination.
fn every(counts: &[usize]) -> Vec<Vec<usize>> {
    let mut out = vec![vec![]];
    for n in counts {
        let more = |r: Vec<usize>| (0..*n).map(move |v| [r.clone(), vec![v]].concat());
        out = out.into_iter().flat_map(more).collect();
    }
    out
}

/// Few cases in which every two values of two different fields come together at least once.
pub fn pairs(counts: &[usize]) -> Vec<Vec<usize>> {
    if counts.len() < 2 {
        return every(counts);
    }
    let mut open: BTreeSet<(usize, usize, usize, usize)> = BTreeSet::new();
    for a in 0..counts.len() {
        for b in a + 1..counts.len() {
            for x in 0..counts[a] {
                for y in 0..counts[b] {
                    open.insert((a, x, b, y));
                }
            }
        }
    }
    let mut out = vec![];
    while let Some(&(a, x, b, y)) = open.iter().next() {
        let mut row: Vec<Option<usize>> = vec![None; counts.len()];
        (row[a], row[b]) = (Some(x), Some(y));
        for c in 0..counts.len() {
            if row[c].is_some() {
                continue;
            }
            // the value with most new pairs; when none is new, one that differs from case to case
            let new = |v: usize| {
                let with = |(d, w): (usize, &Option<usize>)| {
                    w.is_some_and(|w| {
                        open.contains(&if d < c { (d, w, c, v) } else { (c, v, d, w) })
                    })
                };
                row.iter().enumerate().filter(|x| with(*x)).count()
            };
            let start = out.len() % counts[c].max(1);
            let order = (0..counts[c]).map(|v| (v + start) % counts[c]);
            row[c] = order.rev().max_by_key(|v| new(*v));
        }
        let row: Vec<usize> = row.into_iter().map(Option::unwrap_or_default).collect();
        for a in 0..row.len() {
            for b in a + 1..row.len() {
                open.remove(&(a, row[a], b, row[b]));
            }
        }
        out.push(row);
    }
    out
}

// ---------------------------------------------------------------- numbers, steps and conditions in a text

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Limit {
    pub low: Option<f64>,
    pub high: Option<f64>,
    pub low_in: bool,
    pub high_in: bool,
    pub decimals: usize,
    pub unit: String,
}

impl Limit {
    fn unit_text(&self) -> String {
        match self.unit.as_str() {
            "" => String::new(),
            u @ ("%" | "°") => u.into(),
            u => format!(" {u}"),
        }
    }
}

/// The limits a rule states: "at least 5 seconds", "between 10 and 20 mm", "3.5 ± 0.1 V".
pub fn limits_of(text: &str) -> Vec<Limit> {
    const N: &str = r"([-+−]?\d+(?:[.,]\d+)?)";
    const U: &str = r"(\s?-?(?:%|°[CF]?|[A-Za-zµμΩ]+(?:/[A-Za-z]+)?))?";
    pattern!(
        UNIT,
        r"^(?:[%°].?|[kmMGµμcdn]?(?:Hz|V|A|W|m|g|s|Pa|N|J|Ω|F|bps|bit|dB\w*)|dB\w*|in|ft|nm|mm|cm|km|sec|min|h|hr|kt|NM|mi|lb|rpm|bps|kbps|K|C)(?:/.+)?$"
    );
    pattern!(
        BASED,
        r"(?i)^[ \u{a0}]*[\dA-F ]*\(?(?:base[ -]?(?:16|8|2)|hex)"
    );
    static ALL: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
        let re = |k, p: String| (k, Regex::new(&format!("(?i){p}")).expect("a valid pattern"));
        vec![
            re("pm", format!(r"{N}{U}\s*(?:±|\+/-|plus or minus)\s*{N}{U}")),
            re(
                "range",
                format!(
                    r"\bbetween {N}{U} and {N}{U}|\b(?:from|range of) {N}{U} to {N}{U}|{N}{U} ile {N}{U} arası"
                ),
            ),
            re(
                "high",
                format!(
                    r"(?:\b(?:at most|(?:no|not|be no|not be) (?:more|greater|larger|longer|higher) than|not (?:to )?exceed(?:ing)?|maximum(?: \w+)? of|up to|within|less than or equal to|en (?:fazla|çok)|azami)|≤)\s*{N}{U}"
                ),
            ),
            re(
                "low",
                format!(
                    r"(?:\b(?:at least|(?:no|not|be no|not be) (?:less|fewer|smaller|shorter|lower) than|(?:a )?minimum(?: \w+)? of|greater than or equal to|en az|asgari)|≥)\s*{N}{U}"
                ),
            ),
            re(
                "over",
                format!(r"(?:\b(?:more|greater|larger|longer|higher) than|\bexceeds?|>)\s*{N}{U}"),
            ),
            re(
                "under",
                format!(r"(?:\b(?:less|fewer|smaller|shorter|lower) than|<)\s*{N}{U}"),
            ),
        ]
    });
    let mut out: Vec<(usize, Limit)> = vec![];
    let mut taken: Vec<std::ops::Range<usize>> = vec![];
    for (k, re) in ALL.iter() {
        for c in re.captures_iter(text) {
            let whole = c.get(0).map(|m| m.range()).unwrap_or_default();
            if taken
                .iter()
                .any(|t| t.start < whole.end && whole.start < t.end)
            {
                continue;
            }
            // "10 or more" is not read; a number that goes on ("5.3.1") is a reference
            let after = &text[whole.end..];
            if after.starts_with('.') && after[1..].starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            // "7FFF" and "8000 (Base 16)" are no decimal numbers
            let glued = |u: &str| !u.starts_with([' ', '-', '\u{a0}']) && !UNIT.is_match(u);
            let digits = |u: &str| {
                u.starts_with(|c: char| c.is_ascii_digit() || "+-−".contains(c))
                    && u.chars().any(|c| c.is_ascii_digit())
            };
            let g: Vec<&str> = c.iter().skip(1).flatten().map(|m| m.as_str()).collect();
            if BASED.is_match(after) || g.iter().any(|u| !digits(u) && glued(u)) {
                continue;
            }
            let g: Vec<&str> = g
                .iter()
                .map(|u| {
                    if digits(u) {
                        u
                    } else {
                        u.trim_start_matches([' ', '-', '\u{a0}'])
                    }
                })
                .collect();
            let nums: Vec<(f64, usize)> = g
                .iter()
                .filter(|x| x.starts_with(|c: char| c.is_ascii_digit() || "+-−".contains(c)))
                .filter_map(|x| number(x))
                .collect();
            let unit = g
                .iter()
                .rev()
                .find(|x| x.starts_with(|c: char| c.is_alphabetic() || c == '%' || c == '°'));
            let word = |u: &&&str| {
                ![
                    "and", "or", "of", "to", "in", "for", "from", "the", "is", "at", "with", "on",
                    "as", "by", "ve", "ile", "than", "per",
                ]
                .contains(&u.to_lowercase().as_str())
            };
            let unit = unit.filter(word).map(|u| u.to_string()).unwrap_or_default();
            let Some(&(a, d1)) = nums.first() else {
                continue;
            };
            let second = nums.get(1).copied();
            let mut l = Limit {
                decimals: d1.max(second.map_or(0, |s| s.1)),
                unit,
                ..Default::default()
            };
            match (*k, second) {
                ("pm", Some((d, _))) => {
                    (l.low, l.high, l.low_in, l.high_in) = (Some(a - d), Some(a + d), true, true)
                }
                ("range", Some((b, _))) if a < b => {
                    (l.low, l.high, l.low_in, l.high_in) = (Some(a), Some(b), true, true)
                }
                ("high", _) => (l.high, l.high_in) = (Some(a), true),
                ("low", _) => (l.low, l.low_in) = (Some(a), true),
                ("over", _) => l.low = Some(a),
                ("under", _) => l.high = Some(a),
                _ => continue,
            }
            taken.push(whole.clone());
            out.push((whole.start, l));
        }
    }
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

/// The steps in a text: the entries of its list, or its sentences that say "first", "then".
pub fn steps_in(text: &str) -> Vec<String> {
    pattern!(
        MARKED,
        r"(?i)^(?:step \d+\s*[:.)-]?|adım \d+\s*[:.)-]?|\d{1,2}\s*[.)]|\(?[a-z]{1,2}[.)]|[-•])\s+(\S.*)$"
    );
    pattern!(
        ORDERED,
        r"(?i)^(first(ly)?|then|next|after (that|this)|finally|second(ly)?|third(ly)?|subsequently|önce|ilk olarak|sonra|ardından|son olarak)\b"
    );
    let its: Vec<String> = text
        .lines()
        .filter_map(|l| MARKED.captures(l.trim()).map(|c| line(&c[1])))
        .collect();
    if its.len() > 1 {
        return its;
    }
    let all: Vec<String> = text.lines().flat_map(super::read::sentences).collect();
    match all.iter().filter(|s| ORDERED.is_match(s)).count() {
        0 | 1 => vec![],
        _ => {
            let from = all.iter().position(|s| ORDERED.is_match(s)).unwrap_or(0);
            all[from..].iter().map(|s| line(s)).collect()
        }
    }
}

/// The conditions in a rule: "if the field is empty".
pub fn conditions_in(text: &str) -> Vec<String> {
    pattern!(
        COND,
        r"(?i)\b((?:if|when|whenever|unless|in case|in the event(?: that)?|provided that|only when|only if)\s(?:[^,;.:]|\.\d){4,160})|((?:[^,;.:]|\.\d){4,160}\s(?:ise|olduğunda|durumunda|halinde|sürece))\b"
    );
    let flat = line(text);
    let mut out: Vec<String> = vec![];
    for c in COND.captures_iter(&flat) {
        let Some(m) = c.get(1).or(c.get(2)) else {
            continue;
        };
        for part in m.as_str().split(" and if ") {
            let part = part.trim().to_string();
            // "when it is determined that:" says nothing by itself
            if !out.contains(&part) && !part.ends_with(" that") {
                out.push(part);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(columns: &[(&str, Role)], rows: &[&[&str]]) -> Table {
        Table {
            columns: columns
                .iter()
                .map(|(n, r)| tables::Column {
                    name: n.to_string(),
                    role: *r,
                })
                .collect(),
            rows: rows
                .iter()
                .map(|r| tables::Row {
                    cells: r.iter().map(|c| c.to_string()).collect(),
                    page: 3,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn every_pair_comes_together_in_few_cases() {
        let counts = [1, 13, 7, 6, 4];
        let rows = pairs(&counts);
        for a in 0..counts.len() {
            for b in a + 1..counts.len() {
                for x in 0..counts[a] {
                    for y in 0..counts[b] {
                        assert!(
                            rows.iter().any(|r| r[a] == x && r[b] == y),
                            "{a}={x} {b}={y}"
                        );
                    }
                }
            }
        }
        // 13 × 7 is the least there can be
        assert!((91..115).contains(&rows.len()), "{}", rows.len());
        assert_eq!(pairs(&counts), rows, "the same every time");
    }

    #[test]
    fn numbers_in_a_rule_are_limits() {
        let l = |t: &str| {
            let of = |l: &Limit| (l.low, l.high, l.low_in, l.high_in, l.unit.clone());
            limits_of(t).iter().map(of).collect::<Vec<_>>()
        };
        assert_eq!(
            l("shall be at least 5 seconds"),
            [(Some(5.0), None, true, false, "seconds".into())]
        );
        assert_eq!(
            l("shall not exceed 2.5 V and be more than 1 V"),
            [
                (None, Some(2.5), false, true, "V".into()),
                (Some(1.0), None, false, false, "V".into())
            ]
        );
        assert_eq!(
            l("between 10 and 20 mm"),
            [(Some(10.0), Some(20.0), true, true, "mm".into())]
        );
        assert_eq!(
            l("shall be 3.5 ± 0.5 V"),
            [(Some(3.0), Some(4.0), true, true, "V".into())]
        );
        assert_eq!(
            l("en az 8 karakter olmalıdır"),
            [(Some(8.0), None, true, false, "karakter".into())]
        );
        assert_eq!(
            l("no more than 5 in the list"),
            [(None, Some(5.0), false, true, "".into())]
        );
        assert!(l("as described in 5.3.1 and table 4").is_empty());
        assert!(l("shall be more than 5.3.1 says").is_empty());
        assert!(l("is greater than 7FFF (Base 16) or less than 8000 (Base 16)").is_empty());
        assert_eq!(
            l("shall not exceed 20kHz"),
            [(None, Some(20.0), false, true, "kHz".into())]
        );
    }

    #[test]
    fn values_that_are_not_listed_are_never_in_the_list() {
        let codes: Vec<String> = ["SFGPU", "SFGPE", "SHGPU", "SHAPU"]
            .map(String::from)
            .into();
        let bad = not_listed(&codes, Lang::En);
        assert!(bad.iter().all(|r| !codes.contains(&r[0])), "{bad:?}");
        let values: Vec<&str> = bad.iter().map(|r| r[0].as_str()).collect();
        for v in ["", "SFGP", "SFGPUU", "sfgpu", "ZFGPU", "SZGPU"] {
            assert!(values.contains(&v), "{v} in {values:?}");
        }
        let numbers: Vec<String> = ["01", "02", "05"].map(String::from).into();
        let values: Vec<String> = not_listed(&numbers, Lang::En)
            .into_iter()
            .map(|r| r[0].clone())
            .collect();
        assert_eq!(values, ["", "00", "06", "03", "A"]);
    }

    #[test]
    fn fields_are_read_from_their_columns() {
        let t = table(
            &[
                ("Field", Role::Name),
                ("Type", Role::Type),
                ("Length", Role::Length),
                ("M/O", Role::Required),
            ],
            &[
                &["Track number", "Numeric", "1-5", "M"],
                &["Name", "Alphanumeric", "max 20", "O"],
                &["Side", "A", "1", "M"],
            ],
        );
        let f = fields_of(&t);
        assert_eq!(
            (f[0].form, f[0].length, f[0].required),
            (Form::Digits, Some((1, 5)), Some(true))
        );
        assert_eq!(
            (f[1].form, f[1].length, f[1].required),
            (Form::Any, Some((0, 20)), Some(false))
        );
        assert_eq!((f[2].form, f[2].length), (Form::Letters, Some((1, 1))));
    }

    #[test]
    fn a_table_of_lengths_gives_the_length_of_each_kind() {
        let t = table(
            &[
                ("ID", Role::Code),
                ("FIELD", Role::Name),
                ("U", Role::Other),
                ("E", Role::Other),
                ("L", Role::Other),
                ("FORMAT", Role::Type),
            ],
            &[
                &["C", "Quantity", "-", "9³", "9", "positions 5-10"],
                &["T", "Name", "21", "21", "15", "-"],
                &["A", "Symbol", "*³", "*", "*", "x"],
            ],
        );
        let i = Item {
            title: "Maximum lengths of the fields".into(),
            ..some_item(t.clone())
        };
        let l = lengths_of(&i, &t);
        assert_eq!(l.len(), 2);
        assert_eq!(
            (&l[0].name[..], &l[0].by_length[&9], &l[0].none),
            (
                "C Quantity",
                &vec!["E".to_string(), "L".into()],
                &vec!["U".to_string()]
            )
        );
        assert_eq!(l[1].by_length.keys().copied().collect::<Vec<_>>(), [15, 21]);
        assert_eq!(fields_of(&t)[0].length, None, "positions are no length");
        let i = Item {
            title: "Something else".into(),
            ..i
        };
        assert!(lengths_of(&i, &t).is_empty());
    }

    fn some_item(t: Table) -> Item {
        Item {
            id: 1,
            chapter: "5".into(),
            kind: Kind::Table,
            number: "TABLE 1".into(),
            title: String::new(),
            text: String::new(),
            page: 3,
            to: 3,
            content: Content::Codes,
            rules: vec![],
            table: Some(t),
            ..Default::default()
        }
    }

    #[test]
    fn the_name_of_a_symbol_is_told_from_its_explanation() {
        let (name, text) = about("TSK.BLK\nBLOCK\nHierarchy: 2.X.1.1\nParameters:\n1. Anchor Points. This graphic requires three\nanchor points.");
        assert_eq!(name, "TSK.BLK BLOCK Hierarchy: 2.X.1.1");
        assert!(text.starts_with("Parameters: 1. Anchor"));
        assert_eq!(about("WAR.SPC\nSPACE TRACK").1, "");
    }

    #[test]
    fn a_table_of_positions_gives_its_parts() {
        let t = table(
            &[
                ("SCHEME (POSITION 1)", Role::Name),
                ("IDENTITY (POSITION 2)", Role::Other),
            ],
            &[
                &[
                    "S - WARFIGHTING",
                    "P - PENDING\nM - ASSUMED\nFRIEND\nF - FRIEND",
                ],
                &["STATUS (POSITION 4)", "SIZE"],
                &["A - PLANNED\nP - PRESENT", "See table 2"],
            ],
        );
        let p = positions(&t);
        assert_eq!(p.len(), 3);
        assert_eq!(p[1].name, "STATUS (POSITION 4)");
        assert_eq!(p[2].values[1], ("M".into(), "ASSUMED FRIEND".into()));
    }

    #[test]
    fn long_tables_are_split_by_their_hierarchy() {
        let names: Vec<String> = (0..60)
            .map(|n| format!("WAR.{}.{n}", if n < 30 { "AIR" } else { "SEA" }))
            .collect();
        let rows: Vec<Vec<&str>> = names.iter().map(|n| vec![n.as_str(), "X"]).collect();
        let rows: Vec<&[&str]> = rows.iter().map(|r| r.as_slice()).collect();
        let t = table(&[("H", Role::Name), ("C", Role::Code)], &rows);
        let all: Vec<usize> = (0..60).collect();
        let g = groups(&t, &all, 40, 99);
        let short: Vec<(&str, usize)> = g.iter().map(|(n, r)| (n.as_str(), r.len())).collect();
        assert_eq!(short, [("WAR.AIR", 30), ("WAR.SEA", 30)]);
        assert_eq!(groups(&t, &all, 100, 99).len(), 1);
    }

    #[test]
    fn steps_and_conditions_are_found_in_a_text() {
        assert_eq!(
            steps_in("The operator shall:\na. Open the valve.\nb. Close the valve."),
            ["Open the valve.", "Close the valve."]
        );
        assert_eq!(
            steps_in("Text. First press start. Then wait. Finally release it."),
            ["First press start.", "Then wait.", "Finally release it."]
        );
        assert_eq!(
            conditions_in(
                "When the field is empty, the system shall use a dash if the user agrees."
            ),
            ["When the field is empty", "if the user agrees"]
        );
    }
}
