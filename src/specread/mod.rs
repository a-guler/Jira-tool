//! Reading a specification: the file becomes blocks (headings, paragraphs, list items, table
//! rows), and the blocks become requirements. No AI is used. What is not taken over is listed with
//! the reason, so nothing is lost without the user seeing it.
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde::Serialize;

use crate::analyzer::clip;

mod named_xls;
mod pdf;
mod table;
mod word;

mod outline;
pub use outline::{margins, outline};

pub use table::table_blocks;

/// A piece of a document.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading(String),
    Para(String),
    /// An item of a list, without its mark
    Item(String),
    /// A row of a table that is a requirement
    Row {
        id: Option<String>,
        section: Option<String>,
        text: String,
    },
    /// Read, but not a requirement
    Left(String, Why),
    /// A heading with its level, 0 = the title of the document. Only from [`outline`]
    Level(u8, String),
    /// A whole table. Only from [`outline`]
    Table {
        rows: Vec<Vec<String>>,
        /// Whether its first row names the columns (None: the file does not say)
        head: Option<bool>,
    },
}

/// Why a piece of a document is not a requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// No word that asks for something (shall, must, -malıdır …)
    NoWord,
    /// An introduction, a note, a rationale
    Note,
    /// The table says that it is information
    Info,
    /// The table says that it is deleted
    Deleted,
    /// In a table without requirements: a cover, a list of revisions, abbreviations
    OtherTable,
    /// The same text again
    Repeated,
    /// Too short to say something
    Short,
    /// The header or footer of the pages
    PageEdge,
    /// The table of contents
    Contents,
    /// A sheet that could not be read
    Unread,
}

/// Where the id of a requirement comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Named {
    /// The document gives it an id: REQ-012
    Id,
    /// It has the number of its place: 3.2.1
    Number,
    /// It has none: numbered here
    No,
}

/// A requirement found in a document.
#[derive(Debug, Clone, PartialEq)]
pub struct Req {
    pub id: String,
    pub named: Named,
    pub section: String,
    pub text: String,
}

/// What is not a requirement, and why.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Left {
    pub section: String,
    pub text: String,
    pub why: Why,
}

#[derive(Debug, Default)]
pub struct Reading {
    pub reqs: Vec<Req>,
    pub left: Vec<Left>,
}

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("a valid pattern"));
    };
}
use pattern;

// The words that ask for something, in English and Turkish. The short Turkish forms ("yapılacak",
// "olmalı") count at the end of a sentence only: inside one they describe something else.
pattern!(
    ASKS,
    r"(?ix)
    \b( shall | must | should | will | cannot | can\ not | may\ not | needs?\ to | has\ to | have\ to
      | (is|are)\ (required\ to|to\ be|able\ to) | (is|are)\ required )\b
    | \wm[ae]l[ıi]d[ıi]r(lar|ler)?\b
    | \wm[ae]l[ıi](lar|ler)?\s*([.;:!,]|$)
    | \w(acakt[ıi]r|ecekt[ıi]r)(lar|ler)?\b
    | \w(acak|ecek)(lar|ler)?\s*([.;:!]|$)
    | \b( zorunludur | zorunda(d[ıi]r(lar)?)? | mecburdur | mecburidir | gerekir | gereklidir | gerekmektedir
      | gerekli\s*([.;:!]|$) | şartt[ıi]r | yükümlüdür(ler)? | istenmektedir | beklenmektedir )"
);
// "Max. 60 dB", "< 5 s": a limit without a verb
pattern!(
    LIMIT,
    r"(?i)^(max|min|maks|azami|asgari|en az|en fazla|en çok)\b|^[<>≤≥±]|\d\s*(%|°\s?c?|[a-zµΩ]{1,4})$"
);
pattern!(
    NOTE,
    r"(?i)^(this (document|section|chapter|specification|paragraph|table|annex|appendix)\b|the purpose of (this|the) (document|section)|see |refer to |for more|bkz\b|bu (doküman|döküman|belge|bölüm|şartname|tablo|ek)\b|(note|notes|not|rationale|gerekçe|comment|remark|example|örnek|verification|verification method|doğrulama|doğrulama yöntemi|source|kaynak|açıklama|bilgi)\s*\d*\s*[:–-])"
);

