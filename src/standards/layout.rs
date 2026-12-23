//! What a page shows: its lines of text and its tables with their cells, and which lines are the
//! running head and foot of the pages.
use std::collections::{HashMap, HashSet};

use super::page::{Bounds, Drawn, Page, Rule, Turn, Word};

#[derive(Debug, Clone, Default)]
pub struct Line {
    pub at: Bounds,
    pub base: f32,
    pub size: f32,
    pub words: Vec<Word>,
}

impl Line {
    pub fn text(&self) -> String {
        joined(&self.words)
    }

    /// Whether most of its letters are bold.
    pub fn bold(&self) -> bool {
        let count = |b: bool| -> usize {
            let its = self.words.iter().filter(|w| w.bold == b);
            its.map(|w| w.text.len()).sum()
        };
        count(true) > count(false)
    }

    /// Its parts with wide gaps between them.
    pub fn parts(&self, gap: f32) -> Vec<Line> {
        let mut out: Vec<Vec<Word>> = vec![];
        let mut end = f32::MIN;
        for w in &self.words {
            match out.last_mut() {
                Some(p) if w.at.x0 - end < gap * self.size => p.push(w.clone()),
                _ => out.push(vec![w.clone()]),
            }
            end = end.max(w.at.x1);
        }
        out.into_iter().filter_map(line_of).collect()
    }
}

fn line_of(mut words: Vec<Word>) -> Option<Line> {
    words.sort_by(|a, b| a.at.x0.total_cmp(&b.at.x0));
    let first = words.first()?;
    let at = words.iter().fold(first.at, |a, w| a.with(&w.at));
    let whole = words.len();
    let big = words.iter().max_by(|a, b| {
        let len = |w: &Word| (w.text.len(), w.size as i32);
        len(a).cmp(&len(b))
    })?;
    let (base, size) = (big.base, big.size);
    // a raised number: the mark of a footnote, or a power
    for w in words.iter_mut().filter(|_| whole > 1) {
        let raised = w.size < 0.8 * size && base - w.base > 0.2 * size;
        if raised && w.text.chars().all(|c| c.is_ascii_digit()) {
            w.text = w.text.chars().map(raised_digit).collect();
        }
    }
    Some(Line {
        at,
        base,
        size,
        words,
    })
}

fn raised_digit(c: char) -> char {
    "⁰¹²³⁴⁵⁶⁷⁸⁹"
        .chars()
        .nth(c.to_digit(10).unwrap_or(0) as usize)
        .unwrap_or(c)
}

