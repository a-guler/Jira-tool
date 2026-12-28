//! Standards the product has to follow (military and NATO standards, ISO, company rules).
//!
//! 1. Import: a PDF is read page by page (`page`, `layout`), its tables over all their pages
//!    (`tables`), and its chapters, clauses, rules, figures and definitions (`read`). Word, Excel
//!    and text files work too (`other`). A standard belongs to no project: all projects see it.
//! 2. What may be sent to the AI is decided for each standard: all of it, only the chapters that
//!    were released, or nothing. A marking such as "NATO RESTRICTED" locks it until someone allows
//!    it.
//! 3. A project chooses which chapters apply, and tests are designed from them (`design`): by fixed
//!    rules from tables, fields and limits, by the AI from written rules (`work`). They are
//!    reviewed among the test drafts, like all others.
//! 4. The conformance matrix shows the tests and results of each clause (`matrix`), and two
//!    editions can be compared (`compare`).
//!
//! The document itself is kept next to the database, not in it: a backup stays small.
pub mod checks;
pub mod cite;
mod compare;
pub mod design;
pub mod layout;
pub mod leftover;
pub mod matrix;
pub mod other;
pub mod page;
pub mod read;
pub mod tables;
pub mod whole;
pub mod work;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::fingerprint;
use crate::progress::Tracker;
use crate::store::Store;
use page::{Bounds, File, Turn};
use read::{Chapter, Content, Item, Kind, Marking, Notice, Part, Reading, Strength};
use tables::{Role, Table};

/// The largest document taken, and how many are kept.
pub const MAX_UPLOAD: usize = 150 * 1024 * 1024;
pub const MAX_STANDARDS: usize = 60;
/// Rows of a table that are shown at first.
const SHOWN_ROWS: usize = 30;

/// Something the user can put right: the text is for them.
#[derive(Debug)]
pub struct Wrong(pub String);
impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Wrong {}

/// What was asked for is not there.
#[derive(Debug)]
pub struct Missing(pub String);
impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Missing {}

pub(crate) fn wrong(t: impl Into<String>) -> anyhow::Error {
    anyhow!(Wrong(t.into()))
}
pub(crate) fn missing(t: impl Into<String>) -> anyhow::Error {
    anyhow!(Missing(t.into()))
}

/// What of a standard may be sent to the AI server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Sending {
    #[default]
    All,
    /// Only the chapters that were released
    Chapters,
    None,
}

impl Sending {
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(json!(s)).ok()
    }
}

/// Who allowed sending a document with a marking, and when.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Allowed {
    pub by: String,
    pub at: String,
}

/// A standard, without its items.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Standard {
    #[serde(default)]
    pub id: String,
    /// The name of the file it was read from
    pub file: String,
    pub hash: String,
    pub size: usize,
    /// "MIL-STD-2525C"
    pub name: String,
    pub title: String,
    pub edition: String,
    /// 0: a file without pages
    pub pages: usize,
    pub added_at: String,
    pub chapters: Vec<Chapter>,
    pub notices: Vec<Notice>,
    pub markings: Vec<Marking>,
    #[serde(default)]
    pub turned: BTreeMap<u32, Turn>,
    #[serde(default)]
    pub sending: Sending,
    #[serde(default)]
    pub released: BTreeSet<String>,
    /// Set when a marking says that the document is not public
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub allowed: Option<Allowed>,
    /// Chapters the reading was checked of
    #[serde(default)]
    pub checked: BTreeSet<String>,
    /// How many items were corrected by hand
    #[serde(default)]
    pub corrected: usize,
    /// Corrections the last reading could not keep: the document says something else there
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lost: usize,
    /// Of each kind and content, for the list: {"rules": 28, "codes": 13, "must": 81}
    #[serde(default)]
    pub counts: BTreeMap<String, usize>,
    /// How its requirements are written
    #[serde(default, flatten)]
    pub wording: read::Wording,
}

impl Standard {
    /// Whether its marking still forbids sending anything.
    pub fn is_locked(&self) -> bool {
        self.locked && self.allowed.is_none()
    }

    /// Whether the text of this chapter may be sent to the AI.
    pub fn may_send(&self, chapter: &str) -> bool {
        !self.is_locked()
            && match self.sending {
                Sending::All => true,
                Sending::Chapters => self.released.contains(chapter),
                Sending::None => false,
            }
    }

    pub fn chapter(&self, id: &str) -> Option<&Chapter> {
        self.chapters.iter().find(|c| c.id == id)
    }

    /// A chapter with the ones below it.
    pub fn below(&self, id: &str) -> Vec<String> {
        let Some(at) = self.chapters.iter().position(|c| c.id == id) else {
            return vec![];
        };
        let level = self.chapters[at].level;
        let its = self.chapters[at + 1..]
            .iter()
            .take_while(|c| c.level > level);
        std::iter::once(&self.chapters[at])
            .chain(its)
            .map(|c| c.id.clone())
            .collect()
    }

    /// "MIL-STD-2525C, 5.3.4.10, page 29"
    pub fn cite(&self, item: &Item) -> String {
        let mut t = self.name.clone();
        let n = self.number_of(item);
        if !n.is_empty() {
            t.push_str(&format!(", {n}"));
        }
        if item.page > 0 {
            t.push_str(&format!(", page {}", item.page));
        }
        t
    }

