//! Word documents (.docx): the text as Word shows it, with the numbers and marks of lists, which
//! are not in the text itself, and tables with their cells. Deleted text of tracked changes, the
//! table of contents, and headers and footers are left out.
use std::io::{Cursor, Read};

use anyhow::Context;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use super::*;

/// What a paragraph style says, by its id. The names are English in every language of Word.
#[derive(Default, Clone)]
struct Style {
    name: String,
    based_on: String,
    list: (Option<String>, Option<usize>),
    outline: bool,
}

#[derive(Default, Clone)]
struct Level {
    /// "bullet", "decimal", "lowerLetter" …
    format: String,
    /// "%1.%2"
    text: String,
    start: u32,
}

/// Lists: numId → the list it is, with the number its first level starts at when it says so.
#[derive(Default)]
struct Lists {
    of: HashMap<String, (String, Option<u32>)>,
    levels: HashMap<String, Vec<Level>>,
    counts: HashMap<String, [Option<u32>; 9]>,
    used: HashSet<String>,
}

enum Mark {
    None,
    /// A bullet (empty), or a plain "1." or "a)"
    Item(String),
    /// 3.2.1 or REQ-12
    Label(String),
}

fn attr(e: &BytesStart, name: &str) -> Option<String> {
    let found = e.attributes().flatten().find(|a| {
        let key: &str = a.key.local_name().into_inner();
        key == name
    })?;
    let v = found.normalized_value(XmlVersion::default()).ok()?;
    Some(v.to_string())
}

fn styles(xml: &str) -> HashMap<String, Style> {
    let mut out = HashMap::new();
    let mut cur: Option<(String, Style)> = None;
    each(xml, |e, end| {
        let name = e.local_name();
        let name: &str = name.as_ref();
        match (name, end) {
            ("style", false) => {
                cur = attr(e, "styleId").map(|id| (id, Style::default()));
            }
            ("style", true) => out.extend(cur.take()),
            (_, true) => {}
            _ => {
                let Some((_, s)) = &mut cur else { return };
                let val = attr(e, "val").unwrap_or_default();
                match name {
                    "name" => s.name = val.to_lowercase(),
                    "basedOn" => s.based_on = val,
                    "numId" => s.list.0 = Some(val),
                    "ilvl" => s.list.1 = val.parse().ok(),
                    "outlineLvl" => s.outline = val != "9",
                    _ => {}
                }
            }
        }
    });
    out
}

fn lists(xml: &str) -> Lists {
    let mut out = Lists::default();
    let (mut list, mut num) = (String::new(), String::new());
    each(xml, |e, end| {
        let name = e.local_name();
        let name: &str = name.as_ref();
        if end {
            if name == "num" {
                num.clear();
            }
            return;
        }
        let val = || attr(e, "val").unwrap_or_default();
        match name {
            "abstractNum" => {
                list = attr(e, "abstractNumId").unwrap_or_default();
                out.levels.insert(list.clone(), vec![]);
            }
            "num" => num = attr(e, "numId").unwrap_or_default(),
            "abstractNumId" => {
                out.of.insert(num.clone(), (val(), None));
            }
            "startOverride" => {
                if let Some(o) = out.of.get_mut(&num) {
                    o.1 = o.1.or(val().parse().ok());
                }
            }
            // levels inside w:num replace those of the list; they are rare and left alone
            "lvl" if num.is_empty() => {
                if let Some(l) = out.levels.get_mut(&list) {
                    l.push(Level {
                        start: 1,
                        ..Default::default()
                    });
                }
            }
            "start" | "numFmt" | "lvlText" if num.is_empty() => {
                let Some(l) = out.levels.get_mut(&list).and_then(|l| l.last_mut()) else {
                    return;
                };
                match name {
                    "start" => l.start = val().parse().unwrap_or(1),
                    "numFmt" => l.format = val(),
                    _ => l.text = val(),
                }
            }
            _ => {}
        }
    });
    out
}

