//! Design the tests of a standard for a project: tables, limits and procedures by fixed rules
//! (`design`), written rules by the AI when their chapter may be sent, else from a template. The
//! tests go to the project's test drafts, where they are reviewed like all others.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::checks::{self, Given};
use super::design::{self, Design, Designed};
use super::read::{Item, Kind, Strength};
use super::{missing, whole, wrong, Made, Question, Standard, Use, Way};
use crate::ai::{complete_pictures, Learned, Picture};
use crate::analyzer::{clip, fingerprint, language_rule, wait_cancelled, Analyzer, Cancelled};
use crate::models::{Cases, SuggestedTest};
use crate::privacy::{self, About};
use crate::progress::{Stage, Tracker};
use crate::signoff::Lang;
use crate::specplan::{left_out, no_answers, or, steps_of, DesignedStep, Question as Ask};
use crate::store::Store;

/// Clauses in one request, and figures the AI looks at in one run.
const CLAUSES_PER_CALL: usize = 4;
const ASPECTS_PER_CALL: usize = 2;
const FIGURES: usize = 40;
/// Rules in one part of a long clause: with more of them the answer leaves some out.
const RULES: usize = 14;
/// Open questions kept for a standard.
const QUESTIONS: usize = 60;

pub const RULES_SYSTEM: &str = "You are a senior test engineer. A product has to follow a standard. \
For every clause of the standard you are given, design the tests that show whether the product \
follows its rules:
- Every rule is checked by at least one test in which the rule must be met, and by one that tries to \
  break it or takes away what it needs (type negative), when that is possible. Rules that belong \
  together may share a test. rules: the numbers of the rules a test checks.
- Choose a technique: equivalence partitioning, boundary value analysis (at, just inside and just \
  outside each limit), decision table (combinations of conditions), state transition, use case or \
  error guessing.
- title: what is checked, specific (max 120 characters), without the number of the clause.
- preconditions: the state and data needed before step 1. steps: 1-8 concrete steps, each with one \
  action, its data (exact values where the standard gives them) and an expected result a tester can \
  observe. The expected result is what the rule says, never something the standard does not say.
- When the same steps are carried out with several values, write one test with a table: \
  case_columns: the names of its columns, the last one is the expected result. cases: one line for \
  each case, the cells separated by \" | \". Else leave both empty.
- When the request gives the standard's own test for a clause, start from it: keep its conditions, \
  its steps and how it judges the result, and add the exact data. Write more tests only for what it \
  leaves out.
- What the request says about the standard, about the clause above and about clauses that are \
  mentioned helps to understand a rule and to choose realistic states and data. It gets no tests of \
  its own.
- questions: what the standard leaves open and the test needs to know, as short questions to the \
  team. Do not invent an answer. Usually none.
- A clause without anything a product can do or show gets no tests.
Use the words of the standard for its terms.";

pub const FIGURE_SYSTEM: &str = "You prepare the visual check of a product that draws what a \
standard shows. You get a figure of the standard. Write down 3 to 12 features of it that a tester \
can compare by eye: shapes, lines and their styles, colours, sizes in relation to each other, the \
place of each part and each text. One short sentence for each feature. Only what the picture shows.";

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct RuleDesign {
    pub clauses: Vec<ClauseTests>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct ClauseTests {
    pub clause: String,
    #[serde(default)]
    pub tests: Vec<RuleTest>,
    #[serde(default)]
    pub questions: Vec<String>,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct RuleTest {
    pub title: String,
    #[serde(default)]
    pub rules: Vec<String>,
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

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct FigureChecks {
    pub features: Vec<String>,
}

/// What an item says, for noticing that it changed.
pub fn said(i: &Item) -> String {
    let rows: Vec<&str> = i
        .table
        .iter()
        .flat_map(|t| &t.rows)
        .flat_map(|r| r.cells.iter().map(String::as_str))
        .collect();
    fingerprint(&[
        &i.title,
        &i.text,
        &super::word_of(&i.content),
        &rows.join("\u{1f}"),
    ])[..12]
        .to_string()
}

/// The table of cases as the AI wrote it.
pub(super) fn cases_of(columns: &[String], rows: &[String]) -> Option<Cases> {
    let columns: Vec<String> = match columns {
        [one] if one.contains('|') => one.split('|').map(|c| c.trim().to_string()).collect(),
        c => c.iter().map(|c| c.trim().to_string()).collect(),
    };
    let row = |r: &String| -> Option<Vec<String>> {
        let r = r.trim().trim_matches('|');
        let mut cells: Vec<String> = r.split('|').map(|c| c.trim().to_string()).collect();
        if r.is_empty()
            || cells == columns
            || cells.iter().all(|c| c.chars().all(|c| "-: ".contains(c)))
        {
            return None;
        }
        // a text with a bar in it: what is too much belongs to the last cell
        if cells.len() > columns.len() {
            let rest = cells.split_off(columns.len() - 1).join(" | ");
            cells.push(rest);
        }
        cells.resize(columns.len(), String::new());
        Some(cells)
    };
    if columns.is_empty() {
        return None;
    }
    let rows: Vec<Vec<String>> = rows.iter().filter_map(row).take(200).collect();
    (!rows.is_empty()).then_some(Cases { columns, rows })
}

/// Everything the design of a standard needs.
pub struct Plan {
    pub(super) std: Standard,
    pub(super) used: Use,
    pub(super) marks: BTreeMap<u32, String>,
    /// All items of the standard
    pub(super) all: Vec<Item>,
    /// Those that apply
    pub(super) items: Vec<Item>,
    /// The tests the standard gives itself, by the number of their clause
    given: BTreeMap<String, Vec<Given>>,
    /// Definitions that may be sent
    terms: Vec<(String, String)>,
    pub(super) lang: Lang,
}

/// The rules of a clause that go into one entry of a request: all, or some of a long one.
struct Clause<'a> {
    item: &'a Item,
    /// Their places in [`Design::rules`]
    rules: Vec<usize>,
    /// The start of the keys of its tests
    key: String,
}

impl Plan {
    pub(super) fn design(&self) -> Design<'_> {
        Design {
            std: &self.std,
            ways: &self.used.ways,
            from: self.used.from,
            lang: self.lang,
            marks: &self.marks,
            given: &self.given,
            open: self
                .used
                .questions
                .iter()
                .find(|q| q.id == design::NOT_LISTED)
                .map_or("", |q| &q.answer),
        }
    }

    pub(super) fn mark(&self, i: &Item) -> &str {
        self.marks.get(&i.id).map_or("", String::as_str)
    }

    /// The rules of an item that need tests from the AI or a template and have none: what fixed
    /// rules cannot work out.
    fn clauses<'a>(&self, i: &'a Item) -> Vec<Clause<'a>> {
        let open: Vec<usize> = self.design().open(i).iter().map(|r| r.0).collect();
        if open.is_empty() {
            return vec![];
        }
        let start = format!("{}|", self.mark(i));
        let keys = self
            .used
            .tests
            .keys()
            .filter_map(|k| k.strip_prefix(&start));
        let keys: Vec<&str> = keys.collect();
        let whole = |k: &&str| {
            let of = k.strip_prefix("ai|");
            k.starts_with("rule|")
                || k.starts_with("conditions|")
                || k.starts_with("given|")
                || of.is_some_and(|k| k.starts_with(|c: char| c.is_ascii_digit()))
        };
        if keys.iter().any(whole) {
            return vec![];
        }
        let long = open.len() > RULES;
        let parts = open.chunks(RULES).enumerate().map(|(n, rules)| Clause {
            item: i,
            rules: rules.to_vec(),
            key: match long {
                true => format!("ai|p{}", n + 1),
                false => "ai".into(),
            },
        });
        let there = |c: &Clause| {
            let start = format!("{}|", c.key);
            keys.iter().any(|k| k.starts_with(&start))
        };
        parts.filter(|c| !there(c)).collect()
    }

    /// The items with written rules that have no tests.
    fn written(&self) -> Vec<&Item> {
        let open = |i: &&Item| !self.clauses(i).is_empty();
        self.items.iter().filter(open).collect()
    }
}