/// Words next to each other as text: a space where there is a gap.
fn joined(words: &[Word]) -> String {
    let mut out = String::new();
    let mut before: Option<&Word> = None;
    for w in words {
        if let Some(b) = before {
            let gap = w.at.x0 - b.at.x1;
            if gap > 0.1 * w.size.min(b.size) || gap < -b.size {
                out.push(' ');
            }
        }
        out.push_str(&w.text);
        before = Some(w);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Words as lines, from the top to the bottom.
pub fn lines(mut words: Vec<Word>) -> Vec<Line> {
    words.sort_by(|a, b| a.base.total_cmp(&b.base));
    let mut rows: Vec<(f32, f32, Vec<Word>)> = vec![];
    for w in words {
        let fits = rows.iter_mut().rev().take(3).find(|(base, size, _)| {
            let (small, large) = (w.size.min(*size), w.size.max(*size));
            // (a big letter in a drawing next to the text is no part of its line)
            (w.base - *base).abs() < 0.35 * small && small > 0.5 * large
        });
        match fits {
            Some(r) => {
                if w.size > r.1 {
                    (r.0, r.1) = (w.base, w.size);
                }
                r.2.push(w);
            }
            None => rows.push((w.base, w.size, vec![w])),
        }
    }
    // raised and lowered signs stand directly at a word of their line
    let mut i = 0;
    while i < rows.len() {
        let (base, size, small) = &rows[i];
        let at = (0..rows.len())
            .filter(|j| *j != i && j.abs_diff(i) < 4)
            .find(|j| {
                let (line, large, words) = &rows[*j];
                let off = (base - line).abs();
                let touches = |w: &Word| {
                    words
                        .iter()
                        .any(|o| w.at.x0 - o.at.x1 < 0.4 * large && o.at.x0 - w.at.x1 < 0.4 * large)
                };
                *size < 0.8 * large && off < 0.5 * large && small.iter().all(touches)
            });
        match at {
            Some(j) => {
                let gone = rows.remove(i);
                rows[if j > i { j - 1 } else { j }].2.extend(gone.2);
            }
            None => i += 1,
        }
    }
    let mut out: Vec<Line> = rows.into_iter().filter_map(|r| line_of(r.2)).collect();
    out.sort_by(|a, b| a.base.total_cmp(&b.base));
    out
}

/// A cell of a table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cell {
    pub text: String,
    /// The drawing in it
    pub picture: Option<Bounds>,
    pub bold: bool,
}

/// A row as it is on a page. `cells`: None = part of the cell to its left.
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub cells: Vec<Option<Cell>>,
    pub at: Bounds,
    /// It has a ground of its own, or its text is turned
    pub shaded: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Grid {
    pub at: Bounds,
    /// The places of the lines between its columns
    pub xs: Vec<f32>,
    pub rows: Vec<Row>,
}

impl Grid {
    pub fn columns(&self) -> usize {
        self.xs.len().saturating_sub(1)
    }
}

/// A page whose text is turned is turned back. The turn is kept: the picture of the page needs it.
pub fn upright(p: &mut Page) -> Turn {
    let mut count: HashMap<u8, usize> = HashMap::new();
    for w in &p.words {
        *count.entry(w.turn as u8).or_default() += w.text.len();
    }
    let all: usize = count.values().sum();
    let most = [Turn::Up, Turn::Down, Turn::Over]
        .into_iter()
        .find(|t| count.get(&(*t as u8)).is_some_and(|n| *n * 10 > all * 6));
    let Some(turn) = most else { return Turn::No };
    let (w, h) = (p.wide, p.high);
    let point = |x: f32, y: f32| match turn {
        Turn::Up => (h - y, x),
        Turn::Down => (y, w - x),
        Turn::Over => (w - x, h - y),
        Turn::No => (x, y),
    };
    let bounds = |b: &Bounds| {
        let (a, c) = (point(b.x0, b.y0), point(b.x1, b.y1));
        Bounds {
            x0: a.0.min(c.0),
            y0: a.1.min(c.1),
            x1: a.0.max(c.0),
            y1: a.1.max(c.1),
        }
    };
    for x in &mut p.words {
        x.at = bounds(&x.at);
        x.base = match (turn, x.turn) {
            (Turn::Up, Turn::Up) => x.base,
            (Turn::Down, Turn::Down) => w - x.base,
            (Turn::Over, Turn::Over) => h - x.base,
            _ => x.at.y1 - 0.22 * x.size,
        };
        x.turn = match x.turn == turn {
            true => Turn::No,
            false => Turn::Up,
        };
    }
    for d in &mut p.drawn {
        d.1 = bounds(&d.1);
    }
    if turn == Turn::Over {
        let over = |r: &Rule, all: f32, along: f32| Rule {
            at: all - r.at,
            a: along - r.b,
            b: along - r.a,
        };
        p.across = p.across.iter().map(|r| over(r, h, w)).collect();
        p.down = p.down.iter().map(|r| over(r, w, h)).collect();
    } else {
        let (across, down) = (std::mem::take(&mut p.across), std::mem::take(&mut p.down));
        let line = |a: (f32, f32), b: (f32, f32), flat: bool| match flat {
            true => Rule {
                at: a.1,
                a: a.0.min(b.0),
                b: a.0.max(b.0),
            },
            false => Rule {
                at: a.0,
                a: a.1.min(b.1),
                b: a.1.max(b.1),
            },
        };
        p.down = across
            .iter()
            .map(|r| line(point(r.a, r.at), point(r.b, r.at), false))
            .collect();
        p.across = down
            .iter()
            .map(|r| line(point(r.at, r.a), point(r.at, r.b), true))
            .collect();
        (p.wide, p.high) = (h, w);
    }
    turn
}

/// Lines drawn in pieces, or twice, are one.
fn merged(mut rules: Vec<Rule>) -> Vec<Rule> {
    rules.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.a.total_cmp(&b.a)));
    let mut out: Vec<Rule> = vec![];
    let mut i = 0;
    while i < rules.len() {
        let mut j = i;
        while j < rules.len() && rules[j].at - rules[i].at < 1.3 {
            j += 1;
        }
        let mut row: Vec<Rule> = rules[i..j].to_vec();
        row.sort_by(|a, b| a.a.total_cmp(&b.a));
        let new = out.len();
        for r in row {
            match out[new..].last_mut() {
                Some(l) if r.a - l.b < 2.5 => l.b = l.b.max(r.b),
                _ => out.push(r),
            }
        }
        i = j;
    }
    out
}

