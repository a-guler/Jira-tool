//! Design the tests of a standard for a project: tables, limits and procedures by fixed rules
//! (`design`), written rules by the AI when their chapter may be sent, else from a template. The
//! tests go to the project's test drafts, where they are reviewed like all others.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::design::{self, Design, Designed};
use super::read::{Item, Kind, Strength};
use super::{missing, wrong, Made, Question, Standard, Use, Way};
use crate::ai::{complete_pictures, Learned, Picture};
use crate::analyzer::{clip, fingerprint, language_rule, Analyzer};
use crate::models::{Cases, SuggestedTest};
use crate::privacy::{self, About};
use crate::progress::{Stage, Tracker};
use crate::signoff::Lang;
use crate::specplan::{left_out, no_answers, or, steps_of, DesignedStep, Question as Ask};
use crate::store::Store;

/// Clauses in one request, and figures the AI looks at in one run.
const CLAUSES_PER_CALL: usize = 4;
const FIGURES: usize = 40;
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
fn cases_of(columns: &[String], rows: &[String]) -> Option<Cases> {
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
struct Plan {
    std: Standard,
    used: Use,
    marks: BTreeMap<u32, String>,
    items: Vec<Item>,
    /// Definitions that may be sent
    terms: Vec<(String, String)>,
    lang: Lang,
}

impl Plan {
    fn design(&self) -> Design<'_> {
        Design {
            std: &self.std,
            ways: &self.used.ways,
            from: self.used.from,
            lang: self.lang,
            marks: &self.marks,
            open: self
                .used
                .questions
                .iter()
                .find(|q| q.id == design::NOT_LISTED)
                .map_or("", |q| &q.answer),
        }
    }

    fn mark(&self, i: &Item) -> &str {
        self.marks.get(&i.id).map_or("", String::as_str)
    }

    /// Whether the tests for the written rules of an item are there.
    fn has_rules(&self, i: &Item) -> bool {
        let start = format!("{}|", self.mark(i));
        self.used.tests.keys().any(|k| {
            let of = k.strip_prefix(&start);
            of.is_some_and(|k| {
                ["rule|", "conditions|", "ai|"]
                    .iter()
                    .any(|p| k.starts_with(p))
            })
        })
    }

    /// The items whose written rules need tests from the AI or a template: what fixed rules
    /// cannot work out.
    fn written(&self) -> Vec<&Item> {
        let d = self.design();
        let its = self
            .items
            .iter()
            .filter(|i| i.table.is_none() && !d.rules(i).is_empty());
        let its = its.filter(|i| i.content != super::Content::Info);
        let left = its.filter(|i| !self.has_rules(i));
        left.filter(|i| {
            d.tests(i, false)
                .iter()
                .all(|t| t.key.ends_with("|picture"))
        })
        .collect()
    }
}