/// Finds clauses by their number, for texts that refer to each other.
struct Clauses<'a> {
    by: HashMap<String, &'a Item>,
    /// The items with the standard's own test for a clause
    tests: HashMap<&'a str, Vec<&'a Item>>,
}

impl<'a> Clauses<'a> {
    fn of(plan: &'a Plan) -> Self {
        let mut by = HashMap::new();
        for i in plan.all.iter().filter(|i| i.kind != Kind::Definition) {
            let n = i.number.trim().to_lowercase();
            if !n.is_empty() && plan.std.may_send(&i.chapter) {
                by.entry(n).or_insert(i);
            }
        }
        let open = plan.all.iter().filter(|i| plan.std.may_send(&i.chapter));
        let tests = checks::by_clause(open);
        Self { by, tests }
    }

    /// The clause a clause is part of, when it says something.
    fn above(&self, i: &Item) -> Option<&'a Item> {
        let mut n = i.number.as_str();
        while let Some((up, _)) = n.rsplit_once('.') {
            n = up;
            let of = self.by.get(&up.to_lowercase());
            if let Some(a) = of.filter(|a| a.id != i.id && a.text.len() >= 40) {
                return Some(a);
            }
        }
        None
    }

    /// The clauses and tables a text refers to.
    fn mentioned(&self, i: &Item) -> Vec<&'a Item> {
        static NAMED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?i)\b(?:(section|clause|paragraph|para|annex|appendix|chapter|table|figure|madde|bölüm|tablo|şekil|ek)s?\.?\s+|(?:see|in|of|to|with|per|and|or|by)\s+)?((?:[A-Z]{1,3}[-.])?(?:\d+|[IVX]+)(?:[.-][0-9A-Z]+)*)\b")
                .expect("a valid pattern")
        });
        let mut out: Vec<&Item> = vec![];
        for c in NAMED.captures_iter(&i.text) {
            let n = c[2].to_lowercase();
            // "within 2.5 seconds" is no clause
            let sure = c.get(1).is_some() || n.matches('.').count() > 1;
            let of = c
                .get(1)
                .map(|w| format!("{} {n}", w.as_str().to_lowercase()));
            let of = of.and_then(|n| self.by.get(&n));
            let of = of.or_else(|| self.by.get(&n).filter(|_| sure));
            if let Some(x) = of.filter(|x| x.id != i.id && !out.iter().any(|o| o.id == x.id)) {
                out.push(x);
            }
        }
        out.truncate(3);
        out
    }
}

/// The first rows of a table, for the AI ("": it is none).
pub(super) fn table_text(i: &Item, rows: usize) -> String {
    let Some(t) = &i.table else {
        return String::new();
    };
    let head: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
    let mut out = format!("\n| {} |", head.join(" | "));
    for r in t.rows.iter().take(rows) {
        let cells: Vec<String> = r
            .cells
            .iter()
            .map(|c| clip(&design::line(c), 120))
            .collect();
        out.push_str(&format!("\n| {} |", cells.join(" | ")));
    }
    if t.rows.len() > rows {
        out.push_str(&format!("\n({} more rows)", t.rows.len() - rows));
    }
    out
}

