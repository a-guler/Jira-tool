//! The page as PDF, written here: one page of text, lines and boxes needs no library. The two
//! fonts are in the file, so Turkish letters are there on every computer.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;

use anyhow::{anyhow, Result};

use super::{Page, Section, Tone, FIGURES_IN_A_ROW};

/// Noto Sans with the Latin, Greek and Cyrillic letters (static/fonts/OFL.txt).
const REGULAR: &[u8] = include_bytes!("../../static/fonts/NotoSans-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../static/fonts/NotoSans-Bold.ttf");

/// A4, in points.
const WIDE: f32 = 595.28;
const HIGH: f32 = 841.89;
const EDGE: f32 = 40.0;
/// The width of the text.
pub(super) const INNER: f32 = WIDE - 2.0 * EDGE;
const ROW: f32 = 15.0;
/// The size of the texts of a table, and the space beside them.
const CELL: f32 = 8.5;
const PAD: f32 = 5.0;
const LINE: (u8, u8, u8) = (214, 219, 227);

pub(super) struct Font {
    face: ttf_parser::Face<'static>,
    file: &'static [u8],
    name: &'static str,
}

impl Font {
    fn new(file: &'static [u8], name: &'static str) -> Result<Self> {
        let face = ttf_parser::Face::parse(file, 0).map_err(|e| anyhow!("font {name}: {e}"))?;
        Ok(Font { face, file, name })
    }
    pub(super) fn regular() -> Result<Self> {
        Self::new(REGULAR, "NotoSans-Regular")
    }
    pub(super) fn bold() -> Result<Self> {
        Self::new(BOLD, "NotoSans-Bold")
    }
    /// The number of a letter in the font; one it does not have is shown as a question mark.
    fn glyph(&self, c: char) -> u16 {
        let of = |c| self.face.glyph_index(c).map(|g| g.0);
        of(c).or_else(|| of('?')).unwrap_or(0)
    }
    /// In thousandths of the size.
    fn advance(&self, glyph: u16) -> f32 {
        let w = self.face.glyph_hor_advance(ttf_parser::GlyphId(glyph));
        1000.0 * f32::from(w.unwrap_or(0)) / f32::from(self.face.units_per_em())
    }
    pub(super) fn width(&self, text: &str, size: f32) -> f32 {
        let all = text.chars().map(|c| self.advance(self.glyph(c)));
        all.sum::<f32>() * size / 1000.0
    }
    /// The text as far as it fits in `width`.
    pub(super) fn fit(&self, text: &str, size: f32, width: f32) -> String {
        if self.width(text, size) <= width {
            return text.to_string();
        }
        let mut out: Vec<char> = text.chars().collect();
        while !out.is_empty() {
            out.pop();
            let short: String = out.iter().collect();
            let short = format!("{}…", short.trim_end());
            if self.width(&short, size) <= width {
                return short;
            }
        }
        String::new()
    }
    /// At most `most` lines of this width; the last one is cut.
    pub(super) fn wrap(&self, text: &str, size: f32, width: f32, most: usize) -> Vec<String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut lines = vec![String::new()];
        for (i, w) in words.iter().enumerate() {
            let full = lines.len() == most;
            let Some(line) = lines.last_mut() else { break };
            let more = [line.as_str(), w].join(" ");
            let more = more.trim_start();
            if line.is_empty() || self.width(more, size) <= width {
                *line = self.fit(more, size, width);
            } else if full {
                let rest = format!("{line} {}", words[i..].join(" "));
                *line = self.fit(&rest, size, width);
                break;
            } else {
                lines.push(self.fit(w, size, width));
            }
        }
        lines
    }
}

/// The widths of the columns of a table, in points.
pub(super) fn columns(s: &Section) -> Vec<f32> {
    let all: u32 = s.widths.iter().sum::<u32>().max(1);
    let share = |w: &u32| INNER * *w as f32 / all as f32;
    s.widths.iter().map(share).collect()
}

/// The page with every text cut to its place, so that a row is one line in both files.
pub(super) fn fitted(p: &Page) -> Result<Page> {
    let (thin, bold) = (Font::regular()?, Font::bold()?);
    let mut p = p.clone();
    p.title = bold.fit(&p.title, TITLE, INNER);
    p.line = thin.fit(&p.line, 9.0, INNER);
    p.verdict = bold.fit(&p.verdict, 13.0, INNER - 24.0);
    p.why = thin.wrap(&p.why, WHY, INNER - 24.0, 3).join(" ");
    let wide = box_wide() - 16.0;
    for f in &mut p.figures {
        f.label = thin.fit(&f.label, 8.0, wide);
        f.value = bold.fit(&f.value, VALUE, wide);
        f.note = thin.fit(
            &f.note,
            8.0,
            (wide - 6.0 - bold.width(&f.value, VALUE)).max(0.0),
        );
    }
    for s in &mut p.sections {
        let wide = columns(s);
        for (h, w) in s.heads.iter_mut().zip(&wide) {
            *h = thin.fit(h, 8.0, w - 2.0 * PAD);
        }
        for r in &mut s.rows {
            for (c, w) in r.iter_mut().zip(&wide) {
                c.text = thin.fit(&c.text, CELL, w - 2.0 * PAD);
            }
        }
    }
    Ok(p)
}