/// Every tag of a part: `true` for an end tag (also of an empty element).
fn each(xml: &str, mut f: impl FnMut(&BytesStart, bool)) {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => f(&e, false),
            Ok(Event::Empty(e)) => {
                f(&e, false);
                f(&e, true);
            }
            Ok(Event::End(e)) => {
                let name: String = e.name().as_ref().to_string();
                f(&BytesStart::new(name), true);
            }
            Ok(Event::Eof) | Err(_) => return,
            _ => {}
        }
    }
}

fn roman(mut n: u32) -> String {
    let all = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (v, t) in all {
        while n >= v {
            out.push_str(t);
            n -= v;
        }
    }
    out
}

fn shown(n: u32, format: &str) -> String {
    let letter = || {
        let c = char::from(b'a' + ((n.max(1) - 1) % 26) as u8);
        c.to_string().repeat(((n.max(1) - 1) / 26 + 1) as usize)
    };
    match format {
        "lowerLetter" => letter(),
        "upperLetter" => letter().to_uppercase(),
        "lowerRoman" => roman(n),
        "upperRoman" => roman(n).to_uppercase(),
        "decimalZero" => format!("{n:02}"),
        _ => match format.strip_prefix("custom") {
            Some(_) => format!("{n:03}"),
            None => n.to_string(),
        },
    }
}

impl Lists {
    /// The mark in front of the next paragraph of a list.
    fn next(&mut self, id: &str, level: usize) -> Mark {
        let Some((list, start)) = self.of.get(id).cloned() else {
            return Mark::None;
        };
        let Some(levels) = self.levels.get(&list) else {
            return Mark::None;
        };
        let Some(l) = levels.get(level) else {
            return Mark::Item(String::new());
        };
        let counts = self.counts.entry(list).or_default();
        if self.used.insert(id.to_string()) && start.is_some() {
            *counts = [None; 9];
        }
        let first = if level == 0 { start } else { None }.unwrap_or(l.start);
        counts[level] = Some(counts[level].map_or(first, |n| n + 1));
        for c in &mut counts[level + 1..] {
            *c = None;
        }
        if l.format == "bullet" {
            return Mark::Item(String::new());
        }
        if l.format == "none" && l.text.is_empty() {
            return Mark::None;
        }
        let mut text = l.text.clone();
        for (k, of) in levels.iter().enumerate().take(9) {
            let n = counts[k].unwrap_or(of.start);
            text = text.replace(&format!("%{}", k + 1), &shown(n, &of.format));
        }
        let text = squash(&text);
        let more = text.matches('.').count() - usize::from(text.ends_with('.'));
        if id_of(&text).is_some() || (more > 0 && text.starts_with(|c: char| c.is_ascii_digit())) {
            return Mark::Label(text);
        }
        Mark::Item(text)
    }
}

#[derive(Default)]
struct Para {
    text: String,
    style: String,
    list: (Option<String>, Option<usize>),
    outline: bool,
}

#[derive(Default)]
struct Cell {
    blocks: Vec<Block>,
    span: usize,
}

#[derive(Default)]
struct Table {
    rows: Vec<Vec<Cell>>,
    /// The row that is read was deleted
    gone: bool,
}

fn text_of(b: &Block) -> &str {
    match b {
        Block::Heading(t) | Block::Para(t) | Block::Item(t) | Block::Left(t, _) => t,
        Block::Row { text, .. } => text,
    }
}

impl Table {
    fn blocks(self) -> Vec<Block> {
        // a frame around text, not a table
        if self.rows.iter().all(|r| r.len() < 2) {
            let cells = self.rows.into_iter().flatten();
            return cells.flat_map(|c| c.blocks).collect();
        }
        let row = |r: &Vec<Cell>| -> Vec<String> {
            let mut out = vec![];
            for c in r {
                let mut text = String::new();
                for b in &c.blocks {
                    let sep = match (b, text.is_empty()) {
                        (_, true) => "",
                        (Block::Item(_), _) if !text.ends_with([':', ';', '.']) => "; ",
                        _ => " ",
                    };
                    text.push_str(sep);
                    text.push_str(text_of(b));
                }
                out.push(text);
                // a cell over several columns
                out.extend(std::iter::repeat_n(String::new(), c.span.max(1) - 1));
            }
            out
        };
        table_blocks(&self.rows.iter().map(row).collect::<Vec<_>>())
    }
}