/// A clause as the AI gets it.
fn clause_text(plan: &Plan, all: &Clauses, c: &Clause, name: &str) -> String {
    let i = c.item;
    let d = plan.design();
    let mut t = format!("=== {name}: {}", plan.std.number_of(i));
    if !i.title.is_empty() {
        t.push_str(&format!(" {}", i.title));
    }
    t.push_str("\nRules:");
    let mut told = 0;
    let rules = d.rules(i);
    for (n, r) in rules.iter().enumerate().filter(|r| c.rules.contains(&r.0)) {
        let how = match r.strength {
            Strength::Must => "mandatory",
            Strength::Should => "recommended",
            Strength::May => "optional",
        };
        t.push_str(&format!("\n{}. ({how}) {}", n + 1, clip(&r.text, 1200)));
        told += r.text.len();
    }
    if i.text.len() > told + 40 {
        t.push_str(&format!("\nThe whole clause:\n{}", clip(&i.text, 4000)));
    }
    let used = plan
        .terms
        .iter()
        .filter(|(term, _)| crate::knowledge::mentions(&i.text, term));
    let terms: Vec<String> = used
        .take(6)
        .map(|(t, m)| format!("- {t}: {}", clip(m, 240)))
        .collect();
    if !terms.is_empty() {
        t.push_str(&format!("\nTerms:\n{}", terms.join("\n")));
    }
    let brief = |x: &Item| {
        let head = format!("{} {}", plan.std.number_of(x), x.title);
        format!(
            "{}: {}{}",
            head.trim(),
            clip(&x.text, 500),
            table_text(x, 8)
        )
    };
    for x in all.tests.get(i.number.as_str()).into_iter().flatten() {
        let own = checks::of_clause(x, &i.number, &i.title);
        let own: String = own.iter().map(checks::text).collect();
        let at = plan.std.number_of(x);
        t.push_str(&format!(
            "\nThe standard's own test for it ({at}):\n{}",
            clip(own.trim(), 2500)
        ));
    }
    if let Some(a) = all.above(i) {
        t.push_str(&format!("\nThe clause above it:\n{}", brief(a)));
    }
    let others = all.mentioned(i);
    if !others.is_empty() {
        let others: Vec<String> = others.into_iter().map(brief).collect();
        t.push_str(&format!("\nMentioned in it:\n{}", others.join("\n")));
    }
    t
}

/// What the product does, for the AI.
fn ways_text(ways: &BTreeSet<Way>) -> String {
    let one = |w: &Way| match w {
        Way::Shows => "shows what the standard defines to its users",
        Way::Creates => "lets its users create and change it",
        Way::Reads => "reads or receives data with it",
        Way::Writes => "writes or sends data with it",
        Way::Follows => "follows the procedures of the standard",
    };
    let all: Vec<&str> = ways.iter().map(one).collect();
    match all.is_empty() {
        true => String::new(),
        false => format!("The product {}.\n", all.join("; ")),
    }
}

impl Store {
    /// Add designed tests to the project's drafts. Those that are there already stay as they
    /// are. Returns how many are new.
    fn keep_designed(&self, project: &str, plan: &Plan, tests: Vec<Designed>) -> Result<usize> {
        let of: BTreeMap<u32, String> = plan.items.iter().map(|i| (i.id, said(i))).collect();
        let have: HashSet<String> = self
            .the_use(project, &plan.std.id)?
            .tests
            .into_keys()
            .collect();
        let mut made: Vec<(String, Made)> = vec![];
        let mut seen: HashSet<String> = HashSet::new();
        for d in tests {
            if have.contains(&d.key) || !seen.insert(d.key.clone()) {
                continue;
            }
            let mut t = d.test;
            t.covers = plan.used.link.clone();
            let title = t.title.clone();
            // two tests of a project with the same title: numbered
            let mut n = 1;
            let id = loop {
                if let Some(id) = self.add_draft(project, &t)? {
                    break id;
                }
                n += 1;
                t.title = format!("{} ({n})", clip(&title, 190));
            };
            let its: Vec<&str> = d
                .items
                .iter()
                .filter_map(|i| of.get(i))
                .map(String::as_str)
                .collect();
            made.push((
                d.key,
                Made {
                    draft: id,
                    items: d.items,
                    of: its.join(" "),
                    by_ai: d.by_ai,
                },
            ));
        }
        let n = made.len();
        if n > 0 {
            self.change_use(project, &plan.std.id, |u| {
                u.tests.extend(made);
                Ok(())
            })?;
        }
        Ok(n)
    }

    /// The clause a draft checks and its table of cases, for a prompt ("": it is not from a
    /// standard).
    pub fn told_clause(&self, project: &str, d: &crate::store::Draft) -> Result<String> {
        let Some(of) = &d.test.source else {
            return Ok(String::new());
        };
        let u = self.the_use(project, &of.standard)?;
        let its = u
            .tests
            .values()
            .find(|m| m.draft == d.id)
            .map(|m| m.items.clone())
            .unwrap_or_default();
        let mut out = format!(
            "THE CLAUSE OF THE STANDARD IT CHECKS\n{}\n",
            crate::publisher::cited(of)
        );
        for i in its.into_iter().take(3) {
            if let Ok(i) = self.the_item(&of.standard, i) {
                out.push_str(&format!("{}\n{}\n", i.title, clip(&i.text, 4000)));
            }
        }
        if let Some(c) = &d.test.cases {
            out.push_str(&format!(
                "ITS TABLE OF CASES (it stays as it is, {} rows)\n{}\n",
                c.rows.len(),
                c.columns.join(" | ")
            ));
            for r in c.rows.iter().take(25) {
                out.push_str(&format!("{}\n", clip(&r.join(" | "), 300)));
            }
        }
        Ok(out)
    }

    fn keep_questions(&self, project: &str, id: &str, new: Vec<Question>) -> Result<()> {
        if new.is_empty() {
            return Ok(());
        }
        self.change_use(project, id, |u| {
            for q in new {
                let same = |x: &Question| x.id == q.id;
                if u.questions.len() < QUESTIONS && !u.questions.iter().any(same) {
                    u.questions.push(q);
                }
            }
            Ok(())
        })
    }

