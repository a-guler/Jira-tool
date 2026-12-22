//! PDF files. A PDF has no paragraphs or tables, only letters at places. The lines are put
//! together from the places of the letters, tables from the ruled lines (or the header above their
//! columns), and the rest is text that goes on over the end of a page. What stands at the top or
//! bottom of many pages is the header or footer.
use std::panic::{catch_unwind, AssertUnwindSafe};

use pdf_extract::{ColorSpace, MediaBox, OutputDev, OutputError, Path, PathOp, Transform};

use super::*;

#[derive(Debug, Clone)]
struct Word {
    x: f64,
    end: f64,
    /// From the top of the page
    y: f64,
    size: f64,
    text: String,
}

/// Letters that follow each other at the same height.
#[derive(Debug, Clone, Default)]
struct Line {
    y: f64,
    size: f64,
    words: Vec<Word>,
}

/// A ruled line: `at` its height (or place from the left), from `a` to `b`.
#[derive(Debug, Clone, Copy)]
struct Rule {
    at: f64,
    a: f64,
    b: f64,
}

#[derive(Debug, Default)]
struct Page {
    height: f64,
    lines: Vec<Line>,
    across: Vec<Rule>,
    down: Vec<Rule>,
}

#[derive(Default)]
struct Pages {
    all: Vec<Page>,
    top: f64,
    /// Where the last letter ended, and whether a space came after it
    last: Option<(f64, bool)>,
}

impl Line {
    fn text(&self) -> String {
        let words: Vec<&str> = self.words.iter().map(|w| w.text.as_str()).collect();
        squash(&words.join(" "))
    }

    /// The size of most letters: the sign of a list can be bigger.
    fn letters(&self) -> f64 {
        usual(self.words.iter().map(|w| (w.size, w.text.len())))
    }

    fn end(&self) -> f64 {
        self.words.iter().map(|w| w.end).fold(0.0, f64::max)
    }

    /// Words with more than a space between them are apart.
    fn parts(&self) -> Vec<(f64, String)> {
        let mut out: Vec<(f64, String)> = vec![];
        let mut end = f64::MIN;
        for w in &self.words {
            match out.last_mut() {
                Some(p) if w.x - end < self.size * 0.9 => {
                    p.1.push(' ');
                    p.1.push_str(&w.text);
                }
                _ => out.push((w.x, w.text.clone())),
            }
            end = w.end;
        }
        out
    }
}

impl Pages {
    fn rules(&mut self, m: &Transform, path: &Path, filled: bool) {
        let top = self.top;
        let Some(page) = self.all.last_mut() else {
            return;
        };
        let to = |x: f64, y: f64| {
            (
                x * m.m11 + y * m.m21 + m.m31,
                top - (x * m.m12 + y * m.m22 + m.m32),
            )
        };
        let mut line = |(x0, y0): (f64, f64), (x1, y1): (f64, f64)| {
            let (w, h) = ((x1 - x0).abs(), (y1 - y0).abs());
            if h < 1.5 && w > 8.0 {
                let at = (y0 + y1) / 2.0;
                page.across.push(Rule {
                    at,
                    a: x0.min(x1),
                    b: x0.max(x1),
                });
            } else if w < 1.5 && h > 4.0 {
                let at = (x0 + x1) / 2.0;
                page.down.push(Rule {
                    at,
                    a: y0.min(y1),
                    b: y0.max(y1),
                });
            }
        };
        let (mut from, mut first) = ((0.0, 0.0), (0.0, 0.0));
        for op in &path.ops {
            match *op {
                PathOp::MoveTo(x, y) => {
                    from = to(x, y);
                    first = from;
                }
                PathOp::LineTo(x, y) => {
                    let p = to(x, y);
                    if !filled {
                        line(from, p);
                    }
                    from = p;
                }
                PathOp::CurveTo(.., x, y) => from = to(x, y),
                PathOp::Rect(x, y, w, h) => {
                    let (a, c) = (to(x, y), to(x + w, y + h));
                    let (b, d) = ((c.0, a.1), (a.0, c.1));
                    let thin = (a.0 - c.0).abs() < 3.0 || (a.1 - c.1).abs() < 3.0;
                    if thin {
                        // a line drawn as a narrow box
                        let mid = ((a.0 + c.0) / 2.0, (a.1 + c.1) / 2.0);
                        match (a.0 - c.0).abs() < 3.0 {
                            true => line((mid.0, a.1), (mid.0, c.1)),
                            false => line((a.0, mid.1), (c.0, mid.1)),
                        }
                    } else if !filled {
                        for (p, q) in [(a, b), (b, c), (c, d), (d, a)] {
                            line(p, q);
                        }
                    }
                }
                PathOp::Close => {
                    if !filled {
                        line(from, first);
                    }
                    from = first;
                }
            }
        }
    }
}

