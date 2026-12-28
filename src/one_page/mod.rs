//! The status on one A4 page, for managers: is it ready and why, the key figures, what blocks and
//! who has it, the next releases, and what changed. As Word ([`docx`]) and PDF ([`pdf`]), of a
//! release or of the Portfolio. It says nothing the pages of the app do not say; it is made on
//! this computer and sent nowhere.
use anyhow::Result;

use crate::dates::Day;
use crate::signoff::Lang;

mod content;
mod docx;
mod pdf;

pub use content::{of_portfolio, of_release, Portfolio};

/// How a value is coloured: as in the app only results of tests and problems are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Plain,
    Good,
    Warn,
    Bad,
    Muted,
}

impl Tone {
    /// Red, green, blue.
    fn rgb(self) -> (u8, u8, u8) {
        match self {
            Tone::Plain => (23, 43, 77),
            Tone::Good => (31, 111, 67),
            Tone::Warn => (151, 86, 0),
            Tone::Bad => (174, 42, 25),
            Tone::Muted => (94, 108, 132),
        }
    }
    /// The colour behind the first line.
    fn soft(self) -> (u8, u8, u8) {
        match self {
            Tone::Good => (227, 244, 234),
            Tone::Warn => (255, 243, 224),
            Tone::Bad => (255, 235, 232),
            Tone::Plain | Tone::Muted => (241, 243, 246),
        }
    }
}

/// A figure: "4 of 5", "Tests run", "1 failed".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Figure {
    pub value: String,
    pub label: String,
    pub note: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    pub text: String,
    pub tone: Tone,
}

impl Cell {
    fn new(text: impl Into<String>) -> Self {
        Self::toned(text, Tone::Plain)
    }
    fn toned(text: impl Into<String>, tone: Tone) -> Self {
        let text = text.into();
        Cell {
            text: text.split_whitespace().collect::<Vec<_>>().join(" "),
            tone,
        }
    }
}

/// A table with a title; `widths` are shares of the page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub title: String,
    pub heads: Vec<String>,
    pub widths: Vec<u32>,
    pub rows: Vec<Vec<Cell>>,
    /// Said below the rows: "and 3 more", or in place of them
    pub note: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub lang: Lang,
    /// What it is: "Release status"
    pub kind: String,
    pub title: String,
    /// Its date, and the day of the figures
    pub line: String,
    pub tone: Tone,
    pub verdict: String,
    pub why: String,
    pub figures: Vec<Figure>,
    pub sections: Vec<Section>,
    pub foot: String,
}

/// So many figures and rows fit one page, whatever they say: a row is one line.
pub const MOST_FIGURES: usize = 8;
const FIGURES_IN_A_ROW: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Word,
    Pdf,
}

impl Format {
    pub fn of(name: &str) -> Option<Self> {
        match name {
            "docx" => Some(Format::Word),
            "pdf" => Some(Format::Pdf),
            _ => None,
        }
    }
    pub fn mime(self) -> &'static str {
        match self {
            Format::Word => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            Format::Pdf => "application/pdf",
        }
    }
    pub fn ending(self) -> &'static str {
        match self {
            Format::Word => "docx",
            Format::Pdf => "pdf",
        }
    }
}

/// The file.
pub fn file(p: &Page, f: Format) -> Result<Vec<u8>> {
    match f {
        Format::Word => docx::write(p),
        Format::Pdf => pdf::write(p),
    }
}

/// A day in words: "31 December 2026", "31 Aralık 2026".
fn day_words(lang: Lang, d: Day) -> String {
    const EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const TR: [&str; 12] = [
        "Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran", "Temmuz", "Ağustos", "Eylül", "Ekim",
        "Kasım", "Aralık",
    ];
    let m = usize::from(d.month().unsigned_abs()).clamp(1, 12) - 1;
    let name = if lang == Lang::Tr { TR[m] } else { EN[m] };
    format!("{} {name} {}", d.day(), d.year())
}

/// A text of at most `most` characters, cut at the end.
fn cut(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_string();
    }
    let short: String = text.chars().take(most.saturating_sub(1)).collect();
    format!("{}…", short.trim_end())
}

#[cfg(test)]
mod tests;