    /// Answer an open question about a standard. Drafts of values that are not allowed get the
    /// answer as their expected result.
    pub fn answer_standard(
        &self,
        project: &str,
        id: &str,
        question: &str,
        answer: &str,
    ) -> Result<()> {
        let answer = answer.trim();
        let mut old = String::new();
        self.change_use(project, id, |u| {
            let q = u.questions.iter_mut().find(|q| q.id == question);
            let q = q.ok_or_else(|| missing("this question is not there any more"))?;
            old = std::mem::replace(&mut q.answer, answer.to_string());
            Ok(())
        })?;
        if question != design::NOT_LISTED || answer.is_empty() || old == answer {
            return Ok(());
        }
        let u = self.the_use(project, id)?;
        for (_, m) in u
            .tests
            .iter()
            .filter(|(k, _)| k.ends_with(&format!("|{}", design::NOT_LISTED)))
        {
            let Some(mut d) = self.get_draft(m.draft)? else {
                continue;
            };
            // not over what a reviewer wrote
            if d.status != "draft" || d.created_at != d.updated_at {
                continue;
            }
            if let Some(s) = d.test.steps.last_mut() {
                s.expected = answer.to_string();
                self.update_test(d.id, &d.test)?;
            }
        }
        Ok(())
    }
}

/// The tests the AI wrote for the rules of a clause, and the rules they check.
fn rule_tests(d: &Design, c: &Clause, tests: Vec<RuleTest>) -> (Vec<Designed>, BTreeSet<usize>) {
    let its = d.rules(c.item);
    let mut checked = BTreeSet::new();
    let mut out: Vec<Designed> = vec![];
    for (n, t) in tests.into_iter().enumerate() {
        let steps = steps_of(t.steps);
        if t.title.trim().is_empty() || steps.is_empty() {
            continue;
        }
        let named = t.rules.iter().flat_map(|r| crate::specplan::numbers(r));
        let named: BTreeSet<usize> = named.filter_map(|n| n.checked_sub(1)).collect();
        let mut rules: Vec<usize> = c.rules.clone();
        // a test that names none is about the whole clause
        if rules.iter().any(|r| named.contains(r)) {
            rules.retain(|r| named.contains(r));
        }
        checked.extend(rules.iter().copied());
        let strongest = rules.iter().map(|r| its[*r].strength).max();
        let said: Vec<&str> = rules.iter().map(|r| its[*r].text.as_str()).collect();
        out.push(d.written(
            c.item,
            &format!("{}|{n}", c.key),
            SuggestedTest {
                title: t.title.trim().to_string(),
                scenario: clip(&said.join(" / "), 600),
                test_type: or(&t.test_type, "functional").to_lowercase(),
                priority: design::priority(strongest.unwrap_or(Strength::Should)).into(),
                preconditions: t.preconditions.trim().to_string(),
                cases: cases_of(&t.case_columns, &t.cases),
                steps,
                ..Default::default()
            },
        ));
    }
    (out, checked)
}

/// The questions of an answer.
fn asked_by(plan: &Plan, i: Option<&Item>, questions: &[String]) -> Vec<Question> {
    let its = questions.iter().map(|q| q.trim()).filter(|q| !q.is_empty());
    its.map(|q| Question {
        id: fingerprint(&[q])[..10].to_string(),
        item: i.map_or(0, |i| i.id),
        at: i.map_or(String::new(), |i| plan.std.number_of(i)),
        text: clip(q, 400),
        answer: String::new(),
    })
    .collect()
}

/// Says which mandatory rules still have no test.
fn not_checked(plan: &Plan, left: &[Clause]) -> Option<String> {
    if left.is_empty() {
        return None;
    }
    let n: usize = left.iter().map(|c| c.rules.len()).sum();
    let mut at: Vec<String> = left.iter().map(|c| plan.std.number_of(c.item)).collect();
    at.dedup();
    let more = match at.len() {
        0..=12 => "",
        _ => " …",
    };
    at.truncate(12);
    Some(format!(
        "{} without a test of their own, check them by hand: {}{more}",
        several(n, "mandatory rule is", "mandatory rules are"),
        at.join(", ")
    ))
}

/// Which tests a run designs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Wanted<'a> {
    /// Design the tests of these items again; their drafts that nobody has changed are replaced
    pub only: &'a [u32],
    /// The AI writes the tests for written rules (false: templates)
    pub ai: bool,
    pub whole: Whole,
}

/// The tests for the standard as a whole.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whole {
    /// Those that are not there yet
    #[default]
    Missing,
    /// All of them again, and nothing else
    Again,
    Not,
}

impl Analyzer {
    fn standard_plan(&self, project: &str, id: &str) -> Result<Plan> {
        let std = self.store.the_standard(id)?;
        let used = self.store.the_use(project, id)?;
        let all = self.store.items_of(id, None)?;
        let marks = design::marks(&all);
        let open = all
            .iter()
            .filter(|i| std.may_send(&i.chapter))
            .cloned()
            .collect::<Vec<_>>();
        let terms = Store::defined_in(&open)
            .into_iter()
            .map(|(t, m)| (t.to_string(), m.to_string()))
            .collect();
        let items = all
            .iter()
            .filter(|i| used.has(i) && i.kind != Kind::Definition)
            .cloned()
            .collect();
        let mut titles: HashMap<&str, &str> = HashMap::new();
        for i in all.iter().filter(|i| i.checks.is_empty()) {
            titles.entry(&i.number).or_insert(&i.title);
        }
        let mut given: BTreeMap<String, Vec<Given>> = BTreeMap::new();
        for (n, its) in checks::by_clause(all.iter()) {
            let title = titles.get(n).copied().unwrap_or_default();
            let tests = its.iter().flat_map(|x| checks::of_clause(x, n, title));
            given.insert(n.to_string(), tests.collect());
        }
        Ok(Plan {
            std,
            used,
            marks,
            given,
            all,
            items,
            terms,
            lang: Lang::of(&self.s.output_language),
        })
    }