fn places(mut all: Vec<f32>) -> Vec<f32> {
    all.sort_by(f32::total_cmp);
    let mut out: Vec<f32> = vec![];
    for v in all {
        if out.last().is_none_or(|l| v - l > 3.0) {
            out.push(v);
        }
    }
    out
}

fn within(all: &[f32], v: f32) -> Option<usize> {
    let i = all.iter().rposition(|x| *x <= v)?;
    (i + 1 < all.len()).then_some(i)
}

/// The text of a cell: its lines, or the words of a turned text in their order.
fn cell_text(words: Vec<Word>) -> (String, bool, bool) {
    let letters = |f: &dyn Fn(&Word) -> bool| -> usize {
        let its = words.iter().filter(|w| f(w));
        its.map(|w| w.text.len()).sum()
    };
    let all = letters(&|_| true);
    let bold = letters(&|w| w.bold) * 2 > all;
    let turned = letters(&|w| w.turn != Turn::No) * 2 > all;
    if !turned {
        let text: Vec<String> = lines(words).iter().map(Line::text).collect();
        return (glue(&text), bold, false);
    }
    let mut words = words;
    let up = words.iter().any(|w| w.turn == Turn::Up);
    words.sort_by(|a, b| {
        let near = (a.base - b.base).abs() < 0.4 * a.size;
        match (near, up) {
            (true, true) => b.at.y1.total_cmp(&a.at.y1),
            (true, false) => a.at.y0.total_cmp(&b.at.y0),
            (false, true) => a.base.total_cmp(&b.base),
            (false, false) => b.base.total_cmp(&a.base),
        }
    });
    // letters set apart from each other are one word
    let single = words.iter().filter(|w| w.text.chars().count() == 1).count();
    let spaced = words.len() > 3 && single * 10 >= words.len() * 7;
    let mut text = String::new();
    let mut before: Option<&Word> = None;
    for w in &words {
        if let Some(b) = before {
            let gap = match up {
                true => b.at.y0 - w.at.y1,
                false => w.at.y0 - b.at.y1,
            };
            if !spaced || gap.abs() > 0.8 * w.size {
                text.push(' ');
            }
        }
        text.push_str(&w.text);
        before = Some(w);
    }
    (text, bold, true)
}

/// Lines of one text. A line break stays: in a cell it can mean something.
fn glue(lines: &[String]) -> String {
    let mut out = String::new();
    for l in lines {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(l);
    }
    out
}