    /// The number of an item, or of its chapter.
    pub fn number_of(&self, item: &Item) -> String {
        if !item.number.is_empty() {
            return item.number.clone();
        }
        match self.chapter(&item.chapter) {
            Some(c) if !c.number.is_empty() => c.number.clone(),
            Some(c) => c.title.clone(),
            None => String::new(),
        }
    }
}

/// How many items there are of each kind.
fn counted(items: &[Item]) -> BTreeMap<String, usize> {
    let mut n: BTreeMap<String, usize> = BTreeMap::new();
    let mut add = |k: String, by: usize| *n.entry(k).or_default() += by;
    for i in items {
        add(word_of(&i.kind), 1);
        if i.content != Content::Info {
            add(word_of(&i.content), 1);
        }
        for r in &i.rules {
            add(word_of(&r.strength), 1);
        }
        if let Some(t) = &i.table {
            add("rows".into(), t.rows.len());
        }
    }
    n
}

/// How a value is written in JSON: "must".
fn word_of(v: &impl Serialize) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        _ => String::new(),
    }
}

fn hash_of(bytes: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, bytes);
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Lower case for a search, also of "İ" and "I".
pub(crate) fn plain(t: &str) -> String {
    t.to_lowercase().replace('\u{307}', "").replace('ı', "i")
}

/// An item as it is saved.
fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn row_of(i: &Item) -> Result<(u32, String, String, String)> {
    let mut words = format!("{} {}\n{}", i.number, i.title, i.text);
    if let Some(t) = &i.table {
        for r in &t.rows {
            words.push('\n');
            words.push_str(&r.cells.join(" | "));
        }
    }
    Ok((
        i.id,
        i.chapter.clone(),
        plain(&words),
        serde_json::to_string(i)?,
    ))
}

/// A picture of part of a page: the page, and the place on it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Crop {
    pub page: u32,
    pub place: [f32; 4],
}

/// What the user corrects in an item. What is not given stays.
#[derive(Debug, Default, Deserialize)]
pub struct Correction {
    pub number: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    pub content: Option<String>,
    /// The role of each column
    pub roles: Option<Vec<String>>,
    /// The name of each column
    pub columns: Option<Vec<String>>,
    /// Rows to change: their place and the new cells; no cells: the row goes
    pub rows: Option<Vec<(usize, Option<Vec<String>>)>>,
    pub chapter: Option<String>,
}

impl Store {
    /// The folder of the documents.
    fn standards_dir(&self) -> PathBuf {
        self.beside("standards")
    }

    fn document(&self, id: &str, file: &str) -> PathBuf {
        let end = file.rsplit_once('.').map_or("bin", |x| x.1).to_lowercase();
        let end: String = end
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(5)
            .collect();
        self.standards_dir().join(format!("{id}.{end}"))
    }

    pub fn the_standard(&self, id: &str) -> Result<Standard> {
        let v = self.standard(id)?;
        let v = v.ok_or_else(|| missing("this standard is not there any more"))?;
        let mut s: Standard = serde_json::from_value(v)?;
        s.id = id.into();
        Ok(s)
    }

    pub fn all_standards(&self) -> Result<Vec<Standard>> {
        let mut out = vec![];
        for (id, v) in self.standards()? {
            match serde_json::from_value::<Standard>(v) {
                Ok(s) => out.push(Standard { id, ..s }),
                Err(e) => tracing::warn!("standard {id} cannot be read: {e}"),
            }
        }
        Ok(out)
    }

    pub fn change_the_standard(
        &self,
        id: &str,
        change: impl FnOnce(&mut Standard) -> Result<()>,
    ) -> Result<Standard> {
        let mut now = None;
        let there = self.change_standard(id, |v| {
            let mut s: Standard = serde_json::from_value(v)?;
            s.id = id.into();
            change(&mut s)?;
            let v = serde_json::to_value(&s)?;
            now = Some(s);
            Ok(v)
        })?;
        match (there, now) {
            (true, Some(s)) => Ok(s),
            _ => Err(missing("this standard is not there any more")),
        }
    }

    /// The items of a standard, all or those of some chapters.
    pub fn items_of(&self, id: &str, chapters: Option<&[String]>) -> Result<Vec<Item>> {
        let rows = self.standard_items(id, chapters)?;
        rows.iter().map(|b| Ok(serde_json::from_str(b)?)).collect()
    }

    pub fn the_item(&self, id: &str, item: u32) -> Result<Item> {
        let body = self.standard_item(id, item)?;
        let body = body.ok_or_else(|| missing("this entry is not there any more"))?;
        Ok(serde_json::from_str(&body)?)
    }