// REQ-012, SRS_AUTH_0012, SRS-4.2, SYS.REQ.7, [UR-3]
pattern!(
    ID_JOINED,
    r"^[\[({<]?\s*(\p{Lu}[\p{Lu}\d]*(?:[-_./][\p{Lu}\d]+)*[-_.]\d+(?:[.\-_/]\d+)*[a-zA-Z]?)\b"
);
// Req-12, SwRS-4, gereksinim_7: small letters only in names that say what they are
pattern!(
    ID_SMALL,
    r"^[\[({<]?\s*((?i:req|rq|requirement|gereksinim|gerek|ister|i\u{307}ster|srs|sss|irs|hlr|llr|frs|brs|urs|nfr)(?:[-_./][\p{L}\d]+)*[-_.]\d+(?:[.\-_/]\d+)*[a-zA-Z]?|\p{Lu}\p{Ll}?\p{L}*\p{Lu}\p{L}*(?:[-_./][\p{L}\d]+)*[-_]\d+(?:[.\-_/]\d+)*)\b"
);
// REQ 12, Gereksinim No: 4
pattern!(
    ID_SPACED,
    r"^[\[({<]?\s*((?i:req|requirement|rq|fr|nfr|ur|sr|srs|sss|hlr|llr|gereksinim|ister|i\u{307}ster|madde)\.?\s*(?i:no|id|nr)?[.:]?\s*\d+(?:[.\-]\d+)*)\b"
);
// FR1: …, R12) …
pattern!(
    ID_DIGITS,
    r"^(?:[\[(]\s*(\p{Lu}{1,5}\d{1,5}(?:\.\d+)*)\s*[\])]|(\p{Lu}{1,5}\d{1,5}(?:\.\d+)*)\s*[:)–]|((?:FR|NFR|UR|SR|BR|REQ|R|GR|US|UC)\d{1,5}(?:\.\d+)*)(?:\s|$))"
);
// what looks like an id but is the name of a standard, a figure or a thing
pattern!(
    NOT_ID,
    r"(?i)^[\[({<]?\s*(ISO|IEC|IEEE|EN|TS|DIN|MIL|RFC|ASTM|NIST|STANAG|AQAP|ANSI|ETSI|ITU|DO|ED|ARP|SAE|FIG|FIGURE|TABLE|TAB|TABLO|ŞEKİL|ŞEKIL|SECTION|BÖLÜM|CHAPTER|ANNEX|APPENDIX|EK|STEP|ADIM|PAGE|SAYFA|PHASE|FAZ|UTF|SHA|AES|MD|RS|USB|TLS|SSL|WPA|IPV|WIN|COVID|REV|VER|RD|AD|REF)[-_. /]?\s*\d"
);
// "UTF-8 shall be used": the sentence goes on, so this was its subject
pattern!(
    GOES_ON,
    r"(?i)^(shall|must|should|will|is|are|was|were|has|have|had|can|cannot|may|does|do|and|or|of|to|in|with|ve|veya|ile)\b"
);
// 3.2.1 Text / 3.2.1. Text, and A.1 Text in an annex
pattern!(NUMBERED, r"^(\d+(?:\.\d+)+|\p{Lu}(?:\.\d+)+)\.?\s+(.+)$");
pattern!(CHAPTER, r"^(\d{1,2})\.?\s+(\p{Lu}.{1,80})$");
pattern!(
    LISTED,
    r"^(?:\d{1,3}[.)]|\(?[a-zğışç]{1,2}\)|\(\d{1,3}\))\s+(.+)$"
);
pattern!(BULLET, r"^\s*[-•*▪●◦–—‣⁃o·]\s+(\S.*)$");
pattern!(
    ITEM_NUMBER,
    r"^\s*(\d+(\.\d+)+\.?\s+\p{Lu}|\d{1,3}\.?\s+\p{Lu}\p{L}|\d{1,3}[.)]\s+\S|\(?[a-zğışç]\)\s|\(\d{1,3}\)\s)"
);
pattern!(
    PAGE_NUMBER,
    r"^[\d\s/–-]{1,9}$|^(?i:page|sayfa|s\.)\s*\d+(\s*(/|of|-)\s*\d+)?$"
);
pattern!(TOC_LINE, r"(\.\s?){4,}\s*\d{1,4}$|\t+\d{1,4}$");