/// The tables with ruled lines. Their words and drawings are taken off the page.
pub fn grids(p: &mut Page) -> Vec<Grid> {
    let across = merged(std::mem::take(&mut p.across));
    let down = merged(std::mem::take(&mut p.down));
    let (across, down): (Vec<Rule>, Vec<Rule>) = (
        across.into_iter().filter(|r| r.b - r.a > 8.0).collect(),
        down.into_iter().filter(|r| r.b - r.a > 4.0).collect(),
    );
    p.across = across.clone();
    p.down = down.clone();
    // a drawing with thousands of lines is no table
    if across.len() * down.len() > 6_000_000 {
        return vec![];
    }
    // lines that touch each other belong together
    let n = across.len();
    let mut group: Vec<usize> = (0..n + down.len()).collect();
    fn root(g: &mut [usize], mut i: usize) -> usize {
        while g[i] != i {
            g[i] = g[g[i]];
            i = g[i];
        }
        i
    }
    for (i, h) in across.iter().enumerate() {
        for (j, v) in down.iter().enumerate() {
            let touch =
                v.at > h.a - 3.0 && v.at < h.b + 3.0 && h.at > v.a - 3.0 && h.at < v.b + 3.0;
            if touch {
                let (a, b) = (root(&mut group, i), root(&mut group, n + j));
                group[a] = b;
            }
        }
    }
    let mut parts: HashMap<usize, (Vec<Rule>, Vec<Rule>)> = HashMap::new();
    for i in 0..group.len() {
        let g = parts.entry(root(&mut group, i)).or_default();
        match i < n {
            true => g.0.push(across[i]),
            false => g.1.push(down[i - n]),
        }
    }
    let bounds = |g: &(Vec<Rule>, Vec<Rule>)| {
        let h = g.0.iter().map(|r| Bounds {
            x0: r.a,
            y0: r.at,
            x1: r.b,
            y1: r.at,
        });
        let v = g.1.iter().map(|r| Bounds {
            x0: r.at,
            y0: r.a,
            x1: r.at,
            y1: r.b,
        });
        h.chain(v).reduce(|a, b| a.with(&b)).unwrap_or_default()
    };
    let mut parts: Vec<(Bounds, Vec<Rule>, Vec<Rule>)> = parts
        .into_values()
        .filter(|g| g.0.len() > 1 && g.1.len() > 1)
        .map(|g| (bounds(&g), g.0, g.1))
        .collect();
    let area = |b: &Bounds| b.wide() * b.high();
    parts.sort_by(|a, b| area(&b.0).total_cmp(&area(&a.0)));
    let mut out: Vec<Grid> = vec![];
    for (at, across, down) in parts {
        // a box inside a cell is a drawing in it
        if let Some(g) = out.iter().find(|g| g.at.has(at.mid())) {
            if g.columns() > 0 {
                p.drawn.push((Drawn::Shape, at));
            }
            continue;
        }
        let xs = places(down.iter().map(|v| v.at).chain([at.x0, at.x1]).collect());
        let ys = places(across.iter().map(|h| h.at).chain([at.y0, at.y1]).collect());
        // one box around a text or a drawing is a frame, not a table
        if xs.len() < 3 && ys.len() < 4 || ys.len() < 3 {
            if at.high() > 20.0 && at.wide() > 20.0 {
                p.drawn.push((Drawn::Box, at));
            }
            continue;
        }
        if let Some(g) = grid(p, at, xs, ys, &across, &down) {
            out.push(g);
        }
    }
    p.words.retain(|w| !w.text.is_empty());
    out.sort_by(|a, b| a.at.y0.total_cmp(&b.at.y0));
    out
}