    /// What designing the tests would do: how many there are, what goes to the AI.
    pub fn standard_design_preview(&self, project: &str, id: &str) -> Result<Value> {
        let plan = self.standard_plan(project, id)?;
        let d = plan.design();
        let count = |tests: &[Designed]| {
            let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
            for t in tests
                .iter()
                .filter(|t| !plan.used.tests.contains_key(&t.key))
            {
                *kinds
                    .entry(kind_name(&t.key).unwrap_or("other"))
                    .or_default() += 1;
            }
            kinds
        };
        let made: Vec<Designed> = plan.items.iter().flat_map(|i| d.tests(i, false)).collect();
        let kinds = count(&made);
        let written = plan.written();
        let (sent, kept): (Vec<&Item>, Vec<&Item>) =
            written.iter().partition(|i| plan.std.may_send(&i.chapter));
        let rules = |of: &[&Item]| {
            let open = of.iter().flat_map(|i| plan.clauses(i));
            open.map(|c| c.rules.len()).sum::<usize>()
        };
        let masks = privacy::Masks::of(&self.s);
        let mut masks = masks.session();
        let all = Clauses::of(&plan);
        let clauses = sent.iter().flat_map(|i| plan.clauses(i)).take(200);
        let text: Vec<Value> = clauses
            .map(|c| {
                let t = clause_text(&plan, &all, &c, "C");
                let t = t.trim_start_matches("=== C: ").to_string();
                json!({"clause": plan.std.number_of(c.item), "page": c.item.page, "text": masks.mask(&t)})
            })
            .collect();
        // the standard as a whole
        let told = whole::told(&plan);
        let fixed = count(&whole::fixed(&plan, told.is_none()));
        let alone = count(&whole::fixed(&plan, true));
        let due = told.is_some() && whole::is_due(&plan);
        let waiting = whole::waiting(&plan);
        let texts = told.iter().filter(|_| due).flat_map(|t| &t.texts);
        let mut texts: Vec<Value> = texts
            .map(|(at, page, t)| json!({"clause": at, "page": page, "text": masks.mask(t)}))
            .collect();
        for a in &waiting {
            let (t, its) = whole::aspect_text(&plan, a, "A");
            let t = t.trim_start_matches("=== A: ").to_string();
            texts.push(json!({"clause": a.title, "page": its.first().map(|i| i.page), "text": masks.mask(&t)}));
        }
        let applies = plan
            .items
            .iter()
            .filter(|i| i.content != super::Content::Info);
        let applies = applies.count();
        Ok(json!({
            "applies": applies,
            "have": plan.used.tests.len(),
            "new": kinds.values().sum::<usize>(),
            "kinds": kinds,
            "written": { "clauses": written.len(), "rules": rules(&written) },
            "sent": { "clauses": sent.len(), "rules": rules(&sent), "texts": text },
            "kept": { "clauses": kept.len(), "rules": rules(&kept) },
            "whole": {
                "new": if applies == 0 { 0 } else { fixed.values().sum::<usize>() }, "kinds": fixed,
                "alone": if applies == 0 { json!({}) } else { json!(alone) },
                "ask": due, "aspects": waiting.len(), "sendable": told.is_some(), "texts": texts,
                "have": plan.used.tests.keys().filter(|k| k.starts_with(whole::ALL)).count(),
            },
            "locked": plan.std.is_locked(),
            "ways": plan.used.ways,
        }))
    }

    /// Design the tests that are not there yet. Returns the note to show.
    pub async fn design_standard(
        &self,
        project: &str,
        id: &str,
        what: Wanted<'_>,
        tracker: &Tracker,
    ) -> Result<String> {
        let Wanted { only, ai, whole } = what;
        if !only.is_empty() {
            self.store.drop_designed(project, id, only)?;
        }
        if whole == Whole::Again {
            self.store.drop_whole(project, id)?;
        }
        let mut plan = self.standard_plan(project, id)?;
        if plan.items.is_empty() {
            return Err(wrong(
                "Choose first which chapters of the standard apply to the product.",
            ));
        }
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        let mut notes: Vec<String> = vec![];
        let mut made = 0;
        if whole != Whole::Again {
            if !only.is_empty() {
                plan.items.retain(|i| only.contains(&i.id));
            }
            made += self
                .design_fixed(project, &plan, ai, &mut notes, tracker)
                .await?;
        }
        // first what the standard is about: the tests of its clauses are written with it
        let mut across = 0;
        if only.is_empty() && whole != Whole::Not {
            let told = if ai { whole::told(&plan) } else { None };
            let fixed = whole::fixed(&plan, told.is_none());
            across += self.store.keep_designed(project, &plan, fixed)?;
            if let Some(told) = told.filter(|_| whole::is_due(&plan)) {
                tracker.stage(Stage::StandardWhole);
                match self.overview_of(project, &plan, told, tracker).await {
                    Ok(o) => {
                        self.store.change_use(project, id, |u| {
                            u.overview = Some(o.clone());
                            Ok(())
                        })?;
                        plan.used.overview = Some(o);
                    }
                    Err(e) => {
                        self.go_on(tracker)?;
                        notes.push(format!("The overview of the standard could not be written, so tests across its clauses are missing. Run the design again to add them. Reason: {e:#}"));
                    }
                }
            }
            self.go_on(tracker)?;
        }
        if whole != Whole::Again {
            made += self
                .design_written(project, &plan, (ai, !only.is_empty()), &mut notes, tracker)
                .await?;
        }
        if ai && only.is_empty() && whole != Whole::Not {
            // the aspects of an overview that could not be written come with it the next time
            let ask = match plan.used.overview.is_some() {
                true => whole::waiting(&plan),
                false => vec![],
            };
            if !ask.is_empty() {
                self.go_on(tracker)?;
                tracker.stage(Stage::StandardAspects);
                let (n, said) = self.design_aspects(project, &plan, &ask, tracker).await?;
                across += n;
                notes.extend(said);
            }
        }
        self.go_on(tracker)?;
        self.remember_pace(tracker);
        let mut note = match (made + across, across) {
            (0, _) => "No new tests: everything that applies has its tests.".to_string(),
            (n, 0) => format!("{} added to the test drafts.", several(n, "test", "tests")),
            (n, x) => format!(
                "{} added to the test drafts, {x} of them for the standard as a whole.",
                several(n, "test", "tests")
            ),
        };
        for n in notes {
            note.push_str(&format!("\n{n}"));
        }
        Ok(note)
    }