    /// Read a document and keep it. `over`: a standard that is read again from this file; what
    /// the projects use of it stays. `sending`: what may be sent of a new one.
    pub fn import_standard(
        &self,
        file: &str,
        bytes: Vec<u8>,
        over: Option<&str>,
        sending: Sending,
        tracker: &Tracker,
    ) -> Result<Standard> {
        let file = file.rsplit(['/', '\\']).next().unwrap_or(file).trim();
        if bytes.is_empty() {
            return Err(wrong("This file is empty."));
        }
        let bytes = Arc::new(bytes);
        let hash = hash_of(&bytes);
        let known = self.all_standards()?;
        if let (None, Some(s)) = (over, known.iter().find(|s| s.hash == hash)) {
            // the same document: its file may be missing after a backup was restored
            let at = self.document(&s.id, file);
            if !at.exists() {
                self.keep_document(&at, &bytes)?;
                return Ok(s.clone());
            }
            return Err(wrong(format!(
                "This document is already imported as \"{}\".",
                s.name
            )));
        }
        if over.is_none() && known.len() >= MAX_STANDARDS {
            return Err(wrong(format!(
                "At most {MAX_STANDARDS} standards can be kept. Remove one first."
            )));
        }
        let old = over.map(|id| self.the_standard(id)).transpose()?;
        let reading = match crate::specread::kind_of(file) {
            Some("pdf") => {
                let file_name = file.rsplit_once('.').map_or(file, |x| x.0);
                let pdf = File::open(bytes.clone()).map_err(|e| wrong(sentence(&e)))?;
                let pages = pdf.pages();
                let about = read::About {
                    title: pdf.title(),
                    marks: pdf.marks(),
                };
                tracker.set_total(pages);
                let read = page::read(bytes.clone(), |n| {
                    tracker.set_done(n);
                    !tracker.cancelled()
                });
                if tracker.cancelled() {
                    return Err(anyhow!(crate::analyzer::Cancelled));
                }
                read::standard(read.map_err(|e| wrong(sentence(&e)))?, file_name, &about)
            }
            Some(_) => other::standard(file, &bytes).map_err(|e| wrong(sentence(&e)))?,
            None => return Err(wrong(
                "Use a PDF, Word (.docx), Excel (.xlsx, .xls, .ods), CSV or text (.txt, .md) file.",
            )),
        };
        if reading.items.is_empty() {
            return Err(wrong(
                "No text could be read from this document. A scanned document has to go through text recognition (OCR) first.",
            ));
        }
        let id = match over {
            Some(id) => id.to_string(),
            None => format!("s{}", &fingerprint(&[&hash, &crate::store::now()])[..10]),
        };
        let Reading {
            name,
            title,
            edition,
            pages,
            chapters,
            mut items,
            mut notices,
            markings,
            turned,
            wording,
        } = reading;
        let locked = markings.iter().any(|m| m.locks);
        let old = old.unwrap_or_default();
        let has: HashSet<&String> = chapters.iter().map(|c| &c.id).collect();
        let before = if over.is_some() {
            self.items_of(&id, None)?
        } else {
            vec![]
        };
        let lost = compare::keep_corrections(&before, &mut items, old.hash == hash);
        let by_hand: Vec<&Item> = items.iter().filter(|i| !i.was.is_empty()).collect();
        // a table that was put right needs no warning
        notices.retain(|n| {
            n.detail.is_empty()
                || !by_hand
                    .iter()
                    .any(|i| i.table.is_some() && i.number == n.detail)
        });
        let corrected = by_hand.len();
        let same = compare::as_before(&before, &items);
        let s = Standard {
            id: id.clone(),
            file: file.into(),
            size: bytes.len(),
            name,
            title,
            edition,
            pages,
            added_at: crate::store::now(),
            counts: counted(&items),
            notices,
            markings,
            turned,
            sending: if over.is_some() { old.sending } else { sending },
            released: old
                .released
                .into_iter()
                .filter(|c| has.contains(c))
                .collect(),
            // another file has to be allowed again
            allowed: old.allowed.filter(|_| old.hash == hash),
            hash,
            locked,
            checked: old
                .checked
                .into_iter()
                .filter(|c| same.contains(c))
                .collect(),
            corrected,
            lost,
            chapters,
            wording,
        };
        let rows = items.iter().map(row_of).collect::<Result<Vec<_>>>()?;
        if !old.file.is_empty() {
            let _ = std::fs::remove_file(self.document(&id, &old.file));
        }
        self.keep_document(&self.document(&id, file), &bytes)?;
        self.put_standard(&id, &serde_json::to_value(&s)?, Some(&rows))?;
        if !before.is_empty() {
            self.follow_items(&id, &before, &items)?;
        }
        Ok(s)
    }