const TITLE: f32 = 18.0;
const WHY: f32 = 9.5;
const VALUE: f32 = 15.0;

fn box_wide() -> f32 {
    let n = FIGURES_IN_A_ROW as f32;
    (INNER - 8.0 * (n - 1.0)) / n
}

/// What is drawn: `y` counts from the top of the page.
struct Sheet {
    fonts: [Font; 2],
    used: [BTreeMap<u16, char>; 2],
    out: String,
}

impl Sheet {
    fn color(&mut self, (r, g, b): (u8, u8, u8)) {
        let c = |v: u8| f32::from(v) / 255.0;
        let _ = writeln!(self.out, "{:.3} {:.3} {:.3} rg", c(r), c(g), c(b));
    }
    fn block(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: (u8, u8, u8)) {
        self.color(rgb);
        let _ = writeln!(self.out, "{x:.2} {:.2} {w:.2} {h:.2} re f", HIGH - y - h);
    }
    /// A box with a thin line around it.
    fn frame(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let (r, g, b) = LINE;
        let c = |v: u8| f32::from(v) / 255.0;
        let _ = writeln!(
            self.out,
            "{:.3} {:.3} {:.3} RG 0.7 w {x:.2} {:.2} {w:.2} {h:.2} re S",
            c(r),
            c(g),
            c(b),
            HIGH - y - h
        );
    }
    /// `y`: the line the letters stand on.
    fn text(&mut self, x: f32, y: f32, size: f32, bold: bool, tone: Tone, text: &str) {
        let f = usize::from(bold);
        self.color(tone.rgb());
        let _ = write!(self.out, "BT /F{f} {size} Tf {x:.2} {:.2} Td <", HIGH - y);
        for c in text.chars() {
            let g = self.fonts[f].glyph(c);
            self.used[f].entry(g).or_insert(c);
            let _ = write!(self.out, "{g:04X}");
        }
        self.out.push_str("> Tj ET\n");
    }
}

/// Draw the page; returns how far down it goes.
fn draw(s: &mut Sheet, p: &Page) -> f32 {
    use Tone::{Muted, Plain};
    let mut y = EDGE + 9.0;
    s.text(EDGE, y, 9.0, false, Muted, &p.kind);
    y += 22.0;
    s.text(EDGE, y, TITLE, true, Plain, &p.title);
    y += 16.0;
    s.text(EDGE, y, 9.0, false, Muted, &p.line);
    y += 11.0;

    let lines = s.fonts[0].wrap(&p.why, WHY, INNER - 24.0, 3);
    let high = 28.0 + 13.0 * lines.len() as f32;
    s.block(EDGE, y, INNER, high, p.tone.soft());
    s.block(EDGE, y, 3.0, high, p.tone.rgb());
    s.text(EDGE + 14.0, y + 18.0, 13.0, true, p.tone, &p.verdict);
    for (i, l) in lines.iter().enumerate() {
        s.text(
            EDGE + 14.0,
            y + 33.0 + 13.0 * i as f32,
            WHY,
            false,
            Plain,
            l,
        );
    }
    y += high + 10.0;

    let wide = box_wide();
    for row in p.figures.chunks(FIGURES_IN_A_ROW) {
        for (i, f) in row.iter().enumerate() {
            let x = EDGE + (wide + 8.0) * i as f32;
            s.frame(x, y, wide, 40.0);
            s.text(x + 8.0, y + 19.0, VALUE, true, f.tone, &f.value);
            let after = x + 14.0 + s.fonts[1].width(&f.value, VALUE);
            s.text(after, y + 19.0, 8.0, false, f.tone, &f.note);
            s.text(x + 8.0, y + 32.0, 8.0, false, Muted, &f.label);
        }
        y += 46.0;
    }

    for t in &p.sections {
        y += 24.0;
        s.text(EDGE, y, 11.0, true, Plain, &t.title);
        let at: Vec<f32> = columns(t)
            .iter()
            .scan(EDGE, |x, w| {
                let here = *x;
                *x += w;
                Some(here)
            })
            .collect();
        if !t.rows.is_empty() {
            y += 14.0;
            for (h, x) in t.heads.iter().zip(&at) {
                s.text(x + PAD, y, 8.0, false, Muted, h);
            }
            y += 4.5;
            s.block(EDGE, y, INNER, 0.8, LINE);
        }
        for r in &t.rows {
            for (c, x) in r.iter().zip(&at) {
                s.text(x + PAD, y + 10.6, CELL, false, c.tone, &c.text);
            }
            y += ROW;
            s.block(EDGE, y, INNER, 0.4, LINE);
        }
        if !t.note.is_empty() {
            y += 12.0;
            s.text(EDGE + PAD, y, 8.0, false, Muted, &t.note);
        }
    }
    y
}

fn squeeze(data: &[u8]) -> Result<Vec<u8>> {
    let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
    z.write_all(data)?;
    Ok(z.finish()?)
}

