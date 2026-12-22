//! The pages of a PDF: words, ruled lines and drawings at their places, and a page as a picture.
//! Everything is measured in points from the top left corner of the page as it is seen.
use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image,
    ImageDrawProps, InterpreterCache, InterpreterSettings, Paint, SoftMask,
};
use hayro::hayro_syntax::object::{Dict, Name};
use hayro::hayro_syntax::page::Page as PdfPage;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use hayro_font::{CharCode, FontCache, FontGlyph};
use serde::{Deserialize, Serialize};

/// Which way a text runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    #[default]
    No,
    /// From the bottom to the top
    Up,
    /// From the top to the bottom
    Down,
    Over,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Bounds {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Bounds {
    pub fn of(r: Rect) -> Self {
        Self {
            x0: r.x0 as f32,
            y0: r.y0 as f32,
            x1: r.x1 as f32,
            y1: r.y1 as f32,
        }
    }
    pub fn wide(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn high(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn mid(&self) -> (f32, f32) {
        ((self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0)
    }
    pub fn has(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
    pub fn with(&self, o: &Self) -> Self {
        Self {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }
    /// Nearer than `d` in both directions.
    pub fn near(&self, o: &Self, d: f32) -> bool {
        self.x0 < o.x1 + d && o.x0 < self.x1 + d && self.y0 < o.y1 + d && o.y0 < self.y1 + d
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Word {
    pub at: Bounds,
    /// Where its letters stand: a height, or for a turned text a place from the left
    pub base: f32,
    pub size: f32,
    pub text: String,
    pub bold: bool,
    pub turn: Turn,
    /// Nothing between it and the word before
    pub glued: bool,
}

impl Word {
    /// A text that is one word, at a height.
    pub fn plain(t: &str, base: f32) -> Word {
        Word {
            at: Bounds {
                x0: 72.0,
                y0: base - 9.0,
                x1: 500.0,
                y1: base + 2.0,
            },
            base,
            size: 10.0,
            text: t.to_string(),
            bold: false,
            turn: Turn::No,
            glued: false,
        }
    }
}

/// A ruled line: `at` its height (or place from the left), from `a` to `b`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rule {
    pub at: f32,
    pub a: f32,
    pub b: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawn {
    Picture,
    Shape,
    /// A plain box with a colour: the ground of a cell, or part of a drawing
    Box,
}

#[derive(Debug, Default)]
pub struct Page {
    pub wide: f32,
    pub high: f32,
    pub words: Vec<Word>,
    pub across: Vec<Rule>,
    pub down: Vec<Rule>,
    pub drawn: Vec<(Drawn, Bounds)>,
    /// Letters whose meaning the file does not say
    pub unknown: usize,
    pub letters: usize,
}

/// Drawings with more parts than this are a map or a photo in vectors.
const MOST_DRAWN: usize = 20_000;

struct Reader {
    page: Page,
    clips: Vec<Rect>,
    seen: HashSet<(char, i32, i32)>,
    /// Where the last letter ended, along its line, and whether a space followed
    last: Option<(f32, bool)>,
    /// The fonts of the page that are bold
    bold: HashSet<u128>,
}

fn turned(v: (f64, f64)) -> Turn {
    match (v.0.abs() >= v.1.abs(), v.0 >= 0.0, v.1 >= 0.0) {
        (true, true, _) => Turn::No,
        (true, false, _) => Turn::Over,
        (false, _, true) => Turn::Down,
        (false, _, false) => Turn::Up,
    }
}

/// The letters as they are written: no ligatures, no signs of the symbol fonts.
fn plain(c: char, out: &mut String) {
    match c {
        '\u{fb00}' => out.push_str("ff"),
        '\u{fb01}' => out.push_str("fi"),
        '\u{fb02}' => out.push_str("fl"),
        '\u{fb03}' => out.push_str("ffi"),
        '\u{fb04}' => out.push_str("ffl"),
        '\u{f000}'..='\u{f0ff}' => out.push('•'),
        '\u{ad}' | '\u{2010}' | '\u{2011}' => out.push('-'),
        '\u{a0}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{3000}' => out.push(' '),
        '\u{200b}'..='\u{200f}' | '\u{feff}' | '\0' => {}
        c if c.is_control() => out.push(' '),
        c => out.push(c),
    }
}

impl Reader {
    fn new(wide: f32, high: f32) -> Self {
        Self {
            page: Page {
                wide,
                high,
                ..Default::default()
            },
            clips: vec![Rect::new(0.0, 0.0, wide as f64, high as f64)],
            seen: HashSet::new(),
            last: None,
            bold: HashSet::new(),
        }
    }

    fn seen_part(&self, r: Rect) -> Option<Rect> {
        let r = self.clips.last().expect("the page").intersect(r);
        // a line has no height, but it is there
        (r.width() > 0.0 || r.height() > 0.0).then_some(r)
    }

    fn rule(&mut self, a: Point, b: Point) -> bool {
        let r = Rect::from_points(a, b);
        let Some(r) = self.seen_part(r) else {
            return true;
        };
        let (w, h) = (r.width() as f32, r.height() as f32);
        if h < 1.5 && w > 3.0 {
            self.page.across.push(Rule {
                at: r.center().y as f32,
                a: r.x0 as f32,
                b: r.x1 as f32,
            });
        } else if w < 1.5 && h > 3.0 {
            self.page.down.push(Rule {
                at: r.center().x as f32,
                a: r.y0 as f32,
                b: r.y1 as f32,
            });
        } else {
            return w < 1.5 && h < 1.5;
        }
        true
    }

    fn drawing(&mut self, what: Drawn, r: Rect) {
        let Some(r) = self.seen_part(r) else { return };
        if r.width() < 1.0 || r.height() < 1.0 || self.page.drawn.len() >= MOST_DRAWN {
            return;
        }
        self.page.drawn.push((what, Bounds::of(r)));
    }

    fn path(&mut self, path: &BezPath, m: Affine, stroked: bool, filled: bool) {
        let path = m * path.clone();
        let points = path.elements();
        let straight = !points
            .iter()
            .any(|e| matches!(e, PathEl::CurveTo(..) | PathEl::QuadTo(..)));
        let whole = path.bounding_box();
        if !straight {
            return self.drawing(Drawn::Shape, whole);
        }
        if filled {
            // a line drawn as a narrow box, or the ground of a cell
            let boxes = path.elements().split(|e| matches!(e, PathEl::ClosePath));
            for b in boxes.filter(|b| b.len() > 2) {
                let corners: Vec<Point> = b.iter().filter_map(PathEl::end_point).collect();
                let r = corners
                    .iter()
                    .fold(Rect::from_points(corners[0], corners[0]), |r, p| {
                        r.union_pt(*p)
                    });
                let level = corners
                    .windows(2)
                    .all(|w| (w[0].x - w[1].x).abs() < 0.5 || (w[0].y - w[1].y).abs() < 0.5);
                if !level {
                    self.drawing(Drawn::Shape, r);
                } else if r.width() < 3.0 || r.height() < 3.0 {
                    let c = r.center();
                    match r.width() < r.height() {
                        true => self.rule(Point::new(c.x, r.y0), Point::new(c.x, r.y1)),
                        false => self.rule(Point::new(r.x0, c.y), Point::new(r.x1, c.y)),
                    };
                } else {
                    self.drawing(Drawn::Box, r);
                }
            }
        }
        if stroked {
            let (mut from, mut first) = (Point::ZERO, Point::ZERO);
            let mut slanted = false;
            for e in path.elements() {
                match *e {
                    PathEl::MoveTo(p) => (from, first) = (p, p),
                    PathEl::LineTo(p) => {
                        slanted |= !self.rule(from, p);
                        from = p;
                    }
                    PathEl::ClosePath => {
                        slanted |= !self.rule(from, first);
                        from = first;
                    }
                    _ => {}
                }
            }
            if slanted {
                self.drawing(Drawn::Shape, whole);
            }
        }
    }

    fn letter(&mut self, glyph: &Glyph, m: Affine, bold: bool) {
        let wide = match glyph {
            Glyph::Outline(g) => g.advance_width(),
            Glyph::Type3(g) => g.advance_width(),
        };
        let text = match glyph.as_unicode() {
            Some(hayro::hayro_interpret::hayro_cmap::BfString::Char(c)) => c.to_string(),
            Some(hayro::hayro_interpret::hayro_cmap::BfString::String(s)) => s,
            None => "\u{fffd}".to_string(),
        };
        let mut t = String::new();
        text.chars().for_each(|c| plain(c, &mut t));
        let o = m * Point::ZERO;
        let c = m.as_coeffs();
        let along = (c[0], c[1]);
        let size = (c[2].hypot(c[3]) * 1000.0) as f32;
        let wide = wide.unwrap_or(500.0) * along.0.hypot(along.1) as f32;
        if t.is_empty() || !(0.5..500.0).contains(&size) {
            return;
        }
        let turn = turned(along);
        // along its line, and the height of the line
        let (x, base) = match turn {
            Turn::No => (o.x as f32, o.y as f32),
            Turn::Over => (-o.x as f32, o.y as f32),
            Turn::Down => (o.y as f32, o.x as f32),
            Turn::Up => (-o.y as f32, o.x as f32),
        };
        if t.trim().is_empty() {
            self.last = self.last.map(|l| (l.0, true));
            return;
        }
        if !self
            .clips
            .last()
            .is_some_and(|r| r.inflate(2.0, 2.0).contains(o))
        {
            return;
        }
        self.page.letters += 1;
        if t.contains('\u{fffd}') {
            self.page.unknown += 1;
        }
        // bold that is made by drawing a letter twice
        let c = t.chars().next().expect("a letter");
        let (gx, gy) = ((o.x * 1.5).round() as i32, (o.y * 1.5).round() as i32);
        let twice = (-1..=1).any(|a| (-1..=1).any(|b| self.seen.contains(&(c, gx + a, gy + b))));
        self.seen.insert((c, gx, gy));
        if twice {
            self.last = Some((x + wide, false));
            return;
        }
        let (up, below) = (0.75 * size, 0.22 * size);
        let (ox, oy) = (o.x as f32, o.y as f32);
        let at = match turn {
            Turn::No => (ox, oy - up, ox + wide, oy + below),
            Turn::Over => (ox - wide, oy - below, ox, oy + up),
            Turn::Down => (ox - below, oy, ox + up, oy + wide),
            Turn::Up => (ox - up, oy - wide, ox + below, oy),
        };
        let at = Bounds {
            x0: at.0,
            y0: at.1,
            x1: at.2,
            y1: at.3,
        };
        let same = |w: &Word| w.turn == turn && (w.base - base).abs() < 0.3 * size.max(w.size);
        let (mut goes_on, mut glued) = (false, false);
        if let (Some(w), Some((end, space))) = (self.page.words.last(), self.last) {
            if same(w) {
                let gap = x - end;
                glued = !space && gap < 0.18 * size && gap > -0.6 * size;
                // small letters above or below the line are words of their own
                goes_on = glued && (w.size / size).clamp(0.0, 9.0) > 0.7 && size / w.size > 0.7;
            }
        }
        match self.page.words.last_mut() {
            Some(w) if goes_on => {
                w.text.push_str(&t);
                w.at = w.at.with(&at);
                w.bold &= bold;
            }
            _ => self.page.words.push(Word {
                at,
                base,
                size,
                text: t,
                bold,
                turn,
                glued,
            }),
        }
        self.last = Some((x + wide, false));
    }
}

/// The bold fonts of a page. A letter only says which font program it comes from, so the programs
/// of the fonts that are called bold are looked up.
fn bold_fonts<'a>(
    page: &PdfPage<'a>,
    fonts: &FontCache<'a>,
    settings: &InterpreterSettings,
) -> HashSet<u128> {
    let mut out = HashSet::new();
    let all = &page.resources().fonts;
    for name in all.keys() {
        let Some(font) = all.get::<Dict>(name.as_ref()) else {
            continue;
        };
        let inner = font.get::<hayro::hayro_syntax::object::Array>(b"DescendantFonts".as_ref());
        let inner = inner.and_then(|a| a.iter::<Dict>().next());
        let about = inner.as_ref().unwrap_or(&font);
        let called = about.get::<Name>(b"BaseFont".as_ref());
        let called = called.map(|n| String::from_utf8_lossy(&n).to_lowercase());
        let more = about.get::<Dict>(b"FontDescriptor".as_ref());
        let weight = more
            .as_ref()
            .and_then(|d| d.get::<u32>(b"FontWeight".as_ref()));
        let is_bold = weight.is_some_and(|w| w >= 600)
            || called.is_some_and(|n| ["bold", "black", "heavy"].iter().any(|b| n.contains(b)));
        if !is_bold {
            continue;
        }
        let font = fonts.font(&font, &settings.font_resolver, &settings.cmap_resolver);
        let code = CharCode { value: 32, len: 1 };
        if let Some(FontGlyph::Outline(g)) = font.map(|f| f.glyph(f.map_code(code), code)) {
            out.insert(g.identifier().font_key());
        }
    }
    out
}

/// White on white paper is not seen.
fn is_white(p: &Paint) -> bool {
    match p {
        Paint::Color(c) => {
            let c = c.to_rgba().to_rgba8();
            c[3] < 10 || c[..3].iter().all(|v| *v > 250)
        }
        _ => false,
    }
}

impl<'a> Device<'a> for Reader {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        if path.elements().is_empty() || is_white(&props.paint) {
            return;
        }
        let (stroked, filled) = match mode {
            DrawMode::Fill(_) => (false, true),
            DrawMode::Stroke(_) => (true, false),
            DrawMode::FillAndStroke(..) => (true, true),
            DrawMode::Invisible => return,
        };
        self.path(path, props.transform, stroked, filled);
    }

    fn push_clip_path(&mut self, clip: &ClipPath) {
        let now = *self.clips.last().expect("the page");
        self.clips.push(now.intersect(clip.path.bounding_box()));
    }

    fn pop_clip(&mut self) {
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }

    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        let Some(first) = run.glyphs().first() else {
            return;
        };
        let bold = match &**first {
            Glyph::Outline(g) => self.bold.contains(&g.identifier().font_key()),
            Glyph::Type3(_) => false,
        };
        for g in run.glyphs() {
            self.letter(g, props.transform * g.transform(), bold);
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let whole = Rect::new(0.0, 0.0, image.width() as f64, image.height() as f64);
        let r = props.transform.transform_rect_bbox(whole);
        self.drawing(Drawn::Picture, r);
    }
}

pub struct File {
    pdf: Pdf,
}

impl File {
    pub fn open(bytes: Arc<Vec<u8>>) -> Result<Self> {
        #[derive(Clone)]
        struct Shared(Arc<Vec<u8>>);
        impl AsRef<[u8]> for Shared {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }
        let data = Arc::new(Shared(bytes));
        let pdf = catch_unwind(AssertUnwindSafe(|| Pdf::new(data)))
            .map_err(|_| anyhow!("this PDF could not be read"))?;
        match pdf {
            Ok(pdf) if pdf.pages().is_empty() => bail!("this PDF has no pages"),
            Ok(pdf) => Ok(Self { pdf }),
            Err(hayro::hayro_syntax::LoadPdfError::Decryption(_)) => {
                bail!("this PDF is protected with a password: save it without one first")
            }
            Err(_) => bail!("this file is not a readable PDF"),
        }
    }

    pub fn pages(&self) -> usize {
        self.pdf.pages().len()
    }

    /// Read pages `from..to` (from 0). A page that cannot be read is empty. `on`: called after
    /// each page; false stops.
    pub fn read(&self, from: usize, to: usize, mut on: impl FnMut() -> bool) -> Vec<Page> {
        let mut cache = InterpreterCache::new();
        let fonts = FontCache::new();
        let mut out = vec![];
        for i in from..to.min(self.pages()) {
            let page = &self.pdf.pages()[i];
            let (w, h) = page.render_dimensions();
            let read = catch_unwind(AssertUnwindSafe(|| {
                let mut r = Reader::new(w, h);
                let m = page.initial_transform(true).to_kurbo();
                let whole = Rect::new(0.0, 0.0, w as f64, h as f64);
                let settings = InterpreterSettings::default();
                r.bold = bold_fonts(page, &fonts, &settings);
                let mut c = Context::new(m, whole, &cache, page.xref(), settings);
                interpret_page(page, &mut c, &mut r);
                r.page
            }));
            out.push(read.unwrap_or_else(|_| {
                cache = InterpreterCache::new();
                Page {
                    wide: w,
                    high: h,
                    ..Default::default()
                }
            }));
            if !on() {
                break;
            }
        }
        out
    }

    /// A page (from 0), or a part of it, as a PNG picture. `scale`: pixels per point.
    pub fn picture(&self, page: usize, part: Option<Bounds>, scale: f32) -> Result<Vec<u8>> {
        use hayro::vello_cpu::color::palette::css::WHITE;
        let Some(p) = self.pdf.pages().get(page) else {
            bail!("this document has no page {}", page + 1);
        };
        let (w, h) = p.render_dimensions();
        let all = Bounds {
            x0: 0.0,
            y0: 0.0,
            x1: w,
            y1: h,
        };
        let b = part.unwrap_or(all);
        let b = Bounds {
            x0: b.x0.clamp(0.0, w),
            y0: b.y0.clamp(0.0, h),
            x1: b.x1.clamp(0.0, w),
            y1: b.y1.clamp(0.0, h),
        };
        if b.wide() < 1.0 || b.high() < 1.0 {
            bail!("nothing to show there");
        }
        // no picture larger than about 4000 pixels, however large the page is
        let scale = scale.min(4000.0 / b.wide().max(b.high())).max(0.05);
        let px = |v: f32| ((v * scale).ceil() as u16).max(1);
        catch_unwind(AssertUnwindSafe(|| {
            use hayro::vello_cpu;
            let cache = hayro::RenderCache::new();
            let mut ctx = vello_cpu::RenderContext::new(px(b.wide()), px(b.high()));
            let m = Affine::scale(scale as f64)
                * Affine::translate((-b.x0 as f64, -b.y0 as f64))
                * p.initial_transform(true).to_kurbo();
            let (inter, set) = (InterpreterSettings::default(), Default::default());
            hayro::render_into(p, &cache, &inter, &set, &mut ctx, m);
            ctx.flush();
            let mut out = vello_cpu::Pixmap::new(ctx.width(), ctx.height());
            ctx.render_with(
                &mut out,
                &mut vello_cpu::Resources::default(),
                vello_cpu::RasterizerSettings {
                    target_init: vello_cpu::TargetInit::Clear(WHITE),
                    ..Default::default()
                },
            );
            out.into_png().map_err(|e| anyhow!("{e:?}"))
        }))
        .map_err(|_| anyhow!("page {} could not be drawn", page + 1))?
    }
}

/// Read all pages, several at a time. `on`: called with the pages read so far; false stops.
pub fn read(bytes: Arc<Vec<u8>>, on: impl Fn(usize) -> bool + Sync) -> Result<Vec<Page>> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let pages = File::open(bytes.clone())?.pages();
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
    let threads = threads.min(pages.div_ceil(20)).max(1);
    let each = pages.div_ceil(threads);
    let (done, stop) = (AtomicUsize::new(0), AtomicBool::new(false));
    let parts: Vec<Result<Vec<Page>>> = std::thread::scope(|s| {
        let all: Vec<_> = (0..threads)
            .map(|t| {
                let (bytes, done, stop, on) = (bytes.clone(), &done, &stop, &on);
                s.spawn(move || {
                    let file = File::open(bytes)?;
                    Ok(file.read(t * each, (t + 1) * each, || {
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if !on(n) {
                            stop.store(true, Ordering::Relaxed);
                        }
                        !stop.load(Ordering::Relaxed)
                    }))
                })
            })
            .collect();
        all.into_iter()
            .map(|t| {
                t.join()
                    .unwrap_or_else(|_| bail!("this PDF could not be read"))
            })
            .collect()
    });
    let mut out = Vec::with_capacity(pages);
    for p in parts {
        out.extend(p?);
    }
    Ok(out)
}