/// A clause as the AI gets it.
fn clause_text(plan: &Plan, i: &Item, name: &str) -> String {
    let d = plan.design();
    let mut t = format!("=== {name}: {}", plan.std.number_of(i));
    if !i.title.is_empty() {
        t.push_str(&format!(" {}", i.title));
    }
    t.push_str("\nRules:");
    let mut told = 0;
    for (n, r) in d.rules(i).iter().enumerate() {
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
            .into_iter()
            .filter(|i| used.has(i) && i.kind != Kind::Definition)
            .collect();
        Ok(Plan {
            std,
            used,
            marks,
            items,
            terms,
            lang: Lang::of(&self.s.output_language),
        })
    }

    /// What designing the tests would do: how many there are, what goes to the AI.
    pub fn standard_design_preview(&self, project: &str, id: &str) -> Result<Value> {
        let plan = self.standard_plan(project, id)?;
        let d = plan.design();
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        let mut new = 0;
        for i in &plan.items {
            for t in d.tests(i, false) {
                if !plan.used.tests.contains_key(&t.key) {
                    new += 1;
                    let kind = t.key.rsplit('|').find(|k| {
                        !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                    });
                    *kinds
                        .entry(
                            kind_name(&t.key)
                                .unwrap_or(kind.unwrap_or("other"))
                                .to_string(),
                        )
                        .or_default() += 1;
                }
            }
        }
        let written = plan.written();
        let (sent, kept): (Vec<&Item>, Vec<&Item>) =
            written.iter().partition(|i| plan.std.may_send(&i.chapter));
        let rules = |of: &[&Item]| of.iter().map(|i| d.rules(i).len()).sum::<usize>();
        let masks = privacy::Masks::of(&self.s);
        let mut masks = masks.session();
        let text: Vec<Value> = sent
            .iter()
            .take(200)
            .map(|i| {
                let t = clause_text(&plan, i, "C");
                let t = t.trim_start_matches("=== C: ").to_string();
                json!({"clause": plan.std.number_of(i), "page": i.page, "text": masks.mask(&t)})
            })
            .collect();
        Ok(json!({
            "applies": plan.items.iter().filter(|i| i.content != super::Content::Info).count(),
            "have": plan.used.tests.len(),
            "new": new,
            "kinds": kinds,
            "written": { "clauses": written.len(), "rules": rules(&written) },
            "sent": { "clauses": sent.len(), "rules": rules(&sent), "texts": text },
            "kept": { "clauses": kept.len(), "rules": rules(&kept) },
            "locked": plan.std.is_locked(),
            "ways": plan.used.ways,
        }))
    }

    /// Design the tests that are not there yet. `only`: design the tests of these items again;
    /// their drafts that nobody has changed are replaced. `ai`: the AI writes the tests for
    /// written rules (false: templates).
    pub async fn design_standard(
        &self,
        project: &str,
        id: &str,
        only: &[u32],
        ai: bool,
        tracker: &Tracker,
    ) -> Result<String> {
        if !only.is_empty() {
            self.store.drop_designed(project, id, only)?;
        }
        let mut plan = self.standard_plan(project, id)?;
        if !only.is_empty() {
            plan.items.retain(|i| only.contains(&i.id));
        }
        if plan.items.is_empty() {
            return Err(wrong(
                "Choose first which chapters of the standard apply to the product.",
            ));
        }
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        tracker.stage(Stage::StandardRules);
        let d = plan.design();
        let mut tests: Vec<Designed> = plan.items.iter().flat_map(|i| d.tests(i, false)).collect();
        let questions = plan.items.iter().flat_map(|i| d.questions(i)).collect();
        self.store.keep_questions(project, id, questions)?;
        let mut notes: Vec<String> = vec![];
        let new = |t: &Designed| !plan.used.tests.contains_key(&t.key);
        if ai {
            let mut figures: Vec<&mut Designed> = tests
                .iter_mut()
                .filter(|t| t.key.ends_with("|picture") && new(t))
                .collect();
            notes.extend(
                self.look_at_figures(project, &plan, &mut figures, tracker)
                    .await?,
            );
        }
        let mut made = self.store.keep_designed(project, &plan, tests)?;
        self.go_on(tracker)?;

        let written = plan.written();
        let (ask, kept): (Vec<&Item>, Vec<&Item>) = written
            .into_iter()
            .partition(|i| ai && plan.std.may_send(&i.chapter));
        let templates: Vec<Designed> = kept.iter().flat_map(|i| d.tests(i, true)).collect();
        made += self.store.keep_designed(project, &plan, templates)?;
        if ai && !kept.is_empty() {
            notes.push(format!(
                "{} got templates instead of concrete steps, as their text may not be sent to the AI server.",
                several(kept.len(), "clause", "clauses")
            ));
        }
        if !ask.is_empty() {
            tracker.stage(Stage::StandardAi);
            let (n, said) = self
                .design_rules(project, &plan, &ask, !only.is_empty(), tracker)
                .await?;
            made += n;
            notes.extend(said);
        }
        self.go_on(tracker)?;
        self.remember_pace(tracker);
        let mut note = match made {
            0 => "No new tests: everything that applies has its tests.".to_string(),
            n => format!("{} added to the test drafts.", several(n, "test", "tests")),
        };
        for n in notes {
            note.push_str(&format!("\n{n}"));
        }
        Ok(note)
    }

    /// Tests for written rules, from the AI.
    async fn design_rules(
        &self,
        project: &str,
        plan: &Plan,
        ask: &[&Item],
        fresh: bool,
        tracker: &Tracker,
    ) -> Result<(usize, Vec<String>)> {
        let mut system = format!(
            "{RULES_SYSTEM}{}{}",
            self.house_style().await,
            language_rule(&self.s.output_language)
        );
        let told: String = ask
            .iter()
            .map(|i| format!("{} {} ", i.title, clip(&i.text, 400)))
            .collect();
        let mut known = self.knowledge(project);
        // the clauses themselves are in the request
        known.clauses = Default::default();
        system.push_str(&known.text_for(&told));
        let mut head = format!(
            "Standard: {} {}\n{}",
            plan.std.name,
            plan.std.title,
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
        head.push_str("\nCLAUSES");
        let entry = |(n, i): (usize, &&Item)| {
            let name = format!("C{}", n + 1);
            let text = clause_text(plan, i, &name);
            (name, text)
        };
        let entries: Vec<(String, String)> = ask.iter().enumerate().map(entry).collect();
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
        let keep = |at: usize, c: ClauseTests| -> Result<()> {
            let i = ask[at];
            let its = d.rules(i);
            let mut out: Vec<Designed> = vec![];
            for (n, t) in c.tests.into_iter().enumerate() {
                let steps = steps_of(t.steps);
                if t.title.trim().is_empty() || steps.is_empty() {
                    continue;
                }
                let named: BTreeSet<usize> = t
                    .rules
                    .iter()
                    .flat_map(|r| crate::specplan::numbers(r))
                    .collect();
                let rules: Vec<_> = its
                    .iter()
                    .enumerate()
                    .filter(|(n, _)| named.contains(&(n + 1)))
                    .map(|x| x.1)
                    .collect();
                let rules = if rules.is_empty() {
                    its.iter().collect()
                } else {
                    rules
                };
                let strongest = rules
                    .iter()
                    .map(|r| r.strength)
                    .max()
                    .unwrap_or(Strength::Should);
                let said: Vec<&str> = rules.iter().map(|r| r.text.as_str()).collect();
                out.push(d.written(
                    i,
                    &format!("ai|{n}"),
                    SuggestedTest {
                        title: t.title.trim().to_string(),
                        scenario: clip(&said.join(" / "), 600),
                        test_type: or(&t.test_type, "functional").to_lowercase(),
                        priority: design::priority(strongest).into(),
                        preconditions: t.preconditions.trim().to_string(),
                        cases: cases_of(&t.case_columns, &t.cases),
                        steps,
                        ..Default::default()
                    },
                ));
            }
            let questions = c
                .questions
                .iter()
                .map(|q| q.trim())
                .filter(|q| !q.is_empty());
            let questions = questions.map(|q| Question {
                id: fingerprint(&[q])[..10].to_string(),
                item: i.id,
                at: plan.std.number_of(i),
                text: clip(q, 400),
                answer: String::new(),
            });
            self.store
                .keep_questions(project, &plan.std.id, questions.collect())?;
            made.fetch_add(
                self.store.keep_designed(project, plan, out)?,
                Ordering::Relaxed,
            );
            Ok(())
        };
        let n = entries.len();
        let about = About {
            project: project.into(),
            source: format!("{} · {}", plan.std.name, several(n, "clause", "clauses")),
        };
        let work = self.ask_entries(&q, entries, CLAUSES_PER_CALL, split, keep);
        let (missing, why) = privacy::about(about, work).await?;
        self.go_on(tracker)?;
        if missing == n {
            return Err(no_answers("clauses", n, why));
        }
        Ok((
            made.load(Ordering::Relaxed),
            left_out(missing, "clause has no tests", "clauses have no tests", why),
        ))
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
    pub fn drop_designed(&self, project: &str, id: &str, items: &[u32]) -> Result<()> {
        let u = self.the_use(project, id)?;
        let mut gone = vec![];
        let mut drafts = vec![];
        for (k, m) in u
            .tests
            .iter()
            .filter(|(_, m)| m.items.iter().any(|i| items.contains(i)))
        {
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
    const KINDS: [&str; 14] = [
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
