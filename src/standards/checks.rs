//! The tests a standard gives for its own requirements: "Annex C: Determination of conformance",
//! an abstract test suite, the chapter "Verification" of a specification.
//!
//! They are found when the document is read (`find`): an item in such a chapter that belongs to a
//! requirement keeps its number (`Item::checks`) and needs no tests of its own. The design starts
//! from them (`of`): what has to be there before, the steps and how the result is judged.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use super::read::{Chapter, Content, Item, Kind};

/// Fewer pairs of a test and its requirement can be chance.
const LEAST: usize = 3;

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("a valid pattern"));
    };
}

pattern!(
    TESTS,
    r"(?i)\b(?:(?:abstract|conformance|conformity|compliance|executable) tests?(?:ing)?(?: suites?| cases?)?|tests? (?:methods?|procedures?|suites?|cases|descriptions?)|methods? of (?:test|testing|verification)|(?:determination|assessment|verification|demonstration) of (?:conformance|conformity|compliance)|(?:conformance|conformity|compliance|requirements?) (?:assessment|verification|determination)|quality assurance provisions|test y[öo]ntem(?:i|leri)|deney y[öo]ntem(?:i|leri)|uygunluk (?:testleri|değerlendirmesi)|doğrulama yöntemleri)\b|^(?:verification|doğrulama)$"
);
pattern!(
    BEFORE,
    r"(?i)^(?:pre-?conditions?|initial (?:conditions?|state)|prerequisites?|set-?up|ön ?koşul(?:lar)?)$"
);
pattern!(
    STEPS,
    r"(?i)^(?:(?:tests? )?(?:procedures?|steps?|methods?|actions?|sequence)|yordam|adımlar|yöntem)$"
);
pattern!(
    RESULT,
    r"(?i)^(?:(?:expected )?(?:results?|outcomes?)|verdicts?|pass(?: criteria| condition)?|(?:pass/fail|acceptance) criteria|beklenen sonuç|sonuç)$"
);
pattern!(
    AIM,
    r"(?i)^(?:(?:tests? )?(?:purposes?|objectives?|aims?)|amaç)$"
);
pattern!(
    FOR,
    r"(?i)^(?:requirements?|reqs?\.?|(?:clause|requirement) (?:tested|verified|under test)|references?|gereksinim(?:ler)?)$"
);
// "Abstract Test 4: /ats/core/root-success" below another one
pattern!(
    NEXT,
    r"(?i)^(?:abstract |conformance )?test(?: suite| case| procedure)?\s+[A-Z]?[\d.]+\s*(?::.*)?$"
);
pattern!(LABEL, r"^(\p{L}[\p{L} /-]{2,28}?)\s*:\s*(.*)$");
pattern!(NUMBERED, r"^(?:\(?\d{1,2}[.)]|[-•–‣▪])\s+");
pattern!(CLAUSE, r"\b\d+(?:\.\d+)+\b");
pattern!(OWN, r"^[A-Z]\.(\d.*)$");

/// One test as the standard gives it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Given {
    /// The requirements it names itself, when an item holds several tests
    pub named: Vec<String>,
    pub aim: String,
    pub before: Vec<String>,
    pub steps: Vec<String>,
    pub result: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Of {
    Before,
    Steps,
    Result,
    Aim,
    For,
    Next,
    Else,
}

fn label(t: &str) -> Of {
    let t = t.trim().trim_end_matches(':');
    match t {
        t if BEFORE.is_match(t) => Of::Before,
        t if STEPS.is_match(t) => Of::Steps,
        t if RESULT.is_match(t) => Of::Result,
        t if AIM.is_match(t) => Of::Aim,
        t if FOR.is_match(t) => Of::For,
        _ => Of::Else,
    }
}