    fn keep_document(&self, at: &PathBuf, bytes: &[u8]) -> Result<()> {
        let dir = self.standards_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        std::fs::write(at, bytes).with_context(|| format!("saving {}", at.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// The document itself. None: it is not on this computer (a restored backup has none).
    pub fn standard_file(&self, s: &Standard) -> Option<Vec<u8>> {
        std::fs::read(self.document(&s.id, &s.file)).ok()
    }

    pub fn remove_standard(&self, id: &str) -> Result<()> {
        let s = self.the_standard(id)?;
        self.drop_standard(id)?;
        let _ = std::fs::remove_file(self.document(id, &s.file));
        Ok(())
    }

    /// A page of a standard, or a part of it, as a PNG picture.
    pub fn standard_picture(
        &self,
        s: &Standard,
        crop: (u32, Option<[f32; 4]>),
        scale: f32,
    ) -> Result<Vec<u8>> {
        let doc = self.standard_file(s).ok_or_else(|| {
            missing("The document is not on this computer. Import the same file again to see its pages.")
        })?;
        picture(&File::open(Arc::new(doc))?, s, crop, scale)
    }

    /// Several parts of pages, for a test.
    pub fn standard_pictures(&self, s: &Standard, crops: &[Crop]) -> Result<Vec<Vec<u8>>> {
        let doc = self
            .standard_file(s)
            .ok_or_else(|| missing("the document is not on this computer"))?;
        let file = File::open(Arc::new(doc))?;
        crops
            .iter()
            .map(|c| picture(&file, s, (c.page, Some(c.place)), 2.0))
            .collect()
    }

    /// The standards, for the list. `project`: with what it uses of them.
    pub fn standards_view(&self, project: &str) -> Result<Value> {
        let mut out = vec![];
        for s in self.all_standards()? {
            let u = self.the_use(project, &s.id)?;
            let mut v = brief(&s);
            v["file_here"] = json!(self.document(&s.id, &s.file).exists());
            v["used_in"] = json!(self.standard_projects(&s.id)?);
            // as on its page: chapters with something that applies
            let used: BTreeSet<String> = match u.applies() {
                true => self
                    .items_of(&s.id, None)?
                    .into_iter()
                    .filter(|i| i.content != Content::Info && u.has(i))
                    .map(|i| i.chapter)
                    .collect(),
                false => BTreeSet::new(),
            };
            v["chapters"] = json!(used.len());
            v["applies"] = json!(u.applies());
            v["tests"] = json!(u.tests.len());
            v["open_questions"] = json!(u.questions.iter().filter(|q| q.answer.is_empty()).count());
            out.push(v);
        }
        Ok(json!({ "standards": out, "most": MAX_STANDARDS }))
    }

    /// A standard with its chapters: what is in each, what applies, what may be sent.
    pub fn standard_view(&self, id: &str, project: &str) -> Result<Value> {
        let s = self.the_standard(id)?;
        let u = self.the_use(project, id)?;
        let items = self.items_of(id, None)?;
        let mut by: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
        let mut applies: BTreeMap<&str, usize> = BTreeMap::new();
        for i in &items {
            let n = by.entry(&i.chapter).or_default();
            let k = match i.kind {
                Kind::Definition => "definition".to_string(),
                _ => word_of(&i.content),
            };
            *n.entry(k).or_default() += 1;
            if i.content != Content::Info && u.has(i) {
                *applies.entry(&i.chapter).or_default() += 1;
            }
        }
        let mut warned: BTreeMap<&str, usize> = BTreeMap::new();
        for n in s.notices.iter().filter(|n| n.page > 0) {
            if let Some(c) = s
                .chapters
                .iter()
                .rev()
                .find(|c| c.page <= n.page && n.page <= c.to)
            {
                *warned.entry(&c.id).or_default() += 1;
            }
        }
        let chapters: Vec<Value> = s
            .chapters
            .iter()
            .map(|c| {
                let mut v = json!(c);
                v["has"] = json!(by.get(c.id.as_str()));
                v["applies"] = json!(applies.get(c.id.as_str()).copied().unwrap_or(0));
                v["on"] = json!(u.chapters.contains(&c.id));
                v["sent"] = json!(s.may_send(&c.id));
                v["released"] = json!(s.released.contains(&c.id));
                v["checked"] = json!(s.checked.contains(&c.id));
                v["warnings"] = json!(warned.get(c.id.as_str()).copied().unwrap_or(0));
                v
            })
            .collect();
        let mut v = brief(&s);
        v["file_here"] = json!(self.document(&s.id, &s.file).exists());
        v["used_in"] = json!(self.standard_projects(id)?);
        v["chapters"] = json!(chapters);
        v["notices"] = json!(s.notices);
        v["use"] = json!(u);
        Ok(v)
    }

    /// One item with all rows of its table.
    pub fn standard_item_view(&self, id: &str, item: u32, project: &str) -> Result<Value> {
        let (i, u) = (self.the_item(id, item)?, self.the_use(project, id)?);
        Ok(shown(&i, &u, true))
    }

    /// The items of a chapter and of those below it, long tables with their first rows.
    pub fn standard_chapter(&self, id: &str, chapter: &str, project: &str) -> Result<Value> {
        let s = self.the_standard(id)?;
        let its = s.below(chapter);
        if its.is_empty() {
            return Err(missing("this chapter is not there any more"));
        }
        let u = self.the_use(project, id)?;
        let items = self.items_of(id, Some(&its))?;
        let items: Vec<Value> = items.iter().map(|i| shown(i, &u, false)).collect();
        let on = |n: &&Notice| {
            s.chapter(chapter)
                .is_some_and(|c| c.page <= n.page && n.page <= c.to)
        };
        let notices: Vec<&Notice> = s.notices.iter().filter(|n| n.page > 0).filter(on).collect();
        Ok(json!({ "chapter": s.chapter(chapter), "items": items, "notices": notices }))
    }

    /// The items with all words of `q`, with the place where they were found.
    pub fn search_standard(&self, id: &str, q: &str, project: &str) -> Result<Value> {
        let words: Vec<String> = plain(q).split_whitespace().map(String::from).collect();
        if words.is_empty() {
            return Ok(json!({ "hits": [], "total": 0 }));
        }
        self.the_standard(id)?;
        let u = self.the_use(project, id)?;
        let ids = self.standard_hits(id, |t| words.iter().all(|w| t.contains(w)))?;
        let mut found = vec![];
        for n in ids.iter().take(400) {
            let i = self.the_item(id, *n)?;
            // a hit in the number or the title counts most
            let head = plain(&format!("{} {}", i.number, i.title));
            let score = words.iter().filter(|w| head.contains(*w)).count();
            found.push((score, i));
        }
        found.sort_by_key(|(s, i)| (std::cmp::Reverse(*s), i.id));
        let hits: Vec<Value> = found
            .iter()
            .take(60)
            .map(|(_, i)| {
                let mut v = json!({ "id": i.id, "chapter": i.chapter, "kind": i.kind, "number": i.number,
                    "title": i.title, "page": i.page, "applies": u.has(i), "text": around(&i.text, &words) });
                if let Some(t) = &i.table {
                    let hit = |r: &&tables::Row| {
                        let t = plain(&r.cells.join(" "));
                        words.iter().all(|w| t.contains(w))
                    };
                    let rows: Vec<&tables::Row> = t.rows.iter().filter(hit).collect();
                    v["columns"] = json!(t.columns.iter().map(|c| &c.name).collect::<Vec<_>>());
                    v["rows_found"] = json!(rows.len());
                    v["rows"] = json!(rows.iter().take(5).map(|r| &r.cells).collect::<Vec<_>>());
                    if let Some(r) = rows.first().filter(|r| r.page > 0) {
                        v["page"] = json!(r.page);
                    }
                }
                v
            })
            .collect();
        Ok(json!({ "hits": hits, "total": ids.len() }))
    }

    /// Correct an item of a standard by hand.
    pub fn correct_standard(&self, id: &str, item: u32, c: Correction) -> Result<()> {
        let s = self.the_standard(id)?;
        let mut i = self.the_item(id, item)?;
        if i.was.is_empty() {
            i.was = compare::print(&i);
        }
        if let Some(t) = c.number {
            i.number = t.trim().into();
        }
        if let Some(t) = c.title {
            i.title = t.trim().into();
        }
        if let Some(to) = c.chapter {
            if s.chapter(&to).is_none() {
                return Err(wrong("This chapter does not exist."));
            }
            i.chapter = to;
        }
        if let Some(t) = c.text {
            i.text = t.trim().into();
            i.rules = read::rules_of(&i.text, s.wording);
            if c.content.is_none() && i.kind == Kind::Clause {
                i.content = read::content_of(&i.text, &i.rules);
            }
        }
        if let Some(t) = &mut i.table {
            if let Some(names) = c.columns {
                for (col, n) in t.columns.iter_mut().zip(names) {
                    col.name = n.trim().into();
                }
            }
            let had = c.roles.is_some();
            for (col, r) in t.columns.iter_mut().zip(c.roles.unwrap_or_default()) {
                col.role = Role::parse(&r).ok_or_else(|| wrong(format!("unknown role {r}")))?;
            }
            let mut gone: BTreeSet<usize> = BTreeSet::new();
            for (n, cells) in c.rows.unwrap_or_default() {
                match cells {
                    Some(mut cells) => {
                        cells.resize(t.columns.len(), String::new());
                        match t.rows.get_mut(n) {
                            Some(r) => r.cells = cells,
                            None => t.rows.push(tables::Row {
                                cells,
                                ..Default::default()
                            }),
                        }
                    }
                    None => drop(gone.insert(n)),
                }
            }
            let mut n = 0;
            t.rows.retain(|_| {
                n += 1;
                !gone.contains(&(n - 1))
            });
            if had && c.content.is_none() {
                i.content = t.content();
            }
        }
        if let Some(k) = c.content {
            i.content =
                serde_json::from_value(json!(k)).map_err(|_| wrong(format!("unknown kind {k}")))?;
        }
        self.put_standard_item(id, &row_of(&i)?)?;
        self.counted_anew(id)
    }

    /// Take a table from an Excel or CSV file: over the one that was read, or with the rows it
    /// does not have (`fill`). Returns how many rows are new.
    pub fn standard_table(
        &self,
        id: &str,
        item: u32,
        file: &str,
        bytes: &[u8],
        fill: bool,
    ) -> Result<usize> {
        let new = other::first_table(file, bytes).map_err(|e| wrong(sentence(&e)))?;
        let mut i = self.the_item(id, item)?;
        if i.was.is_empty() {
            i.was = compare::print(&i);
        }
        let added;
        match (&mut i.table, fill) {
            (Some(t), true) => added = add_rows(t, new)?,
            (t, _) => {
                added = new.rows.len();
                let mut new = new;
                if let Some(t) = t {
                    keep_places(t, &mut new);
                }
                *t = Some(new);
            }
        }
        if let Some(t) = &i.table {
            i.content = t.content();
        }
        self.put_standard_item(id, &row_of(&i)?)?;
        self.change_the_standard(id, |s| {
            let of = i.number.clone();
            s.notices.retain(|n| of.is_empty() || n.detail != of);
            Ok(())
        })?;
        self.counted_anew(id)?;
        Ok(added)
    }

    fn counted_anew(&self, id: &str) -> Result<()> {
        let items = self.items_of(id, None)?;
        let (counts, corrected) = (
            counted(&items),
            items.iter().filter(|i| !i.was.is_empty()).count(),
        );
        self.change_the_standard(id, |s| {
            s.counts = counts;
            s.corrected = corrected;
            Ok(())
        })?;
        Ok(())
    }

    /// Its shape without any of its text: counts, columns and what the reader was unsure about.
    pub fn standard_shape(&self, id: &str) -> Result<String> {
        let s = self.the_standard(id)?;
        let items = self.items_of(id, None)?;
        let mut l = vec![
            format!(
                "Shape of a standard, without its text (app {})",
                env!("CARGO_PKG_VERSION")
            ),
            format!(
                "{} file, {} pages ({} turned), {} chapters: {} / {} / {} by level, {} annexes",
                s.file.rsplit_once('.').map_or("", |x| x.1).to_lowercase(),
                s.pages,
                s.turned.len(),
                s.chapters.len(),
                s.chapters.iter().filter(|c| c.level == 1).count(),
                s.chapters.iter().filter(|c| c.level == 2).count(),
                s.chapters.iter().filter(|c| c.level == 3).count(),
                s.chapters.iter().filter(|c| c.annex).count(),
            ),
        ];
        let list = |m: &BTreeMap<String, usize>| {
            let all: Vec<String> = m.iter().map(|(k, n)| format!("{k} {n}")).collect();
            all.join(", ")
        };
        l.push(format!("Found: {}", list(&s.counts)));
        let locks = s.markings.iter().filter(|m| m.locks).count();
        l.push(format!("Markings: {} ({locks} lock it)", s.markings.len()));
        let mut kinds: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for n in &s.notices {
            kinds.entry(n.kind.clone()).or_default().push(n.page);
        }
        for (k, pages) in kinds {
            let some: Vec<String> = pages.iter().take(20).map(u32::to_string).collect();
            l.push(format!(
                "Unsure: {k} {} (pages {})",
                pages.len(),
                some.join(" ")
            ));
        }
        l.push(format!("Corrected by hand: {}", s.corrected));
        for (n, i) in items.iter().filter(|i| i.kind == Kind::Table).enumerate() {
            let Some(t) = &i.table else {
                l.push(format!("T{} pages {}-{}: not read", n + 1, i.page, i.to));
                continue;
            };
            let cols: Vec<String> = (0..t.columns.len())
                .map(|c| {
                    let lens = || t.rows.iter().map(|r| r.cells[c].chars().count());
                    let filled = lens().filter(|n| *n > 0).count();
                    let pictures = t
                        .rows
                        .iter()
                        .filter(|r| r.pictures.iter().any(|p| p.0 == c))
                        .count();
                    format!(
                        "{}({filled} filled, {}-{} long{})",
                        word_of(&t.columns[c].role),
                        lens().filter(|n| *n > 0).min().unwrap_or(0),
                        lens().max().unwrap_or(0),
                        if pictures > 0 {
                            format!(", {pictures} pictures")
                        } else {
                            String::new()
                        }
                    )
                })
                .collect();
            l.push(format!(
                "T{} pages {}-{}: {} rows, {}: {}",
                n + 1,
                i.page,
                i.to,
                t.rows.len(),
                word_of(&i.content),
                cols.join(" ")
            ));
        }
        Ok(l.join("\n"))
    }
}

/// A picture of a page as it is read: a turned page is turned back.
pub fn picture(
    file: &File,
    s: &Standard,
    (page, part): (u32, Option<[f32; 4]>),
    scale: f32,
) -> Result<Vec<u8>> {
    let at = (page.max(1) - 1) as usize;
    let turn = s.turned.get(&page).copied().unwrap_or_default();
    let place = part.map(|[x0, y0, x1, y1]| Bounds { x0, y0, x1, y1 });
    if turn == Turn::No {
        return file.picture(at, place, scale);
    }
    let whole = file.picture(at, None, scale)?;
    let mut r = png::Decoder::new(std::io::Cursor::new(whole)).read_info()?;
    let mut data = vec![
        0;
        r.output_buffer_size()
            .ok_or_else(|| anyhow!("the picture is too large"))?
    ];
    let info = r.next_frame(&mut data)?;
    let (w, h) = (info.width as usize, info.height as usize);
    let each = info.color_type.samples();
    let (nw, nh) = match turn {
        Turn::Over => (w, h),
        _ => (h, w),
    };
    let b = place.unwrap_or(Bounds {
        x0: 0.0,
        y0: 0.0,
        x1: nw as f32 / scale,
        y1: nh as f32 / scale,
    });
    let px = |v: f32, most: usize| ((v * scale).max(0.0) as usize).min(most);
    let (x0, x1) = (px(b.x0, nw), px(b.x1, nw));
    let (y0, y1) = (px(b.y0, nh), px(b.y1, nh));
    if x1 <= x0 || y1 <= y0 {
        bail!("nothing to show there");
    }
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0) * 3);
    for y in y0..y1 {
        for x in x0..x1 {
            let (ox, oy) = match turn {
                Turn::Up => (y, h - 1 - x),
                Turn::Down => (w - 1 - y, x),
                _ => (w - 1 - x, h - 1 - y),
            };
            let i = (oy * w + ox) * each;
            let p = &data[i..i + each];
            match each {
                1 | 2 => out.extend([p[0]; 3]),
                _ => out.extend(&p[..3]),
            }
        }
    }
    crate::pictures::png((x1 - x0) as u32, (y1 - y0) as u32, &out)
}

/// The first letter as a capital and a full stop at the end.
fn sentence(e: &anyhow::Error) -> String {
    let t = format!("{e:#}");
    let mut c = t.chars();
    let first: String = c
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    let end = if t.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    format!("{first}{}{end}", c.as_str())
}

/// A standard for the list.
fn brief(s: &Standard) -> Value {
    json!({
        "id": s.id, "file": s.file, "size": s.size, "name": s.name, "title": s.title,
        "edition": s.edition, "pages": s.pages, "added_at": s.added_at, "counts": s.counts,
        "markings": s.markings, "sending": s.sending, "released": s.released.len(),
        "locked": s.is_locked(), "marked": s.locked, "allowed": s.allowed,
        "corrected": s.corrected, "warnings": s.notices.len(),
        "chapter_count": s.chapters.len(), "checked_count": s.checked.len(),
    })
}

/// An item for the page; a long table with its first rows.
fn shown(i: &Item, u: &Use, all: bool) -> Value {
    let mut v = json!(i);
    v["applies"] = json!(u.has(i));
    if let Some(t) = &i.table {
        v["rows"] = json!(t.rows.len());
        if !all && t.rows.len() > SHOWN_ROWS + 10 {
            v["table"]["rows"] = json!(&t.rows[..SHOWN_ROWS]);
        }
    }
    v
}

/// The text around the first word that was looked for.
fn around(text: &str, words: &[String]) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let low = plain(&flat);
    let at = words
        .iter()
        .filter_map(|w| low.find(w.as_str()))
        .min()
        .unwrap_or(0);
    let at = low[..at].chars().count().saturating_sub(60);
    let some: String = flat.chars().skip(at).take(240).collect();
    let more = flat.chars().count() > at + 240;
    format!(
        "{}{some}{}",
        if at > 0 { "…" } else { "" },
        if more { "…" } else { "" }
    )
}

