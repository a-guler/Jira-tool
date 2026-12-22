//! Clauses of the standards a project uses, for the prompts about stories, tests and bugs: only
//! what applies to the product and may be sent.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;

use super::design::clip;
use super::*;

/// Clauses in one prompt, and their characters together.
const MOST: usize = 5;
const ROOM: usize = 2_600;
const ONE: usize = 700;
/// A clause is about the same thing when it shares this many words, …
const SHARED: usize = 3;
/// … and is this much like it (1: the same words).
const ENOUGH: f64 = 0.16;
/// Tables of fields up to this many rows are looked through row by row.
const ROWS: usize = 200;
/// Words of the title say more than those of the text.
const TITLE: f64 = 2.0;
/// A code of a table must be at least this long to be recognised in a text.
const CODE: usize = 5;

#[derive(Debug, Clone, Default)]
struct Clause {
    /// "MIL-STD-2525C, 5.3.4.10, page 29"
    at: String,
    standard: String,
    number: String,
    text: String,
    title: BTreeSet<String>,
    words: BTreeSet<String>,
}

/// See [`Clauses::text_for`].
#[derive(Debug, Clone, Default)]
pub struct Clauses {
    all: Vec<Clause>,
    /// In how many clauses a word is
    often: HashMap<String, usize>,
    /// The rows of code tables, by their code
    codes: HashMap<String, String>,
    /// Terms the standards define
    pub terms: Vec<(String, String)>,
}

/// The words that say what a text is about, without their endings.
fn words(t: &str) -> BTreeSet<String> {
    const COMMON: &[&str] = &[
        "shall", "should", "with", "that", "this", "from", "have", "been", "when", "then", "will",
        "must", "each", "into", "only", "they", "them", "their", "other", "which", "used", "using",
        "than", "these", "those", "where", "there", "also", "such", "given", "table", "figure",
        "able", "want", "user", "given", "more", "some", "what", "about", "after", "before",
        "standard", "appendix", "defined", "required", "system",
    ];
    plain(t)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            w.chars().count() > 3 && !COMMON.contains(w) && !w.chars().all(|c| c.is_ascii_digit())
        })
        .map(|w| {
            let w = ["ies", "ing", "ed", "es", "s"]
                .iter()
                .find_map(|e| w.strip_suffix(e).filter(|r| r.chars().count() > 3))
                .unwrap_or(w);
            w.trim_end_matches('e').to_string()
        })
        .collect()
}

/// The numbers and codes named in a text: "5.3.4.10", "A-III", "SFGPUCI-----".
fn named(t: &str) -> impl Iterator<Item = &str> {
    let edge = |c: char| c.is_whitespace() || "()[]{},;:\"'“”‘’!?=<>|/`".contains(c);
    t.split(edge)
        .map(|w| w.trim_end_matches('.'))
        .filter(|w| !w.is_empty())
}

/// Whether a code of a table with open places ("S*G*UCI---*****") stands for `n`.
fn fits(code: &str, n: &str) -> bool {
    code.contains('*')
        && code.chars().count() == n.chars().count()
        && code.chars().zip(n.chars()).all(|(c, x)| c == '*' || c == x)
}