impl OutputDev for Pages {
    fn begin_page(
        &mut self,
        _: u32,
        media: &MediaBox,
        _: Option<(f64, f64, f64, f64)>,
    ) -> Result<(), OutputError> {
        self.top = media.ury;
        self.last = None;
        self.all.push(Page {
            height: media.ury - media.lly,
            ..Default::default()
        });
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    fn output_character(
        &mut self,
        m: &Transform,
        width: f64,
        _spacing: f64,
        font_size: f64,
        char: &str,
    ) -> Result<(), OutputError> {
        let Some(page) = self.all.last_mut() else {
            return Ok(());
        };
        let size = (font_size * m.m21.hypot(m.m22)).abs().max(0.1);
        let wide = width * (font_size * m.m11.hypot(m.m12)).abs();
        // a page that is turned: along the direction of the text
        let (x, y) = match m.m12.abs() > m.m11.abs() {
            true if m.m12 > 0.0 => (m.m32, m.m31),
            true => (-m.m32, -m.m31),
            false => (m.m31, self.top - m.m32),
        };
        // marks of lists in the symbol fonts
        let c: String = char
            .chars()
            .map(|c| {
                if ('\u{f000}'..='\u{f0ff}').contains(&c) {
                    '•'
                } else {
                    c
                }
            })
            .collect();
        let same = page
            .lines
            .last()
            .is_some_and(|l| (l.y - y).abs() < 0.4 * l.size.max(size));
        if !same {
            page.lines.push(Line {
                y,
                size,
                words: vec![],
            });
            self.last = None;
        }
        let line = page.lines.last_mut().expect("a line");
        line.size = line.size.max(size);
        if c.trim().is_empty() {
            self.last = self.last.map(|l| (l.0, true));
            return Ok(());
        }
        let goes_on = self
            .last
            .is_some_and(|(end, space)| !space && x - end < 0.15 * size && x - end > -size);
        match line.words.last_mut() {
            Some(w) if goes_on => {
                w.text.push_str(&c);
                w.end = x + wide;
            }
            _ => line.words.push(Word {
                x,
                end: x + wide,
                y,
                size,
                text: c,
            }),
        }
        self.last = Some((x + wide, false));
        Ok(())
    }

    fn begin_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_line(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    fn stroke(
        &mut self,
        m: &Transform,
        _: &ColorSpace,
        _: &[f64],
        path: &Path,
    ) -> Result<(), OutputError> {
        self.rules(m, path, false);
        Ok(())
    }
    fn fill(
        &mut self,
        m: &Transform,
        _: &ColorSpace,
        _: &[f64],
        path: &Path,
    ) -> Result<(), OutputError> {
        self.rules(m, path, true);
        Ok(())
    }
}

/// A table on a page, with the places of its columns.
struct Found {
    xs: Vec<f64>,
    rows: Vec<Vec<String>>,
    /// The line of the page it stands at
    at: usize,
    /// Nothing but it follows on the page
    last: bool,
}

/// Places that are nearly the same are one.
fn places(mut all: Vec<f64>) -> Vec<f64> {
    all.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = vec![];
    for v in all {
        if out.last().is_none_or(|l| v - l > 3.0) {
            out.push(v);
        }
    }
    out
}

fn within(all: &[f64], v: f64) -> Option<usize> {
    let i = all.iter().rposition(|x| *x <= v)?;
    (i + 1 < all.len()).then_some(i)
}

/// The ruled lines that touch each other, as groups.
fn frames(p: &Page) -> Vec<(Vec<Rule>, Vec<Rule>)> {
    let n = p.across.len();
    let mut group: Vec<usize> = (0..n + p.down.len()).collect();
    fn root(g: &mut [usize], mut i: usize) -> usize {
        while g[i] != i {
            g[i] = g[g[i]];
            i = g[i];
        }
        i
    }
    for (i, h) in p.across.iter().enumerate() {
        for (j, v) in p.down.iter().enumerate() {
            let touch =
                v.at > h.a - 3.0 && v.at < h.b + 3.0 && h.at > v.a - 3.0 && h.at < v.b + 3.0;
            if touch {
                let (a, b) = (root(&mut group, i), root(&mut group, n + j));
                group[a] = b;
            }
        }
    }
    let mut out: HashMap<usize, (Vec<Rule>, Vec<Rule>)> = HashMap::new();
    for i in 0..group.len() {
        let g = out.entry(root(&mut group, i)).or_default();
        match i < n {
            true => g.0.push(p.across[i]),
            false => g.1.push(p.down[i - n]),
        }
    }
    let mut out: Vec<_> = out
        .into_values()
        .filter(|g| !g.0.is_empty() && !g.1.is_empty())
        .collect();
    let top = |g: &(Vec<Rule>, Vec<Rule>)| g.0.iter().map(|r| r.at).fold(f64::MAX, f64::min);
    out.sort_by(|a, b| top(a).total_cmp(&top(b)));
    out
}

/// The tables with ruled lines. Their words are taken off the page.
fn ruled(p: &mut Page) -> Vec<Found> {
    // a drawing with thousands of lines is no table
    if p.across.len() * p.down.len() > 4_000_000 {
        return vec![];
    }
    let mut out = vec![];
    for (across, down) in frames(p) {
        let ends = across.iter().flat_map(|h| [h.a, h.b]);
        let (left, right) = ends.fold((f64::MAX, f64::MIN), |a, v| (a.0.min(v), a.1.max(v)));
        let xs = places(down.iter().map(|v| v.at).chain([left, right]).collect());
        let ends = down.iter().flat_map(|v| [v.a, v.b]);
        let (top, bottom) = ends.fold((f64::MAX, f64::MIN), |a, v| (a.0.min(v), a.1.max(v)));
        let ys = places(across.iter().map(|h| h.at).chain([top, bottom]).collect());
        if xs.len() < 3 || ys.len() < 3 {
            continue;
        }
        let (rows, cols) = (ys.len() - 1, xs.len() - 1);
        let on = |r: &Rule, at: f64, mid: f64| (r.at - at).abs() < 3.5 && r.a < mid && r.b > mid;
        // cells over several rows or columns: no line between them
        let mut owner = vec![vec![(0, 0); cols]; rows];
        for r in 0..rows {
            for c in 0..cols {
                let (x, y) = ((xs[c] + xs[c + 1]) / 2.0, (ys[r] + ys[r + 1]) / 2.0);
                owner[r][c] = if c > 0 && !down.iter().any(|v| on(v, xs[c], y)) {
                    owner[r][c - 1]
                } else if r > 0 && !across.iter().any(|h| on(h, ys[r], x)) {
                    owner[r - 1][c]
                } else {
                    (r, c)
                };
            }
        }
        let place = |w: &Word| {
            let (x, y) = ((w.x + w.end) / 2.0, w.y - 0.3 * w.size);
            Some((within(&ys, y)?, within(&xs, x)?))
        };
        let mut cells: Vec<Vec<Vec<Word>>> = vec![vec![vec![]; cols]; rows];
        let mut at = None;
        for (i, l) in p.lines.iter_mut().enumerate() {
            l.words.retain(|w| {
                let Some((r, c)) = place(w) else { return true };
                let (r, c) = owner[r][c];
                cells[r][c].push(w.clone());
                at.get_or_insert(i);
                false
            });
        }
        let Some(at) = at else { continue };
        let text = |mut words: Vec<Word>| {
            words.sort_by(|a, b| match (a.y - b.y).abs() < 0.4 * a.size {
                true => a.x.total_cmp(&b.x),
                false => a.y.total_cmp(&b.y),
            });
            let words: Vec<String> = words.into_iter().map(|w| w.text).collect();
            squash(&words.join(" "))
        };
        let rows = cells
            .into_iter()
            .map(|r| r.into_iter().map(text).collect())
            .collect();
        let below = p
            .lines
            .iter()
            .flat_map(|l| &l.words)
            .any(|w| w.y > ys[ys.len() - 1]);
        out.push(Found {
            xs,
            rows,
            at,
            last: !below,
        });
    }
    out
}

/// A table without ruled lines, below a header that names an id and a text column. `open`: the
/// columns of the one the page before ended with.
fn aligned(p: &mut Page, mut open: Option<Vec<f64>>) -> Vec<Found> {
    // the lines as the eye sees them
    let mut words: Vec<(usize, Word)> = vec![];
    for (i, l) in p.lines.iter().enumerate() {
        words.extend(l.words.iter().map(|w| (i, w.clone())));
    }
    words.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
    let mut seen: Vec<(Vec<usize>, Line)> = vec![];
    for (i, w) in words {
        match seen.last_mut() {
            Some((from, l)) if (w.y - l.y).abs() < 0.4 * l.size.max(w.size) => {
                l.size = l.size.max(w.size);
                l.words.push(w);
                from.push(i);
            }
            _ => seen.push((
                vec![i],
                Line {
                    y: w.y,
                    size: w.size,
                    words: vec![w],
                },
            )),
        }
    }
    for (_, l) in &mut seen {
        l.words.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
    let mut out: Vec<Found> = vec![];
    let mut used: Vec<(f64, f64)> = vec![];
    let mut k = 0;
    while k < seen.len() {
        let parts = seen[k].1.parts();
        let texts: Vec<String> = parts.iter().map(|p| p.1.clone()).collect();
        let near = |a: f64, b: f64| (a - b).abs() < 3.0;
        let header = texts.len() > 1 && table::is_head(&texts);
        let goes_on = k == 0
            && !header
            && open.as_ref().is_some_and(|xs| {
                let hits = parts
                    .iter()
                    .filter(|p| xs.iter().any(|x| near(*x, p.0)))
                    .count();
                hits > 1 && hits == parts.len()
            });
        let xs = match (header, goes_on) {
            (true, _) => parts.iter().map(|p| p.0).collect(),
            (_, true) => open.take().unwrap_or_default(),
            _ => {
                k += 1;
                continue;
            }
        };
        let id = match header {
            true => texts.iter().position(|t| table::is_id_head(t)).unwrap_or(0),
            false => 0,
        };
        let mut rows: Vec<Vec<String>> = vec![];
        let (first, mut last) = (k, k);
        for (n, (_, l)) in seen.iter().enumerate().skip(k) {
            let before = if n == k { l.y } else { seen[last].1.y };
            let mut row = vec![String::new(); xs.len()];
            let mut fits = l.y - before < 4.0 * l.size;
            for w in &l.words {
                let c = xs.iter().rposition(|x| *x <= w.x + 0.5 * w.size);
                // a word over the gap between two columns: the text goes on below the table
                let over = c
                    .and_then(|c| xs.get(c + 1))
                    .is_some_and(|x| w.end > x + 1.0);
                match c {
                    Some(c) if !over => {
                        row[c].push(' ');
                        row[c].push_str(&w.text);
                    }
                    _ => fits = false,
                }
            }
            if !fits && n > k {
                break;
            }
            let row: Vec<String> = row.iter().map(|t| squash(t)).collect();
            let filled = row.iter().filter(|t| !t.is_empty()).count();
            let id_only = filled == 1 && !row[id].is_empty() && id_of(&row[id]).is_none();
            // "4 Interfaces" in the first column alone is the next chapter
            if n > k && id_only && row[id].contains(' ') {
                break;
            }
            let line_between = n > k
                && p.across
                    .iter()
                    .any(|h| h.at > before && h.at < l.y - 0.5 * l.size && h.b - h.a > 40.0);
            if n == k || !row[id].is_empty() || line_between || rows.is_empty() {
                rows.push(row);
            } else if let Some(r) = rows.last_mut() {
                for (c, t) in r.iter_mut().zip(row) {
                    *c = squash(&format!("{c} {t}"));
                }
            }
            last = n;
        }
        if rows.len() > usize::from(header) {
            used.push((seen[first].1.y - 1.0, seen[last].1.y + 1.0));
            let at = seen[first..=last]
                .iter()
                .flat_map(|s| s.0.iter().copied())
                .min();
            out.push(Found {
                xs,
                rows,
                at: at.unwrap_or(0),
                last: last + 1 == seen.len(),
            });
        }
        k = last + 1;
    }
    for l in &mut p.lines {
        l.words
            .retain(|w| !used.iter().any(|(a, b)| w.y >= *a && w.y <= *b));
    }
    out
}

/// The outermost lines of a page at the top and at the bottom, up to the first gap: only there
/// can a header or footer be. From where to where the text between them is.
fn between_edges(p: &Page) -> (f64, f64) {
    let mut ys: Vec<(f64, f64)> = p.lines.iter().map(|l| (l.y, l.size)).collect();
    ys.sort_by(|a, b| a.0.total_cmp(&b.0));
    let gap = |a: &(f64, f64), b: &(f64, f64)| (b.0 - a.0).abs() > 2.0 * a.1.max(b.1);
    let first = ys.windows(2).position(|w| gap(&w[0], &w[1]));
    let last = ys.windows(2).rposition(|w| gap(&w[0], &w[1]));
    match (first, last) {
        (Some(a), Some(b)) => (
            (ys[a].0 + 0.1).min(0.15 * p.height),
            (ys[b + 1].0 - 0.1).max(0.85 * p.height),
        ),
        _ => (0.0, p.height),
    }
}

/// The header and footer: lines at the edge that many pages have, but for their numbers.
fn edges(pages: &mut [Page]) -> Vec<String> {
    let numbers = |t: &str| -> String {
        t.chars()
            .map(|c| if c.is_ascii_digit() { '#' } else { c })
            .collect()
    };
    let inner: Vec<(f64, f64)> = pages.iter().map(between_edges).collect();
    let edge = |i: usize, l: &Line| l.y < inner[i].0 || l.y > inner[i].1;
    let mut on: HashMap<String, HashSet<usize>> = HashMap::new();
    for (i, p) in pages.iter().enumerate() {
        for l in p.lines.iter().filter(|l| edge(i, l)) {
            on.entry(numbers(&l.text())).or_default().insert(i);
        }
    }
    let most = (pages.len() as f64 * 0.4).ceil().max(2.0) as usize;
    let (mut out, mut once) = (vec![], HashSet::new());
    for (i, p) in pages.iter_mut().enumerate() {
        p.lines.retain(|l| {
            let (text, key) = (l.text(), numbers(&l.text()));
            let parts: Vec<String> = l.parts().into_iter().map(|p| p.1).collect();
            let often = on.get(&key).is_some_and(|s| s.len() >= most);
            let gone = edge(i, l) && often && !table::is_head(&parts);
            if gone && key.chars().any(char::is_alphabetic) && once.insert(key) {
                out.push(text);
            }
            !gone
        });
    }
    out
}

/// The value most lines have.
fn usual(all: impl Iterator<Item = (f64, usize)>) -> f64 {
    let mut count: HashMap<i64, usize> = HashMap::new();
    for (v, n) in all {
        *count.entry((v * 2.0).round() as i64).or_default() += n;
    }
    let best = count.into_iter().max_by_key(|(v, n)| (*n, *v));
    best.map_or(0.0, |(v, _)| v as f64 / 2.0)
}

fn layout(mut pages: Vec<Page>) -> Vec<Block> {
    let edge = edges(&mut pages);
    for p in &mut pages {
        for l in &mut p.lines {
            l.words.sort_by(|a, b| a.x.total_cmp(&b.x));
        }
    }
    let mut out: Vec<Block> = edge
        .into_iter()
        .map(|t| Block::Left(t, Why::PageEdge))
        .collect();
    // the tables of each page; one that goes on over the end of a page is put together
    let mut tables: Vec<Vec<Found>> = vec![];
    for p in &mut pages {
        let open = tables
            .last()
            .and_then(|t: &Vec<Found>| t.last())
            .filter(|t| t.last);
        let open = open.map(|t| t.xs.clone());
        let mut found = ruled(p);
        p.lines.retain(|l| !l.words.is_empty());
        found.extend(aligned(p, open));
        found.sort_by_key(|f| f.at);
        tables.push(found);
    }
    for (i, page) in pages.iter().enumerate().skip(1) {
        let (before, now) = tables.split_at_mut(i);
        // nothing but the table stands above it
        let above = |at: usize| page.lines.iter().take(at).all(|l| l.words.is_empty());
        let first = now[0].first().is_some_and(|f| above(f.at));
        let from = (0..i).rev().find(|j| !before[*j].is_empty());
        let Some(prev) = from.and_then(|j| before[j].last_mut()) else {
            continue;
        };
        let same = |a: &[f64], b: &[f64]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 4.0)
        };
        if !(first && prev.last && same(&prev.xs, &now[0][0].xs)) {
            continue;
        }
        let mut next = now[0].remove(0);
        let head = prev.rows.first().cloned().unwrap_or_default();
        next.rows.retain(|r| *r != head);
        // a row that was cut: no id, and the text before it did not end
        if let (Some(a), Some(b)) = (prev.rows.last_mut(), next.rows.first()) {
            let cut = b.first().is_some_and(String::is_empty)
                && a.iter().zip(b).any(|(a, b)| {
                    !b.is_empty() && !a.is_empty() && !a.ends_with(['.', ';', '!', '?'])
                });
            if cut {
                for (a, b) in a.iter_mut().zip(b) {
                    *a = squash(&format!("{a} {b}"));
                }
                next.rows.remove(0);
            }
        }
        prev.rows.extend(next.rows);
        prev.last = next.last;
    }
    // the rest is text
    let lines = || pages.iter().flat_map(|p| &p.lines);
    let body = usual(lines().map(|l| (l.letters(), l.text().len())));
    let gaps = pages
        .iter()
        .flat_map(|p| p.lines.windows(2))
        .map(|w| (w[1].y - w[0].y, 1));
    let pitch = usual(gaps.filter(|(g, _)| *g > 2.0 && *g < 4.0 * body.max(6.0)));
    let left = lines()
        .filter_map(|l| l.words.first())
        .map(|w| w.x)
        .fold(f64::MAX, f64::min);
    let mut ends: Vec<f64> = lines().map(Line::end).collect();
    ends.sort_by(f64::total_cmp);
    let right = ends.get(ends.len() * 9 / 10).copied().unwrap_or(0.0);
    let mut text = String::new();
    let mut before: Option<(f64, f64, String)> = None;
    for (p, found) in pages.iter().zip(tables) {
        let mut found = found.into_iter().peekable();
        let mut new_page = true;
        for i in 0..=p.lines.len() {
            while found
                .peek()
                .is_some_and(|f| f.at <= i || i == p.lines.len())
            {
                let f = found.next().expect("a table");
                out.extend(text_blocks(&std::mem::take(&mut text)));
                out.extend(table_blocks(&f.rows));
                before = None;
            }
            let Some(l) = p.lines.get(i) else { break };
            let t = l.text();
            if t.is_empty() {
                continue;
            }
            if let Some((y, end, last)) = &before {
                let gap = l.y - y;
                let jump = !new_page && gap > 1.35 * pitch;
                // a line that ends early was the last of its paragraph
                let short = *end < left + 0.7 * (right - left)
                    && t.chars().next().is_some_and(|c| c.is_uppercase());
                let ended = last.ends_with(['.', ';', ':', '!', '?']);
                if jump || short || (new_page && ended) {
                    text.push('\n');
                }
            }
            let title = l.letters() > 1.12 * body && t.chars().count() < 120 && !asks(&t);
            if title && !t.starts_with('#') {
                text.push_str("\n# ");
            }
            text.push_str(&t);
            text.push('\n');
            before = Some((l.y, l.end(), t));
            new_page = false;
        }
    }
    out.extend(text_blocks(&text));
    out
}

pub(super) fn blocks(bytes: &[u8]) -> Result<Vec<Block>> {
    // the PDF library gives up on some files with a panic
    let placed = catch_unwind(AssertUnwindSafe(|| -> Result<Vec<Block>> {
        let mut doc = pdf_extract::Document::load_mem(bytes)?;
        if doc.is_encrypted() {
            doc.decrypt("")?;
        }
        let mut pages = Pages::default();
        pdf_extract::output_doc(&doc, &mut pages)?;
        Ok(layout(pages.all))
    }));
    let some = |b: &Vec<Block>| b.iter().any(|b| !matches!(b, Block::Left(..)));
    if let Ok(Ok(b)) = placed {
        if some(&b) {
            return Ok(b);
        }
    }
    let text = catch_unwind(AssertUnwindSafe(|| {
        pdf_extract::extract_text_from_mem(bytes)
    }))
    .map_err(|_| anyhow!("could not read this PDF"))?
    .map_err(|e| anyhow!("could not read this PDF: {e}"))?;
    if text.trim().is_empty() {
        bail!("this PDF has no text (a scanned document?): export it with text, or as Word");
    }
    Ok(text_blocks(&text))
}