/// The same row in both: by its code, else by its first cells.
fn key_of(t: &Table, r: &tables::Row) -> String {
    let code = t.code_of(r);
    if !code.is_empty() {
        return code;
    }
    let name = t.name_of(r);
    match name.is_empty() {
        true => plain(&r.cells.join("|")),
        false => plain(&name),
    }
}

/// Add the rows of `new` that `t` does not have. The columns are matched by name, else by place.
fn add_rows(t: &mut Table, new: Table) -> Result<usize> {
    let to: Vec<Option<usize>> = new
        .columns
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let same = |x: &tables::Column| plain(&x.name) == plain(&c.name);
            let by_name = t.columns.iter().position(same);
            by_name.or((new.columns.len() == t.columns.len()).then_some(n))
        })
        .collect();
    if to.iter().all(Option::is_none) {
        return Err(wrong(
            "None of the columns of this file is in the table: use the same column names.",
        ));
    }
    let mut have: HashSet<String> = t.rows.iter().map(|r| key_of(t, r)).collect();
    let mut added = 0;
    for r in new.rows {
        let mut row = tables::Row {
            cells: vec![String::new(); t.columns.len()],
            ..Default::default()
        };
        for (cell, to) in r.cells.into_iter().zip(&to) {
            if let Some(c) = to {
                row.cells[*c] = cell;
            }
        }
        if have.insert(key_of(t, &row)) {
            t.rows.push(row);
            added += 1;
        }
    }
    Ok(added)
}