impl Clauses {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty() && self.codes.is_empty()
    }

    fn add(&mut self, s: &Standard, i: &Item) {
        let at = format!("{}, {}, page {}", s.name, s.number_of(i), i.page);
        if let Some(t) = i
            .table
            .as_ref()
            .filter(|_| matches!(i.content, Content::Codes | Content::Pictures))
        {
            for r in &t.rows {
                let code = t.code_of(r);
                let telling = code.chars().any(char::is_alphabetic)
                    && code.chars().filter(|c| c.is_alphanumeric()).count() > 2;
                if code.chars().count() < CODE || code.contains(' ') || !telling {
                    continue;
                }
                let page = if r.page > 0 { r.page } else { i.page };
                let cells: Vec<String> = t
                    .columns
                    .iter()
                    .zip(&r.cells)
                    .filter(|(_, v)| !v.trim().is_empty())
                    .map(|(c, v)| format!("{}: {}", c.name, v.trim()))
                    .collect();
                let row = format!(
                    "[{}, {}, page {page}] {}",
                    s.name,
                    s.number_of(i),
                    clip(&cells.join("; "), 300)
                );
                self.codes.entry(code.to_uppercase()).or_insert(row);
            }
        }
        let mut text = i.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let its = words(&format!("{} {text}", i.title));
        if let (true, Some(t)) = (text.is_empty(), &i.table) {
            let names: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
            text = format!("A table with {} rows: {}", t.rows.len(), names.join(", "));
        }
        let title = if i.title.is_empty() {
            String::new()
        } else {
            format!("{}. ", i.title.trim_end_matches('.'))
        };
        self.put(Clause {
            at,
            standard: plain(&s.name),
            number: i.number.clone(),
            text: format!("{title}{text}"),
            title: words(&i.title),
            words: its,
        });
        // each row of a table of fields or values says something of its own
        let Some(t) = i.table.as_ref().filter(|t| {
            matches!(i.content, Content::Fields | Content::Values) && t.rows.len() <= ROWS
        }) else {
            return;
        };
        for r in &t.rows {
            let page = if r.page > 0 { r.page } else { i.page };
            let cells: Vec<String> = t
                .columns
                .iter()
                .zip(&r.cells)
                .filter(|(_, v)| !v.trim().is_empty())
                .map(|(c, v)| format!("{}: {}", c.name, v.trim()))
                .collect();
            let text = cells
                .join("; ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            self.put(Clause {
                at: format!("{}, {}, page {page}", s.name, s.number_of(i)),
                standard: plain(&s.name),
                number: String::new(),
                title: words(&t.name_of(r)),
                words: words(&r.cells.join(" ")),
                text,
            });
        }
    }

    fn put(&mut self, c: Clause) {
        for w in &c.words {
            *self.often.entry(w.clone()).or_default() += 1;
        }
        self.all.push(c);
    }

    /// The clauses that may apply to what a text is about: those it names, the codes it uses, and
    /// those with the same special words. "": none.
    pub fn text_for(&self, about: &str) -> String {
        if self.is_empty() {
            return String::new();
        }
        let its = words(about);
        let low = plain(about);
        let as_written: BTreeSet<&str> = named(about).collect();
        let named: BTreeSet<String> = as_written.iter().map(|w| w.to_uppercase()).collect();
        let total = self.all.len() as f64;
        let weight = |w: &String| {
            (1.0 + total / self.often.get(w).copied().unwrap_or(1) as f64)
                .ln()
                .powi(2)
        };
        let of = |c: &Clause, w: &String| {
            if c.title.contains(w) {
                weight(w) * TITLE
            } else {
                weight(w)
            }
        };
        // words no clause has say nothing about the clauses
        let asked: f64 = its
            .iter()
            .filter(|w| self.often.contains_key(*w))
            .map(weight)
            .sum();
        let mut found: Vec<(f64, &Clause)> = vec![];
        for c in &self.all {
            // "5.3" alone may be a version: then the standard must be named too
            let number = c.number.to_uppercase();
            let number = number
                .strip_prefix("TABLE ")
                .or(number.strip_prefix("FIGURE "))
                .unwrap_or(&number);
            let sure = number.matches('.').count() > 1 || low.contains(&c.standard);
            if sure && !number.is_empty() && named.contains(number) {
                found.push((1000.0, c));
                continue;
            }
            let shared: Vec<&String> = c.words.intersection(&its).collect();
            // its whole title, and a word more
            let titled =
                !c.title.is_empty() && c.title.is_subset(&its) && shared.len() > c.title.len();
            if shared.len() < SHARED && !titled {
                continue;
            }
            let got: f64 = shared.into_iter().map(|w| of(c, w)).sum();
            let all: f64 = c.words.iter().map(|w| of(c, w)).sum();
            let like = got / (asked * all).sqrt();
            if like >= if titled { ENOUGH / 2.0 } else { ENOUGH } {
                found.push((like, c));
            }
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        // a code that is an ordinary word counts only as it is written in the table
        let word =
            |n: &String| n.chars().all(char::is_alphabetic) && !as_written.contains(n.as_str());
        let mut rows: Vec<&String> = vec![];
        for n in named
            .iter()
            .filter(|n| n.chars().count() >= CODE && !word(n))
        {
            let open = || {
                self.codes
                    .iter()
                    .filter(|(c, _)| fits(c, n))
                    .max_by_key(|(c, _)| c.chars().filter(|c| *c != '*').count())
            };
            rows.extend(self.codes.get(n).or_else(|| open().map(|x| x.1)));
        }
        let mut lines: Vec<String> = rows
            .into_iter()
            .take(MOST)
            .map(|r| format!("- {r}"))
            .collect();
        let mut room = ROOM.saturating_sub(lines.iter().map(String::len).sum());
        for (_, c) in found.into_iter().take(MOST) {
            let l = format!("- [{}] {}", c.at, clip(&c.text, ONE));
            if l.len() > room {
                break;
            }
            room -= l.len();
            lines.push(l);
        }
        if lines.is_empty() {
            return String::new();
        }
        format!(
            "Clauses of standards the product follows that may apply (where an expected result follows from one, name the standard, clause and page as given in the brackets; ignore those that do not fit):\n{}",
            lines.join("\n")
        )
    }
}

impl Store {
    /// What the project's standards say, as far as it applies and may be sent.
    pub fn clauses_of(&self, project: &str) -> Result<Clauses> {
        let mut out = Clauses::default();
        let mut terms: BTreeMap<String, (String, String)> = BTreeMap::new();
        for (id, v) in self.standards()? {
            let u = self.the_use(project, &id)?;
            if !u.applies() {
                continue;
            }
            let s: Standard = serde_json::from_value(v)?;
            let items = self.items_of(&id, None)?;
            let open: Vec<Item> = items
                .into_iter()
                .filter(|i| s.may_send(&i.chapter))
                .collect();
            for (t, m) in Store::defined_in(&open) {
                let m = m.split_whitespace().collect::<Vec<_>>().join(" ");
                terms
                    .entry(plain(t))
                    .or_insert((t.to_string(), format!("{} ({})", clip(&m, 300), s.name)));
            }
            for i in open
                .iter()
                .filter(|i| i.content != Content::Info && u.has(i))
            {
                out.add(&s, i);
            }
        }
        out.terms = terms.into_values().collect();
        Ok(out)
    }
}