    /// Tests from tables, limits, procedures and figures.
    async fn design_fixed(
        &self,
        project: &str,
        plan: &Plan,
        ai: bool,
        notes: &mut Vec<String>,
        tracker: &Tracker,
    ) -> Result<usize> {
        tracker.stage(Stage::StandardRules);
        let d = plan.design();
        let mut tests: Vec<Designed> = plan.items.iter().flat_map(|i| d.tests(i, false)).collect();
        let questions = plan.items.iter().flat_map(|i| d.questions(i)).collect();
        self.store
            .keep_questions(project, &plan.std.id, questions)?;
        let new = |t: &Designed| !plan.used.tests.contains_key(&t.key);
        if ai {
            let mut figures: Vec<&mut Designed> = tests
                .iter_mut()
                .filter(|t| t.key.ends_with("|picture") && new(t))
                .collect();
            notes.extend(
                self.look_at_figures(project, plan, &mut figures, tracker)
                    .await?,
            );
        }
        let made = self.store.keep_designed(project, plan, tests)?;
        self.go_on(tracker)?;
        Ok(made)
    }

    /// Tests for written rules: from the AI, or as templates.
    async fn design_written(
        &self,
        project: &str,
        plan: &Plan,
        (ai, fresh): (bool, bool),
        notes: &mut Vec<String>,
        tracker: &Tracker,
    ) -> Result<usize> {
        let d = plan.design();
        let (ask, kept): (Vec<&Item>, Vec<&Item>) = plan
            .written()
            .into_iter()
            .partition(|i| ai && plan.std.may_send(&i.chapter));
        let templates: Vec<Designed> = kept.iter().flat_map(|i| d.tests(i, true)).collect();
        let mut made = self.store.keep_designed(project, plan, templates)?;
        if ai && !kept.is_empty() {
            notes.push(format!(
                "{} got templates instead of concrete steps, as their text may not be sent to the AI server.",
                several(kept.len(), "clause", "clauses")
            ));
        }
        if !ask.is_empty() {
            tracker.stage(Stage::StandardAi);
            let ask = ask.iter().flat_map(|i| plan.clauses(i)).collect();
            let (n, said) = self
                .design_rules(project, plan, ask, fresh, tracker)
                .await?;
            made += n;
            notes.extend(said);
        }
        Ok(made)
    }

    /// What the AI is told before the clauses: the standard, the product, answers of the team.
    fn standard_head(&self, plan: &Plan) -> String {
        let mut head = format!(
            "Standard: {} {} {}\n{}",
            plan.std.name,
            plan.std.title,
            plan.std.edition,
            ways_text(&plan.used.ways)
        );
        let answered = plan.used.questions.iter().filter(|q| !q.answer.is_empty());
        let answered: Vec<String> = answered
            .map(|q| format!("- {} → {}", q.text, q.answer))
            .collect();
        if !answered.is_empty() {
            head.push_str(&format!(
                "Answers of the team about the standard:\n{}\n",
                answered.join("\n")
            ));
        }
        head
    }

    /// The instructions with the style of the project's tests and what is known about it.
    async fn standard_system(&self, project: &str, system: &str, told: &str) -> String {
        let mut system = format!(
            "{system}{}{}",
            self.house_style().await,
            language_rule(&self.s.output_language)
        );
        let mut known = self.knowledge(project);
        // the clauses themselves are in the request
        known.clauses = Default::default();
        system.push_str(&known.text_for(told));
        system
    }

    /// What the standard is about, from its outline and its general chapters.
    async fn overview_of(
        &self,
        project: &str,
        plan: &Plan,
        told: whole::Told,
        tracker: &Tracker,
    ) -> Result<whole::Overview> {
        let system = format!(
            "{}{}",
            whole::OVERVIEW_SYSTEM,
            language_rule(&self.s.output_language)
        );
        let mut user = self.standard_head(plan);
        let there = plan.used.overview.iter().flat_map(|o| &o.aspects);
        let there: Vec<String> = there.map(|a| format!("- {}", a.title)).collect();
        if !there.is_empty() {
            user.push_str(&format!(
                "These aspects are covered already, add only others:\n{}\n",
                there.join("\n")
            ));
        }
        user.push_str(&format!("\n{}", told.text));
        let about = About {
            project: project.into(),
            source: format!("{} · overview", plan.std.name),
        };
        tracker.set_total(1);
        let ask = crate::ai::complete_json(self.ai.as_ref(), &system, &user);
        let r: whole::StandardOverview = tokio::select! {
            r = privacy::about(about, ask) => r?,
            _ = wait_cancelled(tracker) => return Err(Cancelled.into()),
        };
        tracker.batch_done(1, 0);
        Ok(whole::overview(plan, r, &told.marks))
    }