/// The rows that were in the table before keep their page and pictures.
fn keep_places(old: &Table, new: &mut Table) {
    let was: BTreeMap<String, &tables::Row> =
        old.rows.iter().map(|r| (key_of(old, r), r)).collect();
    let keys: Vec<String> = new.rows.iter().map(|r| key_of(new, r)).collect();
    let cols = new.columns.len();
    for (r, k) in new.rows.iter_mut().zip(keys) {
        if let Some(o) = was.get(&k) {
            (r.page, r.y) = (o.page, o.y);
            r.pictures = o.pictures.iter().filter(|p| p.0 < cols).cloned().collect();
        }
    }
}

// ---------------------------------------------------------------- what a project uses

/// What the product does with what the standard defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    /// It shows it to its users
    Shows,
    /// Its users create or change it
    Creates,
    /// It reads or receives data with it
    Reads,
    /// It writes or sends data with it
    Writes,
    /// It follows a procedure
    Follows,
}

/// Something the standard does not say and the tests need.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Question {
    pub id: String,
    pub item: u32,
    /// "5.3.4.10"
    pub at: String,
    pub text: String,
    #[serde(default)]
    pub answer: String,
}

/// A test that was designed: where its draft is and what it checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Made {
    pub draft: i64,
    pub items: Vec<u32>,
    /// What the items said then: another one means that the test may be out of date
    pub of: String,
    #[serde(default)]
    pub by_ai: bool,
}