/// Whether a text asks for something.
pub(crate) fn asks(t: &str) -> bool {
    ASKS.is_match(t)
}

/// The kind of file, from its name.
pub fn kind_of(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next()?.to_lowercase();
    Some(match ext.as_str() {
        "pdf" => "pdf",
        "docx" | "docm" => "word",
        "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" => "excel",
        "csv" | "tsv" => "csv",
        "txt" | "md" | "text" => "text",
        "html" | "htm" | "xhtml" => "html",
        _ => return None,
    })
}

pub const KINDS: &str =
    "use a PDF, Word (.docx), Excel (.xlsx, .xls, .ods), CSV, HTML or text (.txt, .md) file";

/// Read a document into blocks.
pub fn extract(name: &str, bytes: &[u8]) -> Result<Vec<Block>> {
    if encrypted(bytes) {
        bail!("could not read this file: it is encrypted, by a password or a sensitivity label. Save a copy without protection and use that");
    }
    match kind_of(name) {
        Some("pdf") => pdf::blocks(bytes),
        Some("word") => word::blocks(bytes),
        Some("excel") => sheets(bytes),
        Some("csv") => {
            let rows = table::csv(&decoded(bytes));
            Ok(table::sheets(vec![(String::new(), rows)]))
        }
        Some("text") => Ok(text_blocks(&decoded(bytes))),
        Some("html") => Ok(crate::confluence::html_blocks(&decoded(bytes))),
        _ => bail!(KINDS),
    }
}

/// The sheets of a spreadsheet, or the rows of a CSV file, as they are: name and rows.
pub(crate) fn rows_of(name: &str, bytes: &[u8]) -> Result<Vec<(String, Vec<Vec<String>>)>> {
    match kind_of(name) {
        Some("csv") => Ok(vec![(String::new(), table::csv(&decoded(bytes)))]),
        Some("excel") => Ok(workbook(bytes)?.0),
        _ => bail!("use an Excel (.xlsx, .xls, .ods) or CSV file"),
    }
}

fn sheets(bytes: &[u8]) -> Result<Vec<Block>> {
    let (sheets, bad) = workbook(bytes)?;
    let mut out = table::sheets(sheets);
    let unread = |(name, e)| Block::Left(format!("{name}: {e}"), Why::Unread);
    out.extend(bad.into_iter().map(unread));
    Ok(out)
}

/// A file of Office that is encrypted, by a password or a label of the company, is not a zip file
/// but has the encrypted one in it.
fn encrypted(bytes: &[u8]) -> bool {
    let name: Vec<u8> = "EncryptedPackage"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) && bytes.windows(name.len()).any(|w| w == name)
}

type Sheets = Vec<(String, Vec<Vec<String>>)>;

/// The sheets of a workbook, and the ones that cannot be read with the reason.
fn workbook(bytes: &[u8]) -> Result<(Sheets, Vec<(String, String)>)> {
    use calamine::Reader;
    if let Some(sheets) = named_xls::sheets(bytes) {
        return Ok((sheets, vec![]));
    }
    let mut wb = calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes.to_vec()))
        .map_err(|e| anyhow!("could not read this spreadsheet: {e}"))?;
    let (mut all, mut bad) = (vec![], vec![]);
    // a line break in a cell can be written like this
    let text = |c: &calamine::Data| squash(&c.to_string().replace("_x000D_", " "));
    for name in wb.sheet_names() {
        match wb.worksheet_range(&name) {
            Ok(range) => {
                let row = |r: &[calamine::Data]| r.iter().map(text).collect();
                all.push((name, range.rows().map(row).collect()));
            }
            Err(e) => bad.push((name, e.to_string())),
        }
    }
    if let (true, Some((name, e))) = (all.is_empty(), bad.first()) {
        bail!("could not read the sheet {name} of this spreadsheet: {e}");
    }
    Ok((all, bad))
}