    /// Tests that go across the clauses of a standard, from the AI.
    async fn design_aspects(
        &self,
        project: &str,
        plan: &Plan,
        ask: &[whole::Aspect],
        tracker: &Tracker,
    ) -> Result<(usize, Vec<String>)> {
        let said: String = ask
            .iter()
            .map(|a| format!("{} {} ", a.title, a.why))
            .collect();
        let system = self
            .standard_system(project, whole::ASPECTS_SYSTEM, &said)
            .await;
        let mut head = self.standard_head(plan);
        if let Some(o) = &plan.used.overview {
            head.push_str(&whole::context(o));
        }
        head.push_str("\nASPECTS");
        let mut entries = vec![];
        let mut its = vec![];
        for (n, a) in ask.iter().enumerate() {
            let name = format!("A{}", n + 1);
            let (text, items) = whole::aspect_text(plan, a, &name);
            entries.push((name, text));
            its.push(items);
        }
        let learned = Learned::default();
        let q = Ask {
            project,
            system: &system,
            head: &head,
            fresh: false,
            learned: &learned,
            tracker,
        };
        let split = |r: whole::AspectDesign| {
            let its = r.aspects.into_iter();
            its.map(|a| (a.aspect.clone(), a)).collect::<Vec<_>>()
        };
        let made = AtomicUsize::new(0);
        let id = &plan.std.id;
        let keep = |at: usize, r: whole::AspectTests| -> Result<()> {
            let first = its[at].first().copied();
            self.store
                .keep_questions(project, id, asked_by(plan, first, &r.questions))?;
            let tests = whole::designed(plan, &ask[at], &its[at], r.tests);
            let n = self.store.keep_designed(project, plan, tests)?;
            made.fetch_add(n, Ordering::Relaxed);
            self.store.aspect_asked(project, id, &ask[at])
        };
        let n = entries.len();
        let about = About {
            project: project.into(),
            source: format!("{} · {}", plan.std.name, several(n, "aspect", "aspects")),
        };
        let work = self.ask_entries(&q, entries, ASPECTS_PER_CALL, split, keep);
        let (missing, why) = privacy::about(about, work).await?;
        self.go_on(tracker)?;
        Ok((
            made.load(Ordering::Relaxed),
            left_out(
                missing,
                "aspect of the whole standard has no tests",
                "aspects of the whole standard have no tests",
                why,
            ),
        ))
    }

    /// Tests for written rules, from the AI. Mandatory rules that no test checks are asked for
    /// once more.
    async fn design_rules(
        &self,
        project: &str,
        plan: &Plan,
        ask: Vec<Clause<'_>>,
        fresh: bool,
        tracker: &Tracker,
    ) -> Result<(usize, Vec<String>)> {
        let told: String = ask
            .iter()
            .map(|c| format!("{} {} ", c.item.title, clip(&c.item.text, 400)))
            .collect();
        let system = self.standard_system(project, RULES_SYSTEM, &told).await;
        let mut head = self.standard_head(plan);
        if let Some(o) = &plan.used.overview {
            head.push_str(&whole::context(o));
        }
        head.push_str("\nCLAUSES");
        let all = Clauses::of(plan);
        let learned = Learned::default();
        let q = Ask {
            project,
            system: &system,
            head: &head,
            fresh,
            learned: &learned,
            tracker,
        };
        let split = |r: RuleDesign| {
            r.clauses
                .into_iter()
                .map(|c| (c.clause.clone(), c))
                .collect::<Vec<_>>()
        };
        let made = AtomicUsize::new(0);
        let d = plan.design();
        let mut ask = ask;
        let mut notes = vec![];
        for again in [false, true] {
            let left: Mutex<Vec<Clause>> = Mutex::new(vec![]);
            let keep = |at: usize, r: ClauseTests| -> Result<()> {
                let c = &ask[at];
                let i = c.item;
                let (tests, checked) = rule_tests(&d, c, r.tests);
                let its = d.rules(i);
                let open = c.rules.iter().copied();
                let open: Vec<usize> = open
                    .filter(|n| its[*n].strength == Strength::Must && !checked.contains(n))
                    .collect();
                // a clause without any test has nothing a product can show
                if !tests.is_empty() && !open.is_empty() {
                    left.lock().unwrap().push(Clause {
                        item: i,
                        rules: open,
                        key: format!("{}|more", c.key),
                    });
                }
                let questions = asked_by(plan, Some(i), &r.questions);
                self.store
                    .keep_questions(project, &plan.std.id, questions)?;
                made.fetch_add(
                    self.store.keep_designed(project, plan, tests)?,
                    Ordering::Relaxed,
                );
                Ok(())
            };
            let entry = |(n, c): (usize, &Clause)| {
                let name = format!("C{}", n + 1);
                let mut text = clause_text(plan, &all, c, &name);
                if again {
                    text.push_str("\nThe other rules of this clause have tests already. Design tests for the rules listed above only.");
                }
                (name, text)
            };
            let entries: Vec<(String, String)> = ask.iter().enumerate().map(entry).collect();
            let n = entries.len();
            let about = About {
                project: project.into(),
                source: format!("{} · {}", plan.std.name, several(n, "clause", "clauses")),
            };
            let work = self.ask_entries(&q, entries, CLAUSES_PER_CALL, split, keep);
            let (missing, why) = privacy::about(about, work).await?;
            self.go_on(tracker)?;
            if missing == n && !again {
                return Err(no_answers("clauses", n, why));
            }
            if !again {
                notes.extend(left_out(
                    missing,
                    "clause has no tests",
                    "clauses have no tests",
                    why,
                ));
            }
            let mut left = left.into_inner().unwrap();
            left.sort_by_key(|c| c.item.id);
            if again {
                notes.extend(not_checked(plan, &left));
            }
            ask = left;
            if ask.is_empty() {
                break;
            }
        }
        Ok((made.load(Ordering::Relaxed), notes))
    }