/// How a project uses a standard.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Use {
    #[serde(default)]
    pub ways: BTreeSet<Way>,
    /// The chapters that apply
    #[serde(default)]
    pub chapters: BTreeSet<String>,
    /// Items that do not apply although their chapter does, and the other way round
    #[serde(default)]
    pub without: BTreeSet<u32>,
    #[serde(default)]
    pub with: BTreeSet<u32>,
    /// The weakest rules that get tests
    #[serde(default = "should")]
    pub from: Strength,
    /// The Jira issue new tests are linked to (none: "")
    #[serde(default)]
    pub link: String,
    #[serde(default)]
    pub tests: BTreeMap<String, Made>,
    /// Tests in Jira that check an item and were not designed here
    #[serde(default)]
    pub also: BTreeMap<u32, BTreeSet<String>>,
    #[serde(default)]
    pub questions: Vec<Question>,
    /// What the standard is about as a whole, for this product
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview: Option<whole::Overview>,
    /// The edition whose scope and tests were taken over
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Before>,
    /// The id of the edition that is used in its place
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub replaced: String,
}

/// What a newer edition took over: clauses that kept their tests, and those that are new or
/// changed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Before {
    pub name: String,
    pub kept: usize,
    pub changed: usize,
}

fn should() -> Strength {
    Strength::Should
}

impl Use {
    /// Whether an item applies to the product.
    pub fn has(&self, i: &Item) -> bool {
        self.with.contains(&i.id)
            || (self.chapters.contains(&i.chapter) && !self.without.contains(&i.id))
    }

