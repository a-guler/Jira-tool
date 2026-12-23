//! Standards that are not a PDF: Word files, web pages and text files, whose headings make the
//! chapters, and Excel or CSV files, whose sheets are tables or lists of requirements.
use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::{bail, Result};
use regex::Regex;

use super::read::{
    caption, classify, heading_of, in_capitals, marked_as, part_of, Chapter, Item, Kind, Number,
    Part, Reading, EDITION, NAME,
};
use super::tables::{self, Column, Row, Table};
use crate::specread::{self, Block};

/// Rows of a sheet as a table: its first row with more than one cell names the columns.
pub fn table(rows: &[Vec<String>]) -> Option<Table> {
    let filled = |r: &&Vec<String>| r.iter().filter(|c| !c.trim().is_empty()).count();
    let wide = rows.iter().map(|r| filled(&r)).max()?;
    let need = wide.div_ceil(2).max(1);
    let head = rows.iter().position(|r| filled(&r) >= need)?;
    let last = |r: &Vec<String>| {
        r.iter()
            .rposition(|c| !c.trim().is_empty())
            .map_or(0, |i| i + 1)
    };
    let cols = rows[head..].iter().map(last).max()?;
    let cell =
        |r: &Vec<String>, c: usize| r.get(c).map(|t| t.trim().to_string()).unwrap_or_default();
    let mut t = Table {
        columns: (0..cols)
            .map(|c| Column {
                name: cell(&rows[head], c),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    for r in rows[head + 1..].iter().filter(|r| filled(r) > 0) {
        t.rows.push(Row {
            cells: (0..cols).map(|c| cell(r, c)).collect(),
            ..Default::default()
        });
    }
    if t.rows.is_empty() {
        return None;
    }
    t.roles();
    Some(t)
}

/// The first sheet with a table, to fill in or replace a table of a standard.
pub fn first_table(name: &str, bytes: &[u8]) -> Result<Table> {
    let sheets = specread::rows_of(name, bytes)?;
    match sheets.iter().find_map(|(_, rows)| table(rows)) {
        Some(t) => Ok(t),
        None => bail!("this file has no table: the first row names the columns, the rows below it are the entries"),
    }
}

struct Building {
    out: Reading,
    ids: HashSet<String>,
    /// The last clause is complete: the text that follows does not belong to it
    shut: bool,
}

impl Building {
    fn chapter(&mut self, number: &str, title: &str, level: u8) {
        self.shut = false;
        let above = self.out.chapters.iter().rev().find(|c| c.level < level);
        let aside = title.trim_end().ends_with(')');
        let own = part_of(title).filter(|p| level < 3 || aside || *p != Part::Info);
        let part = own.or(above.map(|c| c.part).filter(|p| *p != Part::Main));
        let mut id = match number {
            "" => format!("s{}", self.out.chapters.len() + 1),
            n => n.to_string(),
        };
        while !self.ids.insert(id.clone()) {
            id.push('\'');
        }
        self.out.chapters.push(Chapter {
            id,
            number: number.into(),
            title: title.into(),
            level,
            part: part.unwrap_or_default(),
            annex: number.len() == 1 && number.chars().all(char::is_alphabetic),
            ..Default::default()
        });
    }

    fn item(&mut self, i: Item) {
        if self.out.chapters.is_empty() {
            self.chapter("", "", 1);
        }
        let chapter = self
            .out
            .chapters
            .last()
            .map(|c| c.id.clone())
            .unwrap_or_default();
        self.out.items.push(Item { chapter, ..i });
    }

    fn clause(&mut self, number: &str, title: &str, text: &str) {
        self.shut = false;
        self.item(Item {
            kind: Kind::Clause,
            number: number.into(),
            title: title.into(),
            text: text.into(),
            ..Default::default()
        });
    }

    /// More text of the clause that is open.
    fn text(&mut self, t: &str) {
        let here = self.out.chapters.last().map(|c| c.id.clone());
        let shut = std::mem::take(&mut self.shut);
        match self.out.items.last_mut().filter(|_| !shut) {
            Some(i) if i.kind == Kind::Clause && Some(&i.chapter) == here.as_ref() => {
                if !i.text.is_empty() {
                    i.text.push('\n');
                }
                i.text.push_str(t);
            }
            _ => {
                let (n, title) = match self.out.chapters.last() {
                    Some(c) => (c.number.clone(), c.title.clone()),
                    None => Default::default(),
                };
                self.clause(&n, &title, t);
            }
        }
    }
}

/// "4.2.1 Title. The system shall …": the title and the text of a numbered paragraph.
fn split(rest: &str) -> (&str, &str) {
    let end = rest.find(". ").filter(|i| *i < 80);
    match end {
        Some(i) if super::read::strength(&rest[..i]).is_none() => {
            (&rest[..i], rest[i + 2..].trim())
        }
        _ => ("", rest),
    }
}

/// Letters and digits only, to know a title again in the contents.
fn bare(t: &str) -> String {
    let t = t.trim_end_matches(|c: char| c.is_ascii_digit() || " .\t".contains(c));
    let t = t.chars().filter(|c| c.is_alphanumeric());
    t.flat_map(char::to_lowercase).collect()
}

impl Building {
    /// A list of requirements in a sheet: its columns can name the chapters.
    fn listed(&mut self, sheet: &str, all: Vec<tables::Listed>) {
        let mut open: Vec<(String, String)> = vec![];
        for r in all {
            let above: Vec<(String, String)> = (r.above.into_iter())
                .filter(|(n, t)| !n.is_empty() || !t.is_empty())
                .take(3)
                .collect();
            if self.out.chapters.is_empty() && above.is_empty() {
                self.chapter("", sheet, 1);
            }
            let same = above.iter().zip(&open).take_while(|(a, b)| a == b).count();
            for (k, (n, t)) in above.iter().enumerate().skip(same) {
                self.chapter(n, t, k as u8 + 1);
            }
            open = above;
            self.item(Item {
                number: r.number,
                title: r.title,
                text: r.text,
                level: r.level,
                ..Default::default()
            });
        }
    }

    fn sheets(&mut self, sheets: Vec<(String, Vec<Vec<String>>)>) {
        let cells = sheets.iter().flat_map(|s| s.1.iter().flatten());
        self.out.wording.capitals = in_capitals(cells.map(String::as_str));
        for (sheet, rows) in sheets {
            let Some(t) = table(&rows) else { continue };
            if let Some(all) = tables::requirements(&t, self.out.wording) {
                self.listed(&sheet, all);
                continue;
            }
            self.chapter("", &sheet, 1);
            self.item(Item {
                kind: Kind::Table,
                title: sheet,
                table: Some(t),
                ..Default::default()
            });
        }
    }

    /// A table of a text. `named`: its caption, number and title.
    fn table(&mut self, rows: &[Vec<String>], head: Option<bool>, named: Option<(String, String)>) {
        if let Some(f) = tables::framed(rows) {
            self.clause(&f.number, &f.title, &f.text);
            self.shut = true;
            return;
        }
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        // "Status | Published": what is said about one thing, not a list of things
        let about = |r: &Vec<String>| {
            let cell = |c: usize| r.get(c).map_or(0, |t| t.chars().count());
            cell(0) < 40 && cell(1) > 0
        };
        let list = head.is_none()
            && cols == 2
            && rows.len() < 13
            && rows.iter().all(about)
            && rows.iter().any(|r| r[1].chars().count() > 60);
        let t = if list { None } else { table(rows) };
        let Some(t) = t else {
            for (l, _) in rows.iter().filter_map(|r| tables::frame_line(r)) {
                self.text(&l);
            }
            return;
        };
        let here = self.out.chapters.last();
        let own = || {
            here.map_or((String::new(), String::new()), |c| {
                (c.number.clone(), c.title.clone())
            })
        };
        let (number, title) = named.unwrap_or_else(own);
        self.item(Item {
            kind: Kind::Table,
            number,
            title,
            table: Some(t),
            ..Default::default()
        });
        self.shut = true;
    }

    fn blocks(&mut self, all: Vec<Block>) {
        let levels: Vec<u8> = (all.iter())
            .filter_map(|b| match b {
                Block::Level(n, _) if *n > 0 => Some(*n),
                Block::Heading(_) => Some(1),
                _ => None,
            })
            .collect();
        let of = |n: u8| levels.iter().filter(|l| **l == n).count();
        let mut top = levels.iter().copied().min().unwrap_or(1);
        // one heading above all others is the title of the document
        let alone = of(top) == 1 && levels.len() > 2 && levels.first() == Some(&top);
        if alone {
            top = levels
                .iter()
                .copied()
                .filter(|l| *l > top)
                .min()
                .unwrap_or(top);
        }
        let titles: HashSet<String> = (all.iter())
            .filter_map(|b| match b {
                Block::Level(1.., t) | Block::Heading(t) => Some(bare(t)),
                _ => None,
            })
            .filter(|t| !t.is_empty())
            .collect();
        let annexes = ["A", "B"].iter().all(|a| {
            all.iter().any(|b| match b {
                Block::Level(_, t) => {
                    t.starts_with(&format!("{a} ")) || t.starts_with(&format!("{a}. "))
                }
                _ => false,
            })
        });
        let mut first = alone;
        let mut contents = false;
        // the caption of the table that comes next
        let mut named: Option<(String, String)> = None;
        let mut after_table: Option<usize> = None;
        for x in all {
            let was = after_table.take();
            match x {
                Block::Level(0, t) => {
                    if self.out.title.is_empty() {
                        self.out.title = t;
                    }
                }
                Block::Level(n, _) if first && n < top => {
                    first = false;
                    if let Block::Level(_, t) = x {
                        if self.out.title.is_empty() {
                            self.out.title = t.clone();
                        }
                        // the text below it, before the first chapter
                        self.chapter("", &t, 1);
                        self.out.chapters[0].part = Part::Info;
                    }
                }
                Block::Level(_, h) | Block::Heading(h) if h.trim().is_empty() => {}
                Block::Level(..) | Block::Heading(_) => {
                    let (deep, h) = match x {
                        Block::Level(n, h) => (n.max(top) - top + 1, h),
                        Block::Heading(h) => (1, h),
                        _ => continue,
                    };
                    contents = is_contents(&h);
                    if contents {
                        continue;
                    }
                    let (number, title, _) = heading_of(&h, annexes);
                    // the numbers say the level where all headings have the same one
                    let dots = number.matches('.').count() as u8 + 1;
                    let level = match number.contains('.') {
                        true if deep == 1 => dots,
                        _ => deep,
                    };
                    match level {
                        1..=3 => self.chapter(&number, &title, level),
                        _ => {
                            let number = match number.is_empty() {
                                true => self
                                    .out
                                    .chapters
                                    .last()
                                    .map_or(String::new(), |c| c.number.clone()),
                                false => number,
                            };
                            self.clause(&number, &title, "");
                        }
                    }
                }
                _ if contents => {}
                // a word and what it means, or the cases of a clause
                Block::Row {
                    id: None,
                    section: Some(term),
                    text,
                } if self.out.chapters.last().map(|c| c.part) != Some(Part::Definitions) => {
                    self.text(&format!("- {}: {text}", term.trim_end_matches(':')));
                }
                Block::Row {
                    id: None,
                    section: Some(term),
                    text,
                } => {
                    self.clause("", &term, &text);
                    self.shut = true;
                }
                Block::Row { id, text, .. } => {
                    self.clause(id.as_deref().unwrap_or_default(), "", &text);
                }
                Block::Table { rows, head } => {
                    let own = named.take();
                    after_table = own.is_none().then_some(self.out.items.len());
                    self.table(&rows, head, own);
                }
                Block::Left(_, specread::Why::Contents) => {}
                Block::Para(t) | Block::Left(t, _) => {
                    if let Some(c) = caption(&t).filter(|c| c.table && t.len() < 200) {
                        // below its table, or above it
                        let below = was.and_then(|i| self.out.items.get_mut(i));
                        match below.filter(|i| i.kind == Kind::Table) {
                            Some(i) => (i.number, i.title) = (c.number, c.title),
                            None => named = Some((c.number, c.title)),
                        }
                        continue;
                    }
                    // the contents, typed as text before the first chapter
                    if self.out.chapters.len() < 2 && t.len() < 120 && titles.contains(&bare(&t)) {
                        continue;
                    }
                    match Number::parse(&t) {
                        Some((_, n, rest)) if n.contains('.') && !rest.is_empty() => {
                            let (title, text) = split(rest);
                            self.clause(&n, title, text);
                        }
                        _ => self.text(&t),
                    }
                }
                Block::Item(t) => {
                    let first = self.out.chapters.len() < 2;
                    if !(first && t.len() < 120 && titles.contains(&bare(&t))) {
                        self.text(&format!("- {t}"));
                    }
                }
            }
        }
    }
}

fn is_contents(t: &str) -> bool {
    let t = t.trim().trim_end_matches(':').to_lowercase();
    ["contents", "table of contents", "içindekiler", "toc"].contains(&t.as_str())
}

/// The title of a document that does not say which one it is: its first heading, else the first
/// line of its cover that reads like one.
fn title_in(out: &Reading) -> String {
    let first = out
        .chapters
        .first()
        .filter(|c| c.number.is_empty() && !c.title.is_empty() && part_of(&c.title).is_none());
    if let Some(c) = first {
        return c.title.clone();
    }
    let letters = |w: &&str| w.chars().filter(|c| c.is_alphabetic()).count() > 2;
    let like = |t: &&str| {
        t.split_whitespace().filter(letters).count() > 3
            && t.len() < 160
            && !t.ends_with('.')
            && !t.to_lowercase().starts_with("warning")
            // "ISO 19168-1:2019" is its name, "… for Features, Part 1: Core" a title
            && !NAME.find(t).is_some_and(|m| m.len() * 2 > t.len())
    };
    let cover = out.items.first().map_or("", |i| &i.text);
    cover.lines().take(12).find(like).unwrap_or_default().into()
}

pub fn standard(file: &str, bytes: &[u8]) -> Result<Reading> {
    let stem = file.rsplit_once('.').map_or(file, |x| x.0);
    let mut b = Building {
        out: Reading::default(),
        ids: HashSet::new(),
        shut: false,
    };
    if matches!(specread::kind_of(file), Some("excel" | "csv")) {
        b.sheets(specread::rows_of(file, bytes)?);
    } else {
        b.blocks(specread::outline(file, bytes)?);
    }
    if b.out.items.is_empty() {
        bail!("this document has no text that can be read");
    }
    let out = &mut b.out;
    let sheet = matches!(specread::kind_of(file), Some("excel" | "csv"));
    if out.title.is_empty() && !sheet {
        out.title = title_in(out);
    }
    // what the first lines say about the document
    let early: Vec<&str> = (out.items.iter())
        .flat_map(|i| [i.title.as_str()].into_iter().chain(i.text.lines()))
        .filter(|t| t.len() < 300)
        .take(15)
        .collect();
    let about = || {
        [out.title.as_str(), stem]
            .into_iter()
            .chain(early.iter().copied())
    };
    let short = |t: &&str| t.len() < 120;
    let name = about().filter(short).find_map(|t| NAME.find(t));
    // "Request for Comments: 6265"
    static MEMO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\brequest for comments:\s*(\d{1,5})\b").expect("a valid pattern")
    });
    let memo = early.iter().find_map(|t| MEMO.captures(t));
    let memo = memo.map(|c| format!("RFC {}", &c[1]));
    let edition = about().find_map(|t| EDITION.find(t));
    let (name, edition) = (
        memo.unwrap_or_else(|| name.map_or(stem, |m| m.as_str()).to_string()),
        edition.map_or("", |m| m.as_str()).to_string(),
    );
    let edges = specread::margins(file, bytes);
    let texts = edges
        .iter()
        .map(String::as_str)
        .chain(early.iter().copied());
    let markings = marked_as(texts);
    if !out.wording.capitals {
        out.wording.capitals = in_capitals(out.items.iter().map(|i| i.text.as_str()));
    }
    (out.name, out.edition, out.markings) = (name, edition, markings);
    // what stands before the first chapter, when the chapters have numbers
    super::read::front(&mut out.chapters);
    classify(out);
    Ok(b.out)
}