/// The text of a file: UTF-8, UTF-16 with its mark, else the Turkish Windows encoding (the same as
/// the western one but for six letters).
fn decoded(bytes: &[u8]) -> String {
    if let Some((e, _)) = encoding_rs::Encoding::for_bom(bytes) {
        return e.decode(bytes).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(t) => t.to_string(),
        Err(_) => encoding_rs::WINDOWS_1254.decode(bytes).0.into_owned(),
    }
}

/// One space between words, plain hyphens, nothing invisible.
fn squash(t: &str) -> String {
    let plain: String = t
        .chars()
        .filter(|c| !matches!(c, '\u{ad}' | '\u{200b}'..='\u{200d}' | '\u{feff}'))
        .map(|c| {
            if matches!(c, '\u{2010}' | '\u{2011}') {
                '-'
            } else {
                c
            }
        })
        .collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The id a text starts with, and what follows it.
fn id_of(t: &str) -> Option<(String, &str)> {
    if NOT_ID.is_match(t) {
        return None;
    }
    let joined = [&*ID_JOINED, &*ID_SMALL, &*ID_SPACED];
    let joined = joined.into_iter().find_map(|re| re.captures(t)?.get(1));
    let id = joined.or_else(|| {
        let c = ID_DIGITS.captures(t)?;
        c.get(1).or(c.get(2)).or(c.get(3))
    })?;
    // "A.1 General" is the number of an annex
    let one_letter = id.as_str().chars().nth(1) == Some('.');
    let after = &t[id.end()..];
    // "REQ-1x": part of a longer word
    let whole = after.chars().next().is_none_or(|c| !c.is_alphanumeric());
    let marks = |c: char| c.is_whitespace() || ":.,;)–—-|]}>".contains(c);
    let body = after.trim_start_matches(marks);
    if one_letter || !whole || GOES_ON.is_match(body) {
        return None;
    }
    Some((squash(id.as_str()), body))
}

/// Plain text into blocks: a paragraph ends at an empty line or where a numbered item, a
/// requirement with an id, a list item or a markdown heading starts.
pub fn text_blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    // the paragraph so far, and whether it is a list item
    let mut cur = (String::new(), false);
    let mut rows: Vec<Vec<String>> = vec![];
    let flush = |cur: &mut (String, bool), out: &mut Vec<Block>| {
        let t = squash(&std::mem::take(&mut cur.0));
        if !t.is_empty() {
            out.push(if cur.1 {
                Block::Item(t)
            } else {
                Block::Para(t)
            });
        }
        cur.1 = false;
    };
    for line in text.lines() {
        let l = line.trim();
        // a table of a markdown file
        if l.len() > 2 && l.starts_with('|') && l.ends_with('|') {
            flush(&mut cur, &mut out);
            let cells: Vec<String> = l[1..l.len() - 1].split('|').map(squash).collect();
            if !cells.iter().all(|c| c.chars().all(|c| "-: ".contains(c))) {
                rows.push(cells);
            }
            continue;
        }
        if !rows.is_empty() {
            out.extend(table_blocks(&std::mem::take(&mut rows)));
        }
        if l.is_empty() {
            flush(&mut cur, &mut out);
            continue;
        }
        if PAGE_NUMBER.is_match(l) {
            continue;
        }
        if TOC_LINE.is_match(l) {
            flush(&mut cur, &mut out);
            out.push(Block::Left(squash(l), Why::Contents));
            continue;
        }
        if let Some(h) = l.strip_prefix('#') {
            let h = h.trim_start_matches('#');
            if h.starts_with(' ') {
                flush(&mut cur, &mut out);
                out.push(Block::Heading(squash(h)));
                continue;
            }
        }
        if let Some(b) = BULLET.captures(l) {
            flush(&mut cur, &mut out);
            cur = (b[1].to_string(), true);
            continue;
        }
        // a new sentence after a finished one, after a list item or after a title
        let capital = l.chars().next().is_some_and(char::is_uppercase);
        let before = cur.0.trim();
        let title = before.chars().count() <= 80
            && !asks(before)
            && (NUMBERED.is_match(before) || CHAPTER.is_match(before) || id_of(before).is_some());
        let alone = id_of(before).is_some_and(|(_, body)| body.is_empty());
        let done = before.ends_with(['.', ';', ':', '!', '?']) || cur.1 || title;
        if ITEM_NUMBER.is_match(line) || id_of(l).is_some() || alone || (capital && done) {
            flush(&mut cur, &mut out);
        }
        // a word cut at the end of the line
        if !cur.0.ends_with('-') {
            cur.0.push(' ');
        }
        cur.0.push_str(l);
    }
    flush(&mut cur, &mut out);
    if !rows.is_empty() {
        out.extend(table_blocks(&rows));
    }
    out
}