/// A text of the document information, as UTF-16.
fn hex16(text: &str) -> String {
    let units = text.encode_utf16().map(|u| format!("{u:04X}"));
    format!("<FEFF{}>", units.collect::<String>())
}

/// The numbered parts of the file.
#[derive(Default)]
struct Parts(Vec<Vec<u8>>);

impl Parts {
    fn add(&mut self, body: String) -> usize {
        self.0.push(body.into_bytes());
        self.0.len()
    }
    fn stream(&mut self, more: &str, data: &[u8]) -> Result<usize> {
        let z = squeeze(data)?;
        let body = format!(
            "<< /Length {} /Filter /FlateDecode {more}>>\nstream\n",
            z.len()
        );
        let mut body = body.into_bytes();
        body.extend(z);
        body.extend(b"\nendstream");
        self.0.push(body);
        Ok(self.0.len())
    }
    /// A font with the letters that were used, and which letters they are (to search and copy).
    fn font(&mut self, f: &Font, used: &BTreeMap<u16, char>) -> Result<usize> {
        let unit = 1000.0 / f32::from(f.face.units_per_em());
        let at = |v: i16| (f32::from(v) * unit).round() as i32;
        let b = f.face.global_bounding_box();
        let file = self.stream(&format!("/Length1 {} ", f.file.len()), f.file)?;
        let about = self.add(format!(
            "<< /Type /FontDescriptor /FontName /{} /Flags 32 /FontBBox [{} {} {} {}] /ItalicAngle 0 /Ascent {} /Descent {} /CapHeight {} /StemV {} /FontFile2 {file} 0 R >>",
            f.name, at(b.x_min), at(b.y_min), at(b.x_max), at(b.y_max),
            at(f.face.ascender()), at(f.face.descender()),
            at(f.face.capital_height().unwrap_or(714)),
            if f.name.ends_with("Bold") { 140 } else { 80 },
        ));
        let widths = used.keys().map(|g| format!("{g} [{:.0}]", f.advance(*g)));
        let widths: Vec<String> = widths.collect();
        let glyphs = self.add(format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor {about} 0 R /DW 500 /W [{}] /CIDToGIDMap /Identity >>",
            f.name, widths.join(" ")
        ));
        let mut map = String::from("/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n");
        let pairs: Vec<(&u16, &char)> = used.iter().collect();
        for some in pairs.chunks(100) {
            let _ = writeln!(map, "{} beginbfchar", some.len());
            for (g, c) in some {
                let units: String = c
                    .encode_utf16(&mut [0; 2])
                    .iter()
                    .map(|u| format!("{u:04X}"))
                    .collect();
                let _ = writeln!(map, "<{g:04X}> <{units}>");
            }
            map.push_str("endbfchar\n");
        }
        map.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        let map = self.stream("", map.as_bytes())?;
        Ok(self.add(format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /{} /Encoding /Identity-H /DescendantFonts [{glyphs} 0 R] /ToUnicode {map} 0 R >>",
            f.name
        )))
    }
}

/// The file, and how far down its page goes (for the tests).
pub(super) fn made(p: &Page) -> Result<(Vec<u8>, f32)> {
    let p = fitted(p)?;
    let mut s = Sheet {
        fonts: [Font::regular()?, Font::bold()?],
        used: Default::default(),
        out: String::new(),
    };
    let down = draw(&mut s, &p);
    s.text(EDGE, HIGH - 26.0, 7.5, false, Tone::Muted, &p.foot);
    let mut parts = Parts::default();
    let content = parts.stream("", s.out.as_bytes())?;
    let thin = parts.font(&s.fonts[0], &s.used[0])?;
    let bold = parts.font(&s.fonts[1], &s.used[1])?;
    let pages = parts.0.len() + 2;
    let page = parts.add(format!(
        "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 {WIDE} {HIGH}] /Contents {content} 0 R /Resources << /Font << /F0 {thin} 0 R /F1 {bold} 0 R >> >> >>"
    ));
    parts.add(format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    let lang = match p.lang {
        crate::signoff::Lang::Tr => "tr-TR",
        crate::signoff::Lang::En => "en-US",
    };
    let root = parts.add(format!("<< /Type /Catalog /Pages {pages} 0 R /Lang ({lang}) /ViewerPreferences << /DisplayDocTitle true >> >>"));
    let info = parts.add(format!(
        "<< /Title {} /Creator (Jira Test Assistant) /Producer (Jira Test Assistant) >>",
        hex16(&format!("{} – {}", p.title, p.kind))
    ));

    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut starts = vec![];
    for (i, body) in parts.0.iter().enumerate() {
        starts.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let table = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", starts.len() + 1).bytes());
    for s in &starts {
        out.extend(format!("{s:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root {root} 0 R /Info {info} 0 R >>\nstartxref\n{table}\n%%EOF\n",
            starts.len() + 1
        )
        .bytes(),
    );
    Ok((out, down))
}

pub(super) fn write(p: &Page) -> Result<Vec<u8>> {
    Ok(made(p)?.0)
}

/// So far down the text may go.
#[cfg(test)]
pub(super) const DOWN: f32 = HIGH - 40.0;