    /// What to compare in each figure, from a model that reads pictures.
    async fn look_at_figures(
        &self,
        project: &str,
        plan: &Plan,
        tests: &mut [&mut Designed],
        tracker: &Tracker,
    ) -> Result<Vec<String>> {
        let chapter = |t: &Designed| {
            plan.items
                .iter()
                .find(|i| Some(&i.id) == t.items.first())
                .map(|i| i.chapter.as_str())
        };
        let mut its: Vec<&mut &mut Designed> = tests
            .iter_mut()
            .filter(|t| chapter(t).is_some_and(|c| plan.std.may_send(c)))
            .collect();
        its.truncate(FIGURES);
        let Some(doc) = self
            .store
            .standard_file(&plan.std)
            .filter(|_| !its.is_empty())
        else {
            return Ok(vec![]);
        };
        if !crate::pictures::readable(&self.store, self.ai.as_ref(), &self.s)
            .await
            .unwrap_or(false)
        {
            return Ok(vec![]);
        }
        tracker.stage(Stage::StandardFigures);
        tracker.set_total(its.len());
        let file = super::File::open(std::sync::Arc::new(doc))?;
        let system = format!("{FIGURE_SYSTEM}{}", language_rule(&self.s.output_language));
        let mut unread = 0;
        for t in its {
            if tracker.cancelled() || tracker.over_budget() {
                break;
            }
            let Some(src) = t.test.source.clone() else {
                continue;
            };
            let Some(crop) = src.pictures.first() else {
                tracker.batch_done(1, 0);
                continue;
            };
            let at = format!("{} {}", src.name, src.clause);
            let user = format!("The figure: {at}\n{}", t.test.title);
            let fp = fingerprint(&[&system, &user, &plan.std.hash, &self.ai.picture_model()]);
            let item = format!("standard-figure:{}", &fp[..16]);
            let known = self.store.cached_result(project, &item, &fp)?;
            let known = known.and_then(|v| serde_json::from_value::<FigureChecks>(v).ok());
            let found = match known {
                Some(f) => Ok(f),
                None => {
                    let picture =
                        super::picture(&file, &plan.std, (crop.page, Some(crop.place)), 2.0);
                    let picture = match picture {
                        Ok(p) => vec![Picture::png(p)],
                        Err(e) => {
                            tracing::warn!("{at} cannot be drawn: {e:#}");
                            tracker.batch_done(0, 1);
                            continue;
                        }
                    };
                    let about = About {
                        project: project.into(),
                        source: at.clone(),
                    };
                    let ask = complete_pictures::<FigureChecks>(
                        self.ai.as_ref(),
                        &system,
                        &user,
                        &picture,
                    );
                    let r = privacy::about(about, ask).await;
                    if let Ok(f) = &r {
                        let _ = self.store.put_cached_result(project, &item, &fp, &json!(f));
                    }
                    r
                }
            };
            match found {
                Ok(f) => {
                    let rows: Vec<Vec<String>> = f
                        .features
                        .iter()
                        .map(|x| x.trim())
                        .filter(|x| !x.is_empty())
                        .take(15)
                        .map(|x| vec![x.to_string()])
                        .collect();
                    let name = match plan.lang {
                        Lang::En => "What to compare",
                        Lang::Tr => "Karşılaştırılacak özellik",
                    };
                    t.test.cases = (!rows.is_empty()).then(|| Cases {
                        columns: vec![name.into()],
                        rows,
                    });
                    t.by_ai = true;
                    tracker.batch_done(1, 0);
                }
                Err(e) => {
                    tracing::warn!("{at} was not described: {e:#}");
                    unread += 1;
                    tracker.batch_done(0, 1);
                }
            }
        }
        Ok(match unread {
            0 => vec![],
            n => vec![format!(
                "{} compared without a list of features: the AI could not read them.",
                several(n, "figure is", "figures are")
            )],
        })
    }
}

impl Store {
    /// Forget the tests of some items, with their drafts that nobody has changed or approved.
    /// Tests across several clauses stay.
    pub fn drop_designed(&self, project: &str, id: &str, items: &[u32]) -> Result<()> {
        self.drop_tests(project, id, |k, m| {
            !k.starts_with(whole::ALL) && m.items.iter().any(|i| items.contains(i))
        })
    }

    pub(super) fn drop_tests(
        &self,
        project: &str,
        id: &str,
        which: impl Fn(&str, &Made) -> bool,
    ) -> Result<()> {
        let u = self.the_use(project, id)?;
        let mut gone = vec![];
        let mut drafts = vec![];
        for (k, m) in u.tests.iter().filter(|(k, m)| which(k, m)) {
            match self.get_draft(m.draft)? {
                Some(d) if d.status == "draft" && d.created_at == d.updated_at => {
                    drafts.push(d.id);
                    gone.push(k.clone());
                }
                None => gone.push(k.clone()),
                _ => {}
            }
        }
        self.delete_drafts(project, &drafts)?;
        self.change_use(project, id, |u| {
            u.tests.retain(|k, _| !gone.contains(k));
            Ok(())
        })
    }
}

/// The kind of a designed test, from its key.
pub fn kind_name(key: &str) -> Option<&'static str> {
    const KINDS: [&str; 21] = [
        "aspect",
        "scope",
        "levels",
        "together",
        "general",
        "throughout",
        "values",
        "not-listed",
        "pictures",
        "picture",
        "fields",
        "fields-wrong",
        "order",
        "rows",
        "combined",
        "limits",
        "steps",
        "steps-wrong",
        "conditions",
        "given",
        "rule",
    ];
    key.split('|')
        .skip(1)
        .find_map(|p| KINDS.iter().find(|k| **k == p).copied())
}

fn several(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cases_of_the_ai_are_a_table() {
        let c = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let t = cases_of(
            &c(&["Size", "Expected"]),
            &c(&[
                "| 1 | shown |",
                "--- | ---",
                "Size | Expected",
                "2",
                "3 | a | b",
            ]),
        )
        .unwrap();
        assert_eq!(
            t.rows,
            [["1", "shown"], ["2", ""], ["3", "a | b"]].map(|r| r.map(String::from).to_vec())
        );
        let t = cases_of(&c(&["Size | Expected"]), &c(&["1 | x"])).unwrap();
        assert_eq!(t.columns, ["Size", "Expected"]);
        assert!(cases_of(&[], &c(&["1 | x"])).is_none());
        assert!(cases_of(&c(&["A"]), &[]).is_none());
    }
}