/// Split into sentences at . ! ? followed by a space and a capital letter or digit.
fn sentences(t: &str) -> Vec<String> {
    let chars: Vec<char> = t.chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    for i in 0..chars.len() {
        if matches!(chars[i], '.' | '!' | '?')
            && chars.get(i + 1) == Some(&' ')
            && chars
                .get(i + 2)
                .is_some_and(|c| c.is_uppercase() || c.is_ascii_digit())
            // not "e.g. X", "Fig. 3" or "3.2. Text"
            && !(i >= 1 && chars[i - 1].is_ascii_digit())
            && !(i >= 2 && chars[i - 2] == '.')
        {
            out.push(
                chars[start..=i]
                    .iter()
                    .collect::<String>()
                    .trim()
                    .to_string(),
            );
            start = i + 1;
        }
    }
    let rest: String = chars[start..].iter().collect();
    if !rest.trim().is_empty() {
        out.push(rest.trim().to_string());
    }
    out
}

const LONGEST: usize = 1500;

/// An id whose text follows in the next blocks.
struct Waiting {
    id: String,
    title: String,
    /// The id is in a heading: everything below it that asks for something belongs to it
    heading: bool,
    /// The place of the requirement, once it has a text
    at: Option<usize>,
    /// Texts below it that ask for nothing
    kept: Vec<String>,
}

#[derive(Default)]
struct Collector {
    out: Reading,
    section: String,
    /// Texts without an id, by section
    seen: HashSet<(String, String)>,
    /// id → place
    ids: HashMap<String, usize>,
    numbered: usize,
    waiting: Option<Waiting>,
    /// The last requirement ends with ":", so the items that follow belong to it
    open: bool,
}

impl Collector {
    fn leave(&mut self, text: &str, why: Why) {
        let text = clip(text.trim(), 400);
        if !text.is_empty() {
            let section = self.section.clone();
            self.out.left.push(Left { section, text, why });
        }
    }

    /// Take a requirement over. Returns its place, None when it was left out.
    fn take(&mut self, id: Option<(String, Named)>, section: &str, text: &str) -> Option<usize> {
        let text = clip(text.trim(), LONGEST);
        let section = clip(section, 160);
        let letters = text.chars().filter(|c| c.is_alphanumeric()).count();
        if letters < if id.is_some() { 2 } else { 8 } {
            self.leave(&text, Why::Short);
            return None;
        }
        let place = self.out.reqs.len();
        let (id, named) = match id {
            Some((id, named)) => {
                let mut name = id.clone();
                if let Some(at) = self.ids.get(&id).copied() {
                    let first = &mut self.out.reqs[at];
                    if first.text.eq_ignore_ascii_case(&text) || !asks(&text) {
                        self.leave(&format!("{id} {text}"), Why::Repeated);
                        return None;
                    }
                    // a list that named it came before the requirement itself
                    if named == Named::Id && !asks(&first.text) {
                        (first.text, first.section) = (text, section);
                        return Some(at);
                    }
                    let free = |n: &usize| !self.ids.contains_key(&format!("{id}-{n}"));
                    let n = (2..).find(free).unwrap_or(2);
                    name = format!("{id}-{n}");
                }
                (name, named)
            }
            None => {
                if !self.seen.insert((section.clone(), text.to_lowercase())) {
                    self.leave(&text, Why::Repeated);
                    return None;
                }
                let free = loop {
                    self.numbered += 1;
                    let id = format!("R-{:03}", self.numbered);
                    if !self.ids.contains_key(&id) {
                        break id;
                    }
                };
                (free, Named::No)
            }
        };
        self.ids.insert(id.clone(), place);
        self.out.reqs.push(Req {
            id,
            named,
            section,
            text,
        });
        Some(place)
    }

