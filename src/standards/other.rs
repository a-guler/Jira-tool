//! Standards that are not a PDF: Word and text files, whose headings make the chapters, and Excel
//! or CSV files, whose sheets are tables.
use std::collections::HashSet;

use anyhow::{bail, Result};

use super::read::{classify, part_of, Chapter, Item, Kind, Number, Part, Reading};
use super::tables::{Column, Row, Table};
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
}

impl Building {
    fn chapter(&mut self, number: &str, title: &str, level: u8) {
        let above = self.out.chapters.iter().rev().find(|c| c.level < level);
        let part = part_of(title).or(above.map(|c| c.part).filter(|p| *p != Part::Main));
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
        match self.out.items.last_mut() {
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

pub fn standard(file: &str, bytes: &[u8]) -> Result<Reading> {
    let name = file.rsplit_once('.').map_or(file, |x| x.0).to_string();
    let mut b = Building {
        out: Reading {
            name,
            ..Default::default()
        },
        ids: HashSet::new(),
    };
    if matches!(specread::kind_of(file), Some("excel" | "csv")) {
        for (sheet, rows) in specread::rows_of(file, bytes)? {
            let Some(t) = table(&rows) else { continue };
            b.chapter("", &sheet, 1);
            b.item(Item {
                kind: Kind::Table,
                title: sheet,
                table: Some(t),
                ..Default::default()
            });
        }
    } else {
        for x in specread::extract(file, bytes)? {
            match x {
                Block::Heading(h) if h.trim().is_empty() => {}
                Block::Heading(h) => match Number::parse(&h) {
                    Some((_, n, rest)) if !rest.is_empty() => {
                        let level = n.matches('.').count() as u8 + 1;
                        b.chapter(&n, rest, level.min(3));
                    }
                    _ => b.chapter("", &h, 1),
                },
                Block::Row { id, text, .. } => {
                    b.clause(id.as_deref().unwrap_or_default(), "", &text);
                }
                Block::Para(t) | Block::Left(t, _) => match Number::parse(&t) {
                    Some((_, n, rest)) if n.contains('.') && !rest.is_empty() => {
                        let (title, text) = split(rest);
                        b.clause(&n, title, text);
                    }
                    _ => b.text(&t),
                },
                Block::Item(t) => b.text(&format!("- {t}")),
            }
        }
    }
    if b.out.items.is_empty() {
        bail!("this document has no text that can be read");
    }
    classify(&mut b.out);
    Ok(b.out)
}