/// What an item says, by its labels: the rows of a table, or "Test method: …" in a text.
fn parts(i: &Item) -> Vec<(Of, String)> {
    let mut out: Vec<(Of, String)> = vec![];
    if let Some(t) = &i.table {
        let head = t.columns.iter().map(|c| c.name.clone()).collect();
        let rows = t.rows.iter().map(|r| r.cells.clone());
        for cells in std::iter::once(head).chain(rows) {
            let cells: Vec<String> = cells;
            let mut own = cells.iter().map(|c| c.trim()).filter(|c| !c.is_empty());
            let Some(first) = own.next() else { continue };
            let rest: Vec<&str> = own.collect();
            out.push((label(first), rest.join("\n")));
        }
    }
    for l in i.text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if NEXT.is_match(l) {
            out.push((Of::Next, l.to_string()));
            continue;
        }
        let c = LABEL.captures(l);
        match c.map(|c| (label(&c[1]), c[2].to_string())) {
            Some((of, rest)) if of != Of::Else => out.push((of, rest)),
            _ => match out.last_mut() {
                Some(last) if !matches!(last.0, Of::Else | Of::Next) => {
                    last.1.push('\n');
                    last.1.push_str(l);
                }
                _ => out.push((Of::Else, l.to_string())),
            },
        }
    }
    out
}

/// Sentences that stand below each other: "1. Check …" goes on on the next line.
fn entries(t: &str) -> Vec<String> {
    // "Issue a request; Validate the answer; …"
    pattern!(LISTED, r";\s+(\p{Lu}\p{Ll}+\s)");
    let t = LISTED.replace_all(t, ";\n$1");
    let lines: Vec<&str> = t.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let numbered = lines.iter().any(|l| NUMBERED.is_match(l));
    let mut out: Vec<String> = vec![];
    for l in lines {
        let ended = out.last().is_none_or(|x| x.ends_with(['.', ';', ':']));
        let labelled = LABEL.is_match(l);
        let new = match numbered {
            true => NUMBERED.is_match(l),
            false => ended || labelled || l.starts_with(char::is_uppercase),
        };
        match out.last_mut().filter(|_| !new) {
            Some(last) => {
                last.push(' ');
                last.push_str(l);
            }
            None => out.push(NUMBERED.replace(l, "").into_owned()),
        }
    }
    let bare = |l: &String| l.trim().trim_end_matches(';').trim_end().to_string();
    out.iter().map(bare).filter(|l| !l.is_empty()).collect()
}

/// The tests an item describes: a table can hold several, one below the other.
pub fn of(i: &Item) -> Vec<Given> {
    let mut out = vec![Given::default()];
    for (of, text) in parts(i) {
        let its = entries(&text);
        if its.is_empty() {
            continue;
        }
        let last = out.last().expect("a test");
        // (the names of the next one can stand first)
        let begun = !last.steps.is_empty() || !last.aim.is_empty();
        // the next one starts
        let next = match of {
            Of::Before => !last.before.is_empty() || !last.steps.is_empty(),
            Of::Aim => !last.steps.is_empty() || !last.aim.is_empty(),
            Of::Next => begun,
            Of::For => !last.steps.is_empty() && !last.named.is_empty(),
            Of::Steps => !last.steps.is_empty() && !last.result.is_empty(),
            _ => false,
        };
        if next {
            out.push(Given::default());
        }
        let last = out.last_mut().expect("a test");
        match of {
            Of::Before => last.before.extend(its),
            Of::Steps => last.steps.extend(its),
            Of::Result => last.result.extend(its),
            Of::Aim => last.aim = its.join(" "),
            Of::For => last.named.extend(its),
            Of::Next | Of::Else => {}
        }
    }
    out.retain(|g| !g.steps.is_empty());
    out
}

/// What has to be seen in a step that checks something: "Check that the lamp is on" → "The lamp is
/// on".
pub(super) fn seen(step: &str) -> Option<String> {
    pattern!(
        CHECK,
        r"(?i)^(?:check|verify|validate|confirm|ensure|make sure)\s+(?:that|if|whether)\s+(.+)$"
    );
    let line = step.split_whitespace().collect::<Vec<_>>().join(" ");
    let c = CHECK.captures(&line)?;
    let mut rest = c[1].chars();
    let first = rest.next()?;
    Some(first.to_uppercase().chain(rest).collect())
}

/// The chapters with tests, and all below them.
fn chapters(all: &[Chapter]) -> HashSet<&str> {
    let mut out = HashSet::new();
    let mut open: Option<u8> = None;
    for c in all {
        if open.is_some_and(|l| c.level <= l) {
            open = None;
        }
        if open.is_none() && TESTS.is_match(c.title.trim()) {
            open = Some(c.level);
        }
        if open.is_some() {
            out.insert(c.id.as_str());
        }
    }
    out
}