fn grid(
    p: &mut Page,
    at: Bounds,
    xs: Vec<f32>,
    ys: Vec<f32>,
    across: &[Rule],
    down: &[Rule],
) -> Option<Grid> {
    let (rows, cols) = (ys.len() - 1, xs.len() - 1);
    // the lines at each place, so that every cell looks at few of them
    let near = |rules: &[Rule], at: f32| -> Vec<Rule> {
        let its = rules.iter().filter(|r| (r.at - at).abs() < 3.5);
        its.copied().collect()
    };
    let down: Vec<Vec<Rule>> = xs.iter().map(|x| near(down, *x)).collect();
    let across: Vec<Vec<Rule>> = ys.iter().map(|y| near(across, *y)).collect();
    let on = |rules: &[Rule], mid: f32| rules.iter().any(|r| r.a < mid && r.b > mid);
    let mut owner = vec![vec![(0usize, 0usize); cols]; rows];
    for r in 0..rows {
        for c in 0..cols {
            let (x, y) = ((xs[c] + xs[c + 1]) / 2.0, (ys[r] + ys[r + 1]) / 2.0);
            let left = c > 0 && !on(&down[c], y);
            let above = r > 0 && !on(&across[r], x);
            owner[r][c] = match (left, above) {
                (true, _) => owner[r][c - 1],
                (_, true) => owner[r - 1][c],
                _ => (r, c),
            };
        }
    }
    // a drawing made of level lines, such as stairs, is no table
    let own: HashSet<(usize, usize)> = owner.iter().flatten().copied().collect();
    if own.len() < 2 || own.len() * 8 < rows * cols && rows * cols > 200 {
        return None;
    }
    let mut words: HashMap<(usize, usize), Vec<Word>> = HashMap::new();
    for w in &mut p.words {
        let (x, _) = w.at.mid();
        let y = match w.turn {
            Turn::No | Turn::Over => w.base - 0.3 * w.size,
            _ => w.at.mid().1,
        };
        let (Some(r), Some(c)) = (within(&ys, y), within(&xs, x)) else {
            continue;
        };
        words.entry(owner[r][c]).or_default().push(w.clone());
        w.text.clear();
    }
    if words.len() < 2 {
        // no table: the words go back
        let back: Vec<Word> = words.into_values().flatten().collect();
        p.words.extend(back);
        return None;
    }
    // the size of each cell, for the drawings in it
    let mut size: HashMap<(usize, usize), Bounds> = HashMap::new();
    for r in 0..rows {
        for c in 0..cols {
            let b = Bounds {
                x0: xs[c],
                y0: ys[r],
                x1: xs[c + 1],
                y1: ys[r + 1],
            };
            let s = size.entry(owner[r][c]).or_insert(b);
            *s = s.with(&b);
        }
    }
    let mut pictures: HashMap<(usize, usize), Bounds> = HashMap::new();
    // how much of a row has a ground of its own
    let mut shaded: HashMap<usize, f32> = HashMap::new();
    p.drawn.retain(|(what, b)| {
        let (x, y) = b.mid();
        let (Some(r), Some(c)) = (within(&ys, y), within(&xs, x)) else {
            return true;
        };
        let cell = owner[r][c];
        let s = size[&cell];
        let inside = b.x0 > s.x0 + 1.5 && b.x1 < s.x1 - 1.5 && b.y0 > s.y0 + 1.5;
        let inside = inside && b.y1 < s.y1 - 1.5;
        let fills = b.wide() * b.high() > 0.6 * s.wide() * s.high();
        if *what == Drawn::Box && (!inside || fills) {
            if b.high() > 0.5 * s.high() && b.wide() > 0.5 * s.wide() {
                let on = shaded.entry(r).or_default();
                *on = on.max(0.0) + s.wide();
            }
            return false;
        }
        // a drawing is larger than the line under a word, and a filled box is only the ground of
        // a text
        let mine = words.get(&cell);
        // (also one around a single word, as code is often printed)
        let around = |w: &Word| {
            let (x, y) = w.at.mid();
            x > b.x0 && x < b.x1 && y > b.y0 && y < b.y1 && b.high() < 1.8 * w.size
        };
        let ground = mine.is_some_and(|w| *what == Drawn::Box || w.iter().any(around));
        if b.wide() > 4.0 && b.high() > 4.0 && !ground {
            let e = pictures.entry(cell).or_insert(*b);
            *e = e.with(b);
        }
        false
    });
    let mut cells: HashMap<(usize, usize), Cell> = HashMap::new();
    let mut turned: HashSet<usize> = HashSet::new();
    for (k, w) in words {
        let (text, bold, is_turned) = cell_text(w);
        if is_turned {
            turned.insert(k.0);
        }
        cells.insert(
            k,
            Cell {
                text,
                bold,
                picture: None,
            },
        );
    }
    for (k, b) in pictures {
        cells.entry(k).or_default().picture = Some(b);
    }
    let mut out = vec![];
    for r in 0..rows {
        // a line that only some columns have: the row goes on
        if (0..cols).all(|c| owner[r][c].0 != r) {
            continue;
        }
        let row: Vec<Option<Cell>> = (0..cols)
            .map(|c| {
                let o = owner[r][c];
                let left = c > 0 && owner[r][c - 1] == o;
                (!left).then(|| cells.get(&o).cloned().unwrap_or_default())
            })
            .collect();
        let end = (r..rows)
            .take_while(|n| *n == r || (0..cols).all(|c| owner[*n][c].0 != *n))
            .last();
        out.push(Row {
            cells: row,
            at: Bounds {
                x0: xs[0],
                y0: ys[r],
                x1: xs[cols],
                y1: ys[end.unwrap_or(r) + 1],
            },
            shaded: shaded.get(&r).is_some_and(|w| *w > 0.6 * at.wide()) || turned.contains(&r),
        });
    }
    Some(Grid { at, xs, rows: out })
}