    /// A document without requirements: what was left out although it asks for something is taken
    /// after all, whatever the tables say about it.
    fn nothing_found(&mut self) {
        if !self.out.reqs.is_empty() {
            return;
        }
        let tables = [Why::OtherTable, Why::Info, Why::Deleted];
        let rows = self.out.left.iter().filter(|l| tables.contains(&l.why));
        let (asked, of) = (rows.clone().filter(|l| asks(&l.text)).count(), rows.count());
        if !table::most_ask(asked, of) {
            return;
        }
        for l in std::mem::take(&mut self.out.left) {
            if !(asks(&l.text) && tables.contains(&l.why)) {
                self.out.left.push(l);
                continue;
            }
            match id_of(&l.text).filter(|(_, body)| !body.is_empty()) {
                Some((id, body)) => self.take(Some((id, Named::Id)), &l.section, body),
                None => self.take(None, &l.section, &l.text),
            };
        }
    }

    fn add_to(&mut self, at: usize, more: &str) {
        let r = &mut self.out.reqs[at];
        r.text = clip(&format!("{} {}", r.text, more.trim()), LONGEST);
    }

    /// The id that waited gets what there is.
    fn settle(&mut self) {
        let Some(w) = self.waiting.take() else { return };
        let mut kept = w.kept.into_iter();
        if w.at.is_none() {
            let mut text = w.title;
            // no text asks for something: the first one says what is meant
            if let Some(first) = kept.next() {
                let sep = if text.is_empty() { "" } else { ": " };
                text = format!("{text}{sep}{first}");
            }
            let section = self.section.clone();
            if text.is_empty() {
                self.leave(&w.id, Why::Short);
            } else {
                self.take(Some((w.id, Named::Id)), &section, &text);
            }
        }
        for k in kept {
            let why = if NOTE.is_match(&k) {
                Why::Note
            } else {
                Why::NoWord
            };
            self.leave(&k, why);
        }
    }

    /// A text without an id of its own below an id. False: it does not belong to it.
    fn below(&mut self, p: &str) -> bool {
        let Some(w) = &mut self.waiting else {
            return false;
        };
        let wanted = asks(p) && !NOTE.is_match(p);
        if !wanted && (w.heading || w.at.is_some()) {
            w.kept.push(p.to_string());
            return true;
        }
        if !wanted && !w.title.is_empty() {
            // "REQ-4 Max. 20 users" and then something else
            self.settle();
            return false;
        }
        if let Some(at) = w.at {
            self.add_to(at, p);
            return true;
        }
        let text = match w.title.trim_end_matches([':', '.']) {
            "" => p.to_string(),
            t => format!("{t}: {p}"),
        };
        let (id, heading) = (w.id.clone(), w.heading);
        let section = self.section.clone();
        let at = self.take(Some((id, Named::Id)), &section, &text);
        self.open = at.is_some() && p.ends_with(':');
        match (&mut self.waiting, heading && at.is_some()) {
            (Some(w), true) => w.at = at,
            _ => self.waiting = None,
        }
        true
    }

    fn heading(&mut self, h: &str) {
        if h.is_empty() {
            self.settle();
            self.open = false;
            return self.section.clear();
        }
        // a requirement written as a heading
        if asks(h) && h.chars().count() > 30 {
            return self.para(h);
        }
        self.settle();
        self.open = false;
        match id_of(h) {
            Some((id, title)) => self.wait(id, title, true),
            None => self.section = h.to_string(),
        }
    }

    fn wait(&mut self, id: String, title: &str, heading: bool) {
        self.waiting = Some(Waiting {
            id,
            title: title.to_string(),
            heading,
            at: None,
            kept: vec![],
        });
    }

    fn item(&mut self, t: &str) {
        // a full sentence that asks for something stands for itself
        let own = asks(t) && t.starts_with(char::is_uppercase);
        if self.open && !own && id_of(t).is_none() {
            if let Some(at) = self.out.reqs.len().checked_sub(1) {
                let t = t.trim().trim_end_matches([';', ',']);
                let r = &mut self.out.reqs[at];
                if !r.text.ends_with([':', ';', '.']) {
                    r.text.push(';');
                }
                return self.add_to(at, t);
            }
        }
        self.para(t);
    }