    pub fn applies(&self) -> bool {
        !self.chapters.is_empty() || !self.with.is_empty()
    }
}

/// A change of what applies.
#[derive(Debug, Default, Deserialize)]
pub struct Scope {
    pub ways: Option<BTreeSet<Way>>,
    /// Chapters (each with the ones below it) and items to switch on or off
    #[serde(default)]
    pub chapters: Vec<String>,
    #[serde(default)]
    pub items: Vec<u32>,
    #[serde(default)]
    pub on: bool,
    pub from: Option<Strength>,
    pub link: Option<String>,
}

impl Store {
    pub fn the_use(&self, project: &str, id: &str) -> Result<Use> {
        match self.standard_use(project, id)? {
            Some(v) => Ok(serde_json::from_value(v)?),
            None => Ok(Use {
                from: should(),
                ..Default::default()
            }),
        }
    }

    pub fn change_use(
        &self,
        project: &str,
        id: &str,
        change: impl FnOnce(&mut Use) -> Result<()>,
    ) -> Result<()> {
        self.change_standard_use(project, id, |old| {
            let mut u = match old {
                Some(v) => serde_json::from_value(v)?,
                None => Use {
                    from: should(),
                    ..Default::default()
                },
            };
            change(&mut u)?;
            Ok(serde_json::to_value(u)?)
        })
    }

    pub fn change_scope(&self, project: &str, id: &str, c: Scope) -> Result<()> {
        let s = self.the_standard(id)?;
        let chapters: Vec<String> = c.chapters.iter().flat_map(|x| s.below(x)).collect();
        let mut items = vec![];
        for i in &c.items {
            items.push(self.the_item(id, *i)?);
        }
        // a chapter that is switched keeps no exceptions
        let inside: BTreeSet<u32> = match chapters.is_empty() {
            true => BTreeSet::new(),
            false => self
                .items_of(id, Some(&chapters))?
                .iter()
                .map(|i| i.id)
                .collect(),
        };
        let link = c.link.map(|l| l.trim().to_uppercase());
        if link.as_deref().is_some_and(|l| !l.is_empty() && !is_key(l)) {
            return Err(wrong("This is not a Jira issue key."));
        }
        self.change_use(project, id, |u| {
            // an edition that is chosen again is in use, whatever took its place
            if c.on && (!chapters.is_empty() || !items.is_empty()) {
                u.replaced.clear();
            }
            for ch in chapters {
                match c.on {
                    true => u.chapters.insert(ch),
                    false => u.chapters.remove(&ch),
                };
            }
            u.with.retain(|i| !inside.contains(i));
            u.without.retain(|i| !inside.contains(i));
            for i in items {
                let whole = u.chapters.contains(&i.chapter);
                u.with.remove(&i.id);
                u.without.remove(&i.id);
                match (c.on, whole) {
                    (true, false) => drop(u.with.insert(i.id)),
                    (false, true) => drop(u.without.insert(i.id)),
                    _ => {}
                }
            }
            if let Some(w) = c.ways {
                u.ways = w;
            }
            if let Some(f) = c.from {
                u.from = f;
            }
            if let Some(l) = link {
                u.link = l;
            }
            Ok(())
        })
    }

    /// What may be sent of a standard. `by`: who allows it, for one whose marking locks it.
    pub fn change_sending(
        &self,
        id: &str,
        sending: Option<Sending>,
        chapters: &[String],
        on: bool,
        allow: Option<(bool, String)>,
    ) -> Result<Standard> {
        self.change_the_standard(id, |s| {
            if let Some(x) = sending {
                s.sending = x;
            }
            for c in chapters.iter().flat_map(|c| s.below(c)).collect::<Vec<_>>() {
                match on {
                    true => s.released.insert(c),
                    false => s.released.remove(&c),
                };
            }
            match allow {
                Some((true, by)) => {
                    let by = by.trim().to_string();
                    if by.is_empty() {
                        return Err(wrong("Enter the name of the person who allows it."));
                    }
                    s.allowed = Some(Allowed {
                        by,
                        at: crate::store::now(),
                    });
                }
                Some((false, _)) => s.allowed = None,
                None => {}
            }
            Ok(())
        })
    }

    /// Whether a test may be shown to the AI: not when it holds text of a standard that may not
    /// be sent.
    pub fn may_tell(&self, t: &crate::models::SuggestedTest) -> bool {
        match &t.source {
            None => true,
            Some(of) => self
                .the_standard(&of.standard)
                .is_ok_and(|s| s.may_send(&of.chapter) && of.also.iter().all(|c| s.may_send(c))),
        }
    }

    /// The terms of the standards a project uses.
    pub(crate) fn defined_in(items: &[Item]) -> Vec<(&str, &str)> {
        let its = items
            .iter()
            .filter(|i| i.kind == Kind::Definition && !i.title.is_empty());
        its.map(|i| (i.title.as_str(), i.text.as_str())).collect()
    }
}

/// "SHOP-12"
fn is_key(t: &str) -> bool {
    let k = t.rsplit_once('-');
    let name = |p: &str| {
        p.starts_with(|c: char| c.is_ascii_uppercase())
            && p.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    };
    k.is_some_and(|(p, n)| name(p) && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Whether anything in a chapter can be tested.
pub fn testable(c: &Chapter) -> bool {
    c.part == Part::Main
}
