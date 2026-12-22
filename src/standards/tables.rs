//! The tables of a standard: one table over all its pages, what its columns hold, and the codes in
//! it.
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::layout::{self, Grid, Line};
use super::read::Content;

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("a valid pattern"));
    };
}

/// What a column holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The code, or a part of it: the parts are read from left to right
    Code,
    Name,
    Description,
    Picture,
    Type,
    Length,
    Min,
    Max,
    Required,
    Unit,
    #[default]
    Other,
    /// Not used in tests
    Skip,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        serde_json::from_value(serde_json::json!(s)).ok()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Column {
    pub name: String,
    pub role: Role,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Row {
    pub cells: Vec<String>,
    pub page: u32,
    /// Where it is on the page: top and bottom
    #[serde(default)]
    pub y: (f32, f32),
    /// The drawings in it: the column and the place
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<(usize, [f32; 4])>,
    /// The heading inside the table it stands below
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// The places of its columns, to put a part with other columns in the right ones
    #[serde(skip)]
    pub xs: Vec<f32>,
    #[serde(skip)]
    pub head: Vec<Vec<String>>,
}

/// A table on one page.
#[derive(Debug, Default)]
pub struct Piece {
    pub head: Vec<Vec<String>>,
    pub names: Vec<String>,
    pub rows: Vec<Row>,
    pub xs: Vec<f32>,
}

fn flat(t: &str) -> String {
    let words: Vec<&str> = t.split_whitespace().collect();
    // a name written downwards, a letter in each line
    let down = words.len() > 3 && words.iter().all(|w| w.chars().count() == 1);
    words.join(if down && t.contains('\n') { "" } else { " " })
}

/// The text without what marks a footnote.
pub fn bare(t: &str) -> String {
    let t: String = t.chars().filter(|c| !"⁰¹²³⁴⁵⁶⁷⁸⁹".contains(*c)).collect();
    t.trim().to_string()
}

impl Piece {
    pub fn of(g: &Grid, page: u32) -> Piece {
        let cols = g.columns();
        let filled = |r: &layout::Row| -> usize {
            let its = r.cells.iter().flatten();
            its.filter(|c| !c.text.is_empty() || c.picture.is_some())
                .count()
        };
        // a heading over all columns
        let across = |r: &layout::Row| cols > 2 && r.cells.iter().flatten().count() == 1;
        let bold = |r: &layout::Row| {
            let texts = || r.cells.iter().flatten().filter(|c| !c.text.is_empty());
            texts().count() > 0 && texts().all(|c| c.bold && c.picture.is_none())
        };
        let shaded = |r: &layout::Row| {
            r.shaded && filled(r) > 0 && r.cells.iter().flatten().all(|c| c.picture.is_none())
        };
        let count = |f: &dyn Fn(&layout::Row) -> bool| {
            let mut n = 0;
            for (i, r) in g.rows.iter().enumerate().take(5) {
                let group = i > 0 && across(r);
                if !f(r) || group {
                    break;
                }
                n += 1;
            }
            n
        };
        let mut heads = match count(&bold) {
            0 => count(&shaded),
            n => n,
        };
        if heads == g.rows.len() && heads > 1 {
            heads = 1;
        }
        if heads == 0 && g.rows.len() > 1 && cols > 1 {
            // names of columns: a short text in nearly every cell, no numbers; there can be rows
            // with names over several columns above them
            let named = |r: &layout::Row| {
                let its: Vec<&layout::Cell> = r.cells.iter().flatten().collect();
                let short = its.iter().filter(|c| {
                    let t = &c.text;
                    !t.is_empty()
                        && t.len() < 45
                        && t.chars().any(char::is_alphabetic)
                        && c.picture.is_none()
                });
                let digits = its
                    .iter()
                    .any(|c| c.text.chars().any(|c| c.is_ascii_digit()));
                its.len() == cols && short.count() * 10 >= cols * 8 && !digits
            };
            let over = |r: &layout::Row| r.cells.iter().any(Option::is_none);
            let above = g.rows.iter().take(2).take_while(|r| over(r)).count();
            if g.rows.get(above).is_some_and(named) {
                heads = above + 1;
            }
        }
        let mut head: Vec<Vec<String>> = vec![];
        for r in &g.rows[..heads] {
            let mut row: Vec<String> = vec![];
            for c in &r.cells {
                match c {
                    Some(c) => row.push(flat(&c.text)),
                    None => row.push(row.last().cloned().unwrap_or_default()),
                }
            }
            head.push(row);
        }
        // a title over the whole table is no name of a column
        if head.len() > 1 && head[0].iter().all(|c| *c == head[0][0]) {
            head.remove(0);
        }
        let mut rows: Vec<Row> = vec![];
        let mut group = String::new();
        for r in &g.rows[heads..] {
            if filled(r) == 0 {
                continue;
            }
            if across(r) {
                let c = r.cells[0].clone().unwrap_or_default();
                if c.picture.is_none() {
                    group = flat(&c.text);
                    continue;
                }
            }
            let mut row = Row {
                page,
                y: (r.at.y0, r.at.y1),
                group: group.clone(),
                ..Default::default()
            };
            for (i, c) in r.cells.iter().enumerate() {
                let c = c.clone().unwrap_or_default();
                if let Some(b) = c.picture {
                    row.pictures.push((i, [b.x0, b.y0, b.x1, b.y1]));
                }
                row.cells.push(c.text);
            }
            rows.push(row);
        }
        let mut out = Piece {
            names: names(&head, cols),
            head,
            rows,
            xs: g.xs.clone(),
        };
        out.tidy();
        out
    }

    /// Columns with nothing in them go, and two halves next to each other ("CODE, DESCRIPTION,
    /// CODE, DESCRIPTION") are put below each other.
    fn tidy(&mut self) {
        let cols = self.names.len();
        let empty: Vec<bool> = (0..cols)
            .map(|c| {
                let drawn = self
                    .rows
                    .iter()
                    .any(|r| r.pictures.iter().any(|p| p.0 == c));
                self.names[c].is_empty()
                    && !drawn
                    && self.rows.iter().all(|r| r.cells[c].is_empty())
            })
            .collect();
        if empty.contains(&true) && !self.rows.is_empty() {
            let keep: Vec<usize> = (0..cols).filter(|c| !empty[*c]).collect();
            self.names = keep.iter().map(|c| self.names[*c].clone()).collect();
            for h in &mut self.head {
                *h = keep.iter().map(|c| h[*c].clone()).collect();
            }
            for r in &mut self.rows {
                r.cells = keep
                    .iter()
                    .map(|c| std::mem::take(&mut r.cells[*c]))
                    .collect();
                for p in &mut r.pictures {
                    p.0 = keep.iter().position(|c| *c == p.0).unwrap_or(0);
                }
            }
            self.xs.clear();
        }
        let cols = self.names.len();
        let halves = (2..=4).rev().find(|k| {
            let w = cols / k;
            cols.is_multiple_of(*k)
                && w > 1
                && !self.names[0].is_empty()
                && (w..cols).all(|c| self.names[c] == self.names[c - w])
        });
        let Some(k) = halves else { return };
        let w = cols / k;
        let part = |r: &Row, i: usize| Row {
            cells: r.cells[i * w..(i + 1) * w].to_vec(),
            pictures: r
                .pictures
                .iter()
                .filter(|p| p.0 / w == i)
                .map(|p| (p.0 % w, p.1))
                .collect(),
            ..r.clone()
        };
        let filled = |r: &Row| r.cells.iter().any(|c| !c.is_empty()) || !r.pictures.is_empty();
        let down: Vec<Row> = (0..k)
            .flat_map(|i| self.rows.iter().map(move |r| (r, i)))
            .map(|(r, i)| part(r, i))
            .filter(filled)
            .collect();
        let along: Vec<Row> = self
            .rows
            .iter()
            .flat_map(|r| (0..k).map(move |i| (r, i)))
            .map(|(r, i)| part(r, i))
            .filter(filled)
            .collect();
        let steps = |rows: &[Row]| {
            rows.windows(2)
                .filter(|x| code(&x[0].cells[0]) <= code(&x[1].cells[0]))
                .count()
        };
        self.rows = if steps(&down) >= steps(&along) {
            down
        } else {
            along
        };
        self.names.truncate(w);
        self.head.iter_mut().for_each(|h| h.truncate(w));
        self.xs.clear();
    }

    /// A table without ruled lines: typed with | and -, or held together by gaps only.
    pub fn typed(lines: &[Line], page: u32) -> Option<Piece> {
        let bars = lines.iter().filter(|l| l.text().contains('|')).count();
        let ruler = |t: &str| {
            t.len() > 3 && t.chars().all(|c| "-_=+| ".contains(c)) && t.contains(['-', '=', '_'])
        };
        let mut rows: Vec<Row> = vec![];
        let mut cols = 0;
        let row = |cells: Vec<String>, l: &Line| Row {
            cells,
            page,
            y: (l.at.y0, l.at.y1),
            ..Default::default()
        };
        if bars > 1 {
            let mut new = true;
            let ruled = lines.iter().filter(|l| ruler(&l.text())).count() > 2;
            for l in lines {
                let t = l.text();
                if ruler(&t) {
                    new = true;
                    continue;
                }
                if !t.contains('|') {
                    continue;
                }
                let t = t.trim().trim_start_matches('|');
                let t = t.strip_suffix('|').unwrap_or(t);
                let cells: Vec<String> = t.split('|').map(flat).collect();
                cols = cols.max(cells.len());
                match rows.last_mut() {
                    Some(r) if ruled && !new => {
                        r.y.1 = l.at.y1;
                        r.cells
                            .resize(cells.len().max(r.cells.len()), String::new());
                        for (a, b) in r.cells.iter_mut().zip(&cells) {
                            if !a.is_empty() && !b.is_empty() {
                                a.push('\n');
                            }
                            a.push_str(b);
                        }
                    }
                    _ => rows.push(row(cells, l)),
                }
                new = false;
            }
        } else {
            let parts: Vec<(&Line, Vec<Line>)> = lines
                .iter()
                .filter(|l| !ruler(&l.text()))
                .map(|l| (l, l.parts(1.2)))
                .collect();
            let mut spans: Vec<(f32, f32)> = vec![];
            for p in parts.iter().filter(|p| p.1.len() > 1).flat_map(|p| &p.1) {
                let (mut a, mut b) = (p.at.x0, p.at.x1);
                spans.retain(|s| {
                    let apart = s.1 < a - 1.0 || s.0 > b + 1.0;
                    if !apart {
                        (a, b) = (a.min(s.0), b.max(s.1));
                    }
                    apart
                });
                spans.push((a, b));
            }
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            cols = spans.len();
            if cols < 2 {
                return None;
            }
            let mut last = f32::MIN;
            for (l, its) in parts {
                let mut cells = vec![String::new(); cols];
                for p in its {
                    let x = p.at.x0 + 1.0;
                    let at = spans.iter().rposition(|s| s.0 <= x).unwrap_or(0);
                    if !cells[at].is_empty() {
                        cells[at].push(' ');
                    }
                    cells[at].push_str(&p.text());
                }
                let goes_on = cells[0].is_empty() && l.at.y0 - last < 0.9 * l.size;
                last = l.at.y1;
                match rows.last_mut() {
                    Some(r) if goes_on => {
                        r.y.1 = l.at.y1;
                        for (a, b) in r.cells.iter_mut().zip(cells) {
                            if !a.is_empty() && !b.is_empty() {
                                a.push('\n');
                            }
                            a.push_str(&b);
                        }
                    }
                    _ => rows.push(row(cells, l)),
                }
            }
        }
        rows.retain(|r| r.cells.iter().any(|c| !c.is_empty()));
        if cols < 2 || rows.len() < 2 {
            return None;
        }
        for r in &mut rows {
            r.cells.resize(cols, String::new());
        }
        let first = rows.remove(0);
        let head = vec![first.cells.iter().map(|c| flat(c)).collect::<Vec<_>>()];
        Some(Piece {
            names: names(&head, cols),
            head,
            rows,
            xs: vec![],
        })
    }
}

/// The names of the columns from the rows of the head: "SURFACE / Ground / Units".
fn names(head: &[Vec<String>], cols: usize) -> Vec<String> {
    (0..cols)
        .map(|c| {
            let mut parts: Vec<&str> = vec![];
            for r in head {
                let t = r.get(c).map_or("", |t| t.as_str());
                if !t.is_empty() && parts.last() != Some(&t) {
                    parts.push(t);
                }
            }
            bare(&parts.join(" / "))
        })
        .collect()
}

impl Table {
    pub fn start(p: Piece) -> Table {
        let columns = p.names.into_iter().map(|name| Column {
            name,
            role: Role::Other,
        });
        Table {
            columns: columns.collect(),
            rows: p.rows,
            xs: p.xs,
            head: p.head,
        }
    }

    /// The rows on the next page. Says whether its columns are the same.
    pub fn go_on(&mut self, p: Piece) -> bool {
        let same = p.names.len() == self.columns.len();
        let norm = |t: &str| t.to_lowercase().replace([' ', '-'], "");
        let mut fits = same;
        let named = !p.head.is_empty();
        if same && named {
            let differ = p
                .names
                .iter()
                .zip(&self.columns)
                .filter(|(a, b)| norm(a) != norm(&b.name))
                .count();
            fits = differ * 2 <= p.names.len();
        }
        let group = self
            .rows
            .last()
            .map(|r| r.group.clone())
            .unwrap_or_default();
        let place: Vec<usize> = if same {
            (0..p.names.len()).collect()
        } else {
            // by the place on the page
            let mid = |i: usize| (p.xs[i] + p.xs[i + 1]) / 2.0;
            let cols = self.columns.len();
            (0..p.names.len())
                .map(|i| match p.xs.len() > i + 1 && self.xs.len() > cols {
                    true => self.xs[..cols]
                        .iter()
                        .rposition(|x| *x <= mid(i))
                        .unwrap_or(0),
                    false => i.min(cols.saturating_sub(1)),
                })
                .collect()
        };
        for (n, r) in p.rows.into_iter().enumerate() {
            let mut cells = vec![String::new(); self.columns.len()];
            for (i, t) in r.cells.iter().enumerate().filter(|c| !c.1.is_empty()) {
                let c = &mut cells[place[i]];
                if !c.is_empty() {
                    c.push('\n');
                }
                c.push_str(t);
            }
            let pictures: Vec<_> = r.pictures.iter().map(|(c, b)| (place[*c], *b)).collect();
            // the rest of the row at the end of the page before
            let rest = n == 0
                && cells[0].is_empty()
                && r.pictures.is_empty()
                && cells.iter().any(|c| !c.is_empty())
                && self
                    .rows
                    .last()
                    .is_some_and(|l| l.page + 1 == r.page && !l.cells[0].is_empty());
            if rest {
                let last = self.rows.last_mut().expect("the row before");
                for (a, b) in last.cells.iter_mut().zip(cells) {
                    if !a.is_empty() && !b.is_empty() {
                        a.push('\n');
                    }
                    a.push_str(&b);
                }
                continue;
            }
            self.rows.push(Row {
                cells,
                pictures,
                group: if r.group.is_empty() {
                    group.clone()
                } else {
                    r.group
                },
                ..r
            });
        }
        fits
    }

    /// Finds out what the columns hold.
    pub fn roles(&mut self) {
        static MEASURED: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)\((?:in )?(?:mm|cm|m|km|in|inches|ft|feet|nm|s|sec|ms|min|k?hz|mhz|ghz|deg\w*|°\w?|%|kg|g|v|a|w|dbw?m?|kbps|bps)\)|\b(?:distance|width|height|weight|size|speed|time|rate|mesafe|genişlik|yükseklik|ağırlık|hız|süre)\b").expect("a valid pattern")
        });
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (i, c) in self.columns.iter_mut().enumerate() {
            if c.name.is_empty() {
                c.name = format!("Column {}", i + 1);
            }
            let n = seen.entry(c.name.clone()).or_default();
            *n += 1;
            if *n > 1 {
                c.name = format!("{} ({n})", c.name);
            }
        }
        let rows = self.rows.len().max(1);
        let cols = self.columns.len();
        let mut roles = vec![Role::Other; cols];
        for (c, role) in roles.iter_mut().enumerate() {
            let pictures = self
                .rows
                .iter()
                .filter(|r| r.pictures.iter().any(|p| p.0 == c))
                .count();
            let role_of = named(&self.columns[c].name);
            *role = match pictures * 2 >= rows
                || (pictures > 0
                    && role_of != Role::Name
                    && role_of != Role::Code
                    && pictures * 4 >= rows)
            {
                true => Role::Picture,
                false => role_of,
            };
        }
        // a code made of several columns: short texts of the same length in each of them
        let fixed: Vec<Option<usize>> = (0..cols)
            .map(|c| {
                if roles[c] == Role::Picture {
                    return None;
                }
                let texts: Vec<String> = self
                    .rows
                    .iter()
                    .map(|r| code(&r.cells[c]))
                    .filter(|t| !t.is_empty())
                    .collect();
                let len = texts.first()?.chars().count();
                let same = texts
                    .iter()
                    .filter(|t| t.chars().count() == len && !t.chars().any(char::is_lowercase))
                    .count();
                (texts.len() * 10 >= rows * 8 && same * 20 >= texts.len() * 19 && len <= 8)
                    .then_some(len)
            })
            .collect();
        let mut best: (usize, usize) = (0, 0);
        let mut c = 0;
        while c < cols {
            let run = fixed[c..].iter().take_while(|f| f.is_some()).count();
            if run > best.1 {
                best = (c, run);
            }
            c += run.max(1);
        }
        let numbers = |c: usize| {
            let its = self.rows.iter().map(|r| r.cells[c].trim());
            its.filter(|t| t.parse::<f64>().is_ok() || matches!(*t, "-" | "–" | ""))
                .count()
                * 10
                >= rows * 8
        };
        let named_code = roles.iter().filter(|r| **r == Role::Code).count();
        if rows > 3
            && best.1 >= 3
            && !(best.0..best.0 + best.1).all(numbers)
            && self.unique(best.0..best.0 + best.1)
        {
            for (c, role) in roles.iter_mut().enumerate() {
                match c >= best.0 && c < best.0 + best.1 {
                    true => *role = Role::Code,
                    false if *role == Role::Code => *role = Role::Other,
                    false => {}
                }
            }
        } else if named_code == 0 {
            // one column of short signs, each of them once
            let like = |c: usize| {
                let texts: Vec<String> = self
                    .rows
                    .iter()
                    .map(|r| bare(&r.cells[c]))
                    .filter(|t| !t.is_empty())
                    .collect();
                let signs = texts
                    .iter()
                    .filter(|t| {
                        t.chars().count() <= 20
                            && !t.contains(' ')
                            && !t.chars().any(char::is_lowercase)
                    })
                    .count();
                let own: HashSet<&String> = texts.iter().collect();
                texts.len() * 10 >= rows * 8
                    && signs * 10 >= texts.len() * 9
                    && own.len() * 10 >= texts.len() * 9
            };
            // "Distance (in inches)" holds measured values
            let measured = |c: usize| numbers(c) && MEASURED.is_match(&self.columns[c].name);
            let free = |c: &usize| matches!(roles[*c], Role::Other | Role::Name) && !measured(*c);
            if let Some(c) = (0..cols.min(3))
                .filter(free)
                .find(|c| rows > 1 && like(*c) && !(numbers(*c) && cols > 3 && *c > 0))
            {
                roles[c] = Role::Code;
            }
        } else if named_code > 1 {
            // two columns that are called a code: the first one that names each row
            let first = (0..cols)
                .filter(|c| roles[*c] == Role::Code)
                .find(|c| self.unique(*c..*c + 1));
            let keep = first.unwrap_or(roles.iter().position(|r| *r == Role::Code).unwrap_or(0));
            for (c, role) in roles.iter_mut().enumerate() {
                if *role == Role::Code && c != keep {
                    *role = Role::Other;
                }
            }
        }
        // something names the rows
        if !roles.contains(&Role::Name) && cols > 1 {
            let texts = |c: usize| {
                self.rows
                    .iter()
                    .filter(|r| r.cells[c].chars().any(char::is_alphabetic))
                    .count()
            };
            let free = (0..cols).find(|c| roles[*c] == Role::Other && texts(*c) * 10 >= rows * 7);
            let only = roles.iter().filter(|r| **r == Role::Description).count();
            match free {
                Some(c) => roles[c] = Role::Name,
                None if only > 1 => {
                    let c = roles
                        .iter()
                        .position(|r| *r == Role::Description)
                        .unwrap_or(0);
                    roles[c] = Role::Name;
                }
                None => {}
            }
        }
        for (c, r) in self.columns.iter_mut().zip(roles) {
            c.role = r;
        }
    }

    /// Whether these columns together name the rows.
    fn unique(&self, cols: std::ops::Range<usize>) -> bool {
        let all: Vec<String> = self
            .rows
            .iter()
            .map(|r| cols.clone().map(|c| code(&r.cells[c])).collect())
            .collect();
        let own: HashSet<&String> = all.iter().filter(|t| !t.is_empty()).collect();
        own.len() * 10 >= all.len() * 7
    }

    pub fn content(&self) -> Content {
        let has = |r: Role| self.columns.iter().any(|c| c.role == r);
        let limits = [
            Role::Length,
            Role::Min,
            Role::Max,
            Role::Type,
            Role::Required,
        ]
        .into_iter()
        .filter(|r| has(*r))
        .count();
        if self.rows.is_empty() {
            Content::Info
        } else if has(Role::Picture) {
            Content::Pictures
        } else if (has(Role::Name) || has(Role::Code)) && limits > 0 {
            Content::Fields
        } else if has(Role::Code) {
            Content::Codes
        } else {
            Content::Values
        }
    }

    pub fn at(&self, role: Role) -> Option<usize> {
        self.columns.iter().position(|c| c.role == role)
    }

    /// The code of a row, from all the columns that hold a part of it.
    pub fn code_of(&self, r: &Row) -> String {
        let its = self
            .columns
            .iter()
            .zip(&r.cells)
            .filter(|(c, _)| c.role == Role::Code);
        its.map(|(_, t)| code(t)).collect()
    }

    /// What a row is called.
    pub fn name_of(&self, r: &Row) -> String {
        let of = |role: Role| {
            self.at(role)
                .map(|c| flat(&bare(&r.cells[c])))
                .filter(|t| !t.is_empty())
        };
        of(Role::Name)
            .or_else(|| of(Role::Description))
            .unwrap_or_default()
    }
}