/// The running heads and feet: what stands at the same height with the same words (but for
/// numbers) on several pages. Returns for each page the texts taken off it, top first.
pub fn edges(pages: &mut [Vec<Line>], highs: &[f32]) -> Vec<Vec<(f32, String)>> {
    let plain = |t: &str| -> String {
        let t: String = t
            .chars()
            .map(|c| if c.is_ascii_digit() { '#' } else { c })
            .collect();
        // a page number in Roman numerals
        let roman = t.len() < 8 && t.chars().all(|c| "ivxlc-. ".contains(c));
        if roman {
            "#".into()
        } else {
            t.replace("##", "#").replace("##", "#")
        }
    };
    let size = {
        let mut by: HashMap<i32, usize> = HashMap::new();
        for l in pages.iter().flatten() {
            *by.entry((l.size * 2.0).round() as i32).or_default() += l.words.len();
        }
        by.into_iter()
            .max_by_key(|x| (x.1, x.0))
            .map_or(10.0, |x| x.0 as f32 / 2.0)
    };
    // (the title of a chapter that starts a page is much larger than the text)
    let edge = |l: &Line, high: f32| {
        (l.at.y1 < 0.14 * high || l.at.y0 > 0.88 * high) && l.size < 1.5 * size
    };
    let mut on: HashMap<(i32, String), HashSet<usize>> = HashMap::new();
    for (i, p) in pages.iter().enumerate() {
        for l in p.iter().filter(|l| edge(l, highs[i])) {
            let key = ((l.base / 4.0).round() as i32, plain(&l.text()));
            on.entry(key).or_default().insert(i);
        }
    }
    let least = (pages.len() / 40).clamp(2, 6);
    let mut out = vec![vec![]; pages.len()];
    for (i, p) in pages.iter_mut().enumerate() {
        let high = highs[i];
        p.retain(|l| {
            if !edge(l, high) {
                return true;
            }
            let (at, text) = ((l.base / 4.0).round() as i32, l.text());
            let key = plain(&text);
            let often: usize = (-1..=1)
                .filter_map(|d| on.get(&(at + d, key.clone())))
                .map(HashSet::len)
                .sum();
            let number = key.trim_matches(['-', ' ', '.', '/']) == "#";
            let gone = often >= least || (number && often > 1) || (number && pages_few(highs));
            if gone {
                out[i].push((l.base, text));
            }
            !gone
        });
    }
    out
}

fn pages_few(highs: &[f32]) -> bool {
    highs.len() < 4
}