struct Document {
    styles: HashMap<String, Style>,
    lists: Lists,
    out: Vec<Block>,
    tables: Vec<Table>,
    /// Open paragraphs: one in a text box is inside another
    paras: Vec<Para>,
}

impl Document {
    /// The style of a paragraph with what it takes from the ones below it.
    fn style(&self, id: &str) -> Style {
        let mut out = self.styles.get(id).cloned().unwrap_or_default();
        let mut below = out.based_on.clone();
        for _ in 0..10 {
            let Some(s) = self.styles.get(&below) else {
                break;
            };
            if !named_heading(&out.name) && (named_heading(&s.name) || is_contents(&s.name)) {
                out.name.clone_from(&s.name);
            }
            out.outline |= s.outline;
            out.list.0 = out.list.0.or(s.list.0.clone());
            out.list.1 = out.list.1.or(s.list.1);
            below.clone_from(&s.based_on);
        }
        out
    }

    fn put(&mut self, b: Block) {
        match self.tables.last_mut() {
            Some(t) => {
                if let Some(c) = t.rows.last_mut().and_then(|r| r.last_mut()) {
                    c.blocks.push(b);
                }
            }
            None => self.out.push(b),
        }
    }

    fn end_paragraph(&mut self) {
        let Some(p) = self.paras.pop() else { return };
        let style = self.style(&p.style);
        let raw = p.text.trim();
        let text = squash(raw);
        if text.is_empty() {
            return;
        }
        if is_contents(&style.name) || TOC_LINE.is_match(raw) {
            return self.put(Block::Left(text, Why::Contents));
        }
        let list = p.list.0.or(style.list.0).filter(|n| n != "0");
        let level = p.list.1.or(style.list.1).unwrap_or(0).min(8);
        let mark = list.map_or(Mark::None, |id| self.lists.next(&id, level));
        let heading = named_heading(&style.name) || style.outline || p.outline;
        let b = match (mark, heading) {
            (Mark::Label(l) | Mark::Item(l), true)
                if l.starts_with(|c: char| c.is_alphanumeric()) =>
            {
                Block::Heading(format!("{l} {text}"))
            }
            (_, true) => Block::Heading(text),
            (Mark::Label(l), false) => Block::Para(format!("{l} {text}")),
            (Mark::Item(_), false) => Block::Item(text),
            // lines of their own: each can be a requirement
            (Mark::None, false) if raw.contains('\n') => {
                for b in text_blocks(raw) {
                    self.put(b);
                }
                return;
            }
            (Mark::None, false) => match BULLET.captures(&text) {
                Some(c) => Block::Item(c[1].to_string()),
                None => Block::Para(text),
            },
        };
        self.put(b);
    }