    fn para(&mut self, p: &str) {
        if let Some((id, body)) = id_of(p) {
            self.settle();
            self.open = false;
            let title = !asks(body) && !body.ends_with(['.', ':']) && body.chars().count() <= 80;
            // "Max. 60 dB" says all there is to say
            if title && !LIMIT.is_match(body) {
                self.wait(id, body, false);
            } else {
                let section = self.section.clone();
                self.open = self.take(Some((id, Named::Id)), &section, body).is_some()
                    && body.ends_with(':');
            }
            return;
        }
        if let Some(c) = NUMBERED.captures(p) {
            let (number, body) = (&c[1], c[2].trim());
            // "3.2 Password reset"
            let title = !asks(body) && body.chars().count() <= 100 && !body.ends_with('.');
            if title || (asks(body) && !NOTE.is_match(body)) {
                self.settle();
                self.open = false;
            }
            if title {
                self.section = format!("{number} {body}");
            } else if asks(body) && !NOTE.is_match(body) {
                let (id, section) = ((number.to_string(), Named::Number), self.section.clone());
                self.open = self.take(Some(id), &section, body).is_some() && body.ends_with(':');
            } else {
                self.plain(p);
            }
            return;
        }
        if let Some(c) = LISTED.captures(p) {
            let chapter = CHAPTER.is_match(p) && !asks(p) && !p.ends_with('.');
            if self.open || !chapter {
                let t = c[1].to_string();
                return if self.open {
                    self.item(&t)
                } else {
                    self.plain(&t)
                };
            }
        }
        // "1 Introduction"
        if let Some(c) = CHAPTER.captures(p) {
            if !asks(p) && !p.ends_with('.') {
                self.settle();
                self.open = false;
                self.section = format!("{} {}", &c[1], c[2].trim());
                return;
            }
        }
        self.plain(p);
    }

    /// A paragraph without a number or an id: its sentences that ask for something.
    fn plain(&mut self, p: &str) {
        self.open = false;
        if self.below(p) {
            return;
        }
        // what is left out stays together
        let (mut rest, mut why) = (String::new(), Why::NoWord);
        let section = self.section.clone();
        for s in sentences(p) {
            let note = NOTE.is_match(&s);
            if asks(&s) && !note {
                if !rest.is_empty() {
                    self.leave(&std::mem::take(&mut rest), why);
                }
                self.open = self.take(None, &section, &s).is_some() && s.ends_with(':');
                continue;
            }
            if rest.is_empty() {
                why = if note { Why::Note } else { Why::NoWord };
            } else {
                rest.push(' ');
            }
            rest.push_str(&s);
        }
        self.leave(&rest, why);
    }
}

/// The requirements in a document's blocks, with the section each is in, and what is not one.
pub fn requirements(blocks: &[Block]) -> Reading {
    let mut c = Collector::default();
    let (mut contents, mut edges) = (0, HashSet::new());
    for b in blocks {
        match b {
            Block::Heading(h) | Block::Level(_, h) => c.heading(h),
            Block::Table { rows, .. } => {
                for r in rows {
                    c.leave(&r.join(" | "), Why::OtherTable);
                }
            }
            Block::Item(t) => c.item(t),
            Block::Para(p) => c.para(p),
            Block::Row { id, section, text } => {
                c.settle();
                c.open = false;
                let id = id.as_ref().map(|i| {
                    let number = i.chars().all(|c| c.is_ascii_digit() || c == '.');
                    (i.clone(), if number { Named::Number } else { Named::Id })
                });
                let section = section.clone().unwrap_or_else(|| c.section.clone());
                c.take(id, &section, text);
            }
            Block::Left(_, Why::Contents) => contents += 1,
            Block::Left(t, Why::PageEdge) => {
                if edges.insert(t) {
                    c.leave(t, Why::PageEdge);
                }
            }
            Block::Left(t, why) => {
                c.settle();
                c.open = false;
                c.leave(t, *why);
            }
        }
    }
    c.settle();
    c.nothing_found();
    if contents > 0 {
        c.section.clear();
        let lines = if contents == 1 { "line" } else { "lines" };
        c.leave(&format!("{contents} {lines}"), Why::Contents);
    }
    c.out
}

#[cfg(test)]
mod tests;