/// A code as it is written into a system: without the spaces and line breaks of the table.
pub fn code(t: &str) -> String {
    bare(t).chars().filter(|c| !c.is_whitespace()).collect()
}

/// What a column holds, from its name.
fn named(name: &str) -> Role {
    pattern!(
        LENGTH,
        r"(?i)\b(length|size|characters|digits|chars|bits|bytes|no\.? of|number of|uzunluk|karakter)\b"
    );
    pattern!(
        MIN,
        r"(?i)^(min(imum)?|low(er)?( limit)?|from|asgari|en az|alt sınır)\b"
    );
    pattern!(
        MAX,
        r"(?i)^(max(imum)?|up(per)?( limit)?|to|azami|en çok|en fazla|üst sınır)\b"
    );
    pattern!(
        TYPE,
        r"(?i)\b(data type|type|format|class|veri tipi|tip|tür|biçim)$|^(type|format|tip|tür)\b"
    );
    pattern!(
        REQUIRED,
        r"(?i)\b(mandatory|required|m/o|o/m|m/o/c|optional|occurrence|obligation|presence|zorunlu(luk)?)\b"
    );
    pattern!(UNIT, r"(?i)^(units?|birim)$|unit of measure");
    pattern!(
        CODE,
        r"(?i)\b(code|codes|sidc|identifier|id|value|values|bit pattern|binary|hex|symbol id|kod|kodu|değer|function id)\b"
    );
    pattern!(
        NAME,
        r"(?i)\b(name|title|field|element|item|parameter|term|entity|function|meaning|ad|adı|alan|isim|parametre)\b"
    );
    pattern!(
        ABOUT,
        r"(?i)\b(description|definition|remarks?|comments?|notes?|explanation|usage|meaning|tanım|açıklama|not)\b"
    );
    let n = name.rsplit(" / ").next().unwrap_or(name).trim();
    let hit = |r: &Regex| r.is_match(n);
    if hit(&UNIT) {
        Role::Unit
    } else if hit(&REQUIRED) {
        Role::Required
    } else if hit(&LENGTH) {
        Role::Length
    } else if hit(&MIN) {
        Role::Min
    } else if hit(&MAX) {
        Role::Max
    } else if hit(&ABOUT) && !hit(&CODE) {
        Role::Description
    } else if hit(&CODE) {
        Role::Code
    } else if hit(&NAME) {
        Role::Name
    } else if hit(&TYPE) {
        Role::Type
    } else {
        Role::Other
    }
}