    fn read(&mut self, xml: &str) -> Result<()> {
        // old formatting and deleted text of tracked changes, and the second form of a drawing
        const SKIP: [&str; 9] = [
            "Fallback",
            "del",
            "moveFrom",
            "pPrChange",
            "rPrChange",
            "tblPrChange",
            "sectPr",
            "instrText",
            "delText",
        ];
        let mut reader = Reader::from_str(xml);
        let (mut in_text, mut in_row) = (false, false);
        loop {
            let event = reader
                .read_event()
                .context("could not read the Word file")?;
            let empty = matches!(event, Event::Empty(_));
            match event {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) => {
                    let name = e.local_name();
                    let name: &str = name.as_ref();
                    if !empty && SKIP.contains(&name) {
                        reader
                            .read_to_end(e.name())
                            .context("could not read the Word file")?;
                        continue;
                    }
                    let val = || attr(&e, "val").unwrap_or_default();
                    match name {
                        "p" if !empty => self.paras.push(Para::default()),
                        "tbl" if !empty => self.tables.push(Table::default()),
                        "tr" if !empty => {
                            if let Some(t) = self.tables.last_mut() {
                                t.rows.push(vec![]);
                                t.gone = false;
                            }
                        }
                        "tc" if !empty => {
                            if let Some(r) = self.tables.last_mut().and_then(|t| t.rows.last_mut())
                            {
                                r.push(Cell::default());
                            }
                        }
                        "trPr" => in_row = !empty,
                        "del" if in_row => {
                            if let Some(t) = self.tables.last_mut() {
                                t.gone = true;
                            }
                        }
                        "gridSpan" => {
                            let cell = self.tables.last_mut().and_then(|t| t.rows.last_mut());
                            if let Some(c) = cell.and_then(|r| r.last_mut()) {
                                c.span = val().parse().unwrap_or(1).min(60);
                            }
                        }
                        "t" => in_text = !empty,
                        _ => {
                            let Some(p) = self.paras.last_mut() else {
                                continue;
                            };
                            match name {
                                "pStyle" => p.style = val(),
                                "numId" => p.list.0 = Some(val()),
                                "ilvl" => p.list.1 = val().parse().ok(),
                                "outlineLvl" => p.outline = val() != "9",
                                // with a position it is a tab stop, not text
                                "tab" if attr(&e, "pos").is_none() => p.text.push('\t'),
                                "br" | "cr" => p.text.push('\n'),
                                "noBreakHyphen" => p.text.push('-'),
                                _ => {}
                            }
                        }
                    }
                }
                Event::Text(t) if in_text => {
                    if let Some(p) = self.paras.last_mut() {
                        p.text.push_str(&t.xml10_content());
                    }
                }
                Event::GeneralRef(r) if in_text => {
                    let name: &str = r.as_ref();
                    if let Some(p) = self.paras.last_mut() {
                        p.text
                            .push_str(&html_escape::decode_html_entities(&format!("&{name};")));
                    }
                }
                Event::End(e) => {
                    let name = e.local_name();
                    match name.as_ref() {
                        "p" => self.end_paragraph(),
                        "t" => in_text = false,
                        "trPr" => in_row = false,
                        "tr" => {
                            if let Some(t) = self.tables.last_mut().filter(|t| t.gone) {
                                t.rows.pop();
                                t.gone = false;
                            }
                        }
                        "tbl" => {
                            for b in self.tables.pop().map(Table::blocks).unwrap_or_default() {
                                self.put(b);
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn named_heading(name: &str) -> bool {
    pattern!(
        HEADING,
        r"^(heading|ba[sş]l[ıi]k) ?\d|^(title|subtitle|konu ba[sş]l[ıi][gğ][ıi])$"
    );
    HEADING.is_match(name)
}

fn is_contents(name: &str) -> bool {
    name.starts_with("toc ") || name == "table of figures" || name == "table of authorities"
}

pub(super) fn blocks(bytes: &[u8]) -> Result<Vec<Block>> {
    let not = || anyhow!("this is not a Word (.docx) file");
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| not())?;
    let mut part = |name: &str| -> Option<String> {
        let mut b = vec![];
        zip.by_name(name).ok()?.read_to_end(&mut b).ok()?;
        Some(decoded(&b))
    };
    // some programs call the main part document2.xml
    pattern!(
        MAIN,
        r#"<(?:\w+:)?Relationship\s[^>]*/officeDocument"[^>]*>"#
    );
    pattern!(TARGET, r#"Target="/?([^"]+)""#);
    let main = part("_rels/.rels").and_then(|r| {
        let tag = MAIN.find(&r)?.as_str().to_string();
        Some(TARGET.captures(&tag)?[1].to_string())
    });
    let main = main.unwrap_or_else(|| "word/document.xml".into());
    let xml = part(&main)
        .or_else(|| part("word/document.xml"))
        .ok_or_else(not)?;
    let mut doc = Document {
        styles: part("word/styles.xml")
            .map(|x| styles(&x))
            .unwrap_or_default(),
        lists: part("word/numbering.xml")
            .map(|x| lists(&x))
            .unwrap_or_default(),
        out: vec![],
        tables: vec![],
        paras: vec![],
    };
    doc.read(&xml)?;
    Ok(doc.out)
}