/// Finds the tests the standard gives for its own requirements and marks them.
pub(super) fn find(all: &[Chapter], items: &mut [Item]) {
    let within = chapters(all);
    let holds = |i: &Item| matches!(i.kind, Kind::Clause | Kind::Table);
    // the requirements, by their number and by the name they have beside it: "/req/core/http"
    let mut numbers: HashMap<String, String> = HashMap::new();
    for i in items
        .iter()
        .filter(|i| holds(i) && !within.contains(i.chapter.as_str()))
    {
        if i.rules.is_empty() || i.number.is_empty() {
            continue;
        }
        let names = [i.number.as_str(), i.title.as_str()];
        for n in names
            .into_iter()
            .filter(|n| !n.is_empty() && !n.contains(' ') || *n == i.number)
        {
            numbers
                .entry(n.trim().to_lowercase())
                .or_insert_with(|| i.number.clone());
        }
    }
    if within.is_empty() || numbers.is_empty() {
        return;
    }
    let mut found: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let tests = |(_, i): &(usize, &Item)| holds(i) && within.contains(i.chapter.as_str());
    for (n, i) in items.iter().enumerate().filter(tests) {
        if of(i).is_empty() {
            continue;
        }
        let known = |t: &str| {
            let t = t.trim().trim_end_matches(['.', ',', ';']).to_lowercase();
            numbers.get(&t).cloned()
        };
        // "Requirement: /req/core/http", "Requirement 4"
        let named = parts(i).into_iter().filter(|p| p.0 == Of::For);
        let mut its: Vec<String> = named
            .flat_map(|(_, t)| {
                let whole = known(&t);
                let words = t.split_whitespace().filter_map(known).collect::<Vec<_>>();
                whole.map_or(words, |w| vec![w])
            })
            .collect();
        // "C.10.1.4.2" tests "10.1.4.2"
        if its.is_empty() {
            its.extend(OWN.captures(&i.number).and_then(|c| known(&c[1])));
        }
        if its.is_empty() {
            its.extend(CLAUSE.find_iter(&i.text).filter_map(|m| known(m.as_str())));
            its.truncate(6);
        }
        let mut seen = HashSet::new();
        its.retain(|n| seen.insert(n.clone()));
        if !its.is_empty() {
            found.insert(n, its);
        }
    }
    if found.len() < LEAST {
        return;
    }
    for (n, its) in found {
        items[n].checks = its;
        items[n].rules.clear();
        items[n].content = Content::Info;
    }
}

/// The tests in an item that belong to a requirement: all, or those that name it.
pub fn of_clause(x: &Item, number: &str, title: &str) -> Vec<Given> {
    let same = |a: &str, b: &str| !b.is_empty() && a.trim().eq_ignore_ascii_case(b.trim());
    let named = |g: &Given| {
        let mut words = g
            .named
            .iter()
            .flat_map(|n| n.split_whitespace().chain([n.as_str()]));
        words.any(|w| same(w, number) || same(w, title))
    };
    let mut its = of(x);
    if x.checks.len() > 1 && its.iter().any(named) {
        its.retain(named);
    }
    its
}

/// The items with a test for a requirement, by its number.
pub fn by_clause<'a>(items: impl Iterator<Item = &'a Item>) -> HashMap<&'a str, Vec<&'a Item>> {
    let mut out: HashMap<&str, Vec<&Item>> = HashMap::new();
    // (one that was given a type by hand is a requirement itself)
    for i in items.filter(|i| i.content == Content::Info) {
        for n in &i.checks {
            out.entry(n).or_default().push(i);
        }
    }
    out
}

/// A given test as the AI gets it.
pub(super) fn text(g: &Given) -> String {
    let mut out = String::new();
    let mut add = |name: &str, its: &[String]| {
        if !its.is_empty() {
            out.push_str(&format!("\n{name}:"));
            its.iter().for_each(|t| out.push_str(&format!("\n- {t}")));
        }
    };
    let aim: Vec<String> = Some(g.aim.clone())
        .filter(|a| !a.is_empty())
        .into_iter()
        .collect();
    add("Purpose", &aim);
    add("Before", &g.before);
    add("Steps", &g.steps);
    add("Result", &g.result);
    out
}
