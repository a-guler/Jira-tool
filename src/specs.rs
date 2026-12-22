//! Specification documents → stories traceability.
//!
//! 1. Upload: a PDF, Word (.docx), Excel (.xlsx/.xls/.ods) or text file. Its text is read here and
//!    the requirements are picked out by rule, not by AI: numbered or ID'd requirements ("REQ-012",
//!    "3.2.1 The system shall …"), sentences with "shall / must / should / -malıdır …", or the rows
//!    of a requirements table. The file itself is not kept, only the requirements.
//! 2. Check: each requirement is compared with the project's stories (embeddings, else shared
//!    words) and the AI judges, for the nearest stories only, whether they describe it fully,
//!    partly or not at all. The tests of the covering stories are listed, so the matrix reads
//!    requirement → story → test.
//! 3. A requirement no story describes can be sent to Missing stories, where the AI drafts the story
//!    from the requirement's text and the user reviews it before anything is created in Jira.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read};

use anyhow::{anyhow, bail, Context, Result};
use futures::stream::{self, StreamExt};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{Entries, Learned, Tier};
use crate::analyzer::{clip, coverage_map, fingerprint, wait_cancelled, Analyzer};
use crate::answer::jira_key;
use crate::embed::issue_text;
use crate::models::Issue;
use crate::progress::{Stage, Tracker};

pub const SPEC_SYSTEM: &str = "You are a systems engineer tracing a specification to the user \
stories of a project. You get numbered requirements from a specification document, each with the \
existing stories most similar to it.
For each requirement answer:
- verdict: covered (the given stories together describe all of it), partial (they describe part of \
  it), missing (none of them describes it), or not_requirement (a heading, definition, note or \
  statement about the document, not something the system or product must do).
- stories: the keys of the given stories that describe it, only keys listed under that requirement.
- missing: for partial or missing, what no story describes, in one short sentence; else empty.
Judge by meaning, not by wording. A story covers a requirement only when it asks for the same \
behaviour, including the requirement's limits, numbers and conditions; a story about the same \
feature that leaves out a condition or limit is partial. Answer for every requirement, by its number.";

/// Bump when the prompt or the answer format changes, so cached answers are not re-used.
const SPECS_VERSION: &str = "specs-1";
/// Requirements per AI request, stories shown per requirement.
const REQS_PER_CALL: usize = 20;
const CANDIDATES: usize = 4;
/// Limits: documents per project, upload size, requirements per document.
pub const MAX_DOCS: usize = 10;
pub const MAX_UPLOAD: usize = 30 * 1024 * 1024;
const MAX_REQS: usize = 1500;

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct SpecVerdicts {
    pub items: Vec<SpecVerdict>,
}
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct SpecVerdict {
    /// The requirement's number
    pub n: u32,
    #[schemars(extend("enum" = ["covered", "partial", "missing", "not_requirement"]))]
    pub verdict: String,
    #[serde(default)]
    pub stories: Vec<String>,
    #[serde(default)]
    pub missing: String,
}

/// A piece of a document: a heading, a paragraph, or a row of a table (already one requirement).
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading(String),
    Para(String),
    Row {
        id: Option<String>,
        section: Option<String>,
        text: String,
    },
}

/// A requirement found in a document.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Req {
    pub id: String,
    pub section: String,
    pub text: String,
}

fn setting_key(project: &str) -> String {
    format!("specs:{project}")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn squash(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The kind of file, from its name.
pub fn kind_of(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next()?.to_lowercase();
    Some(match ext.as_str() {
        "pdf" => "pdf",
        "docx" | "docm" => "word",
        "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" => "excel",
        "txt" | "md" | "text" => "text",
        _ => return None,
    })
}

/// Read a document into blocks.
pub fn extract(name: &str, bytes: &[u8]) -> Result<Vec<Block>> {
    match kind_of(name) {
        Some("pdf") => {
            let owned = bytes.to_vec();
            let text = std::panic::catch_unwind(move || pdf_extract::extract_text_from_mem(&owned))
                .map_err(|_| anyhow!("could not read this PDF"))?
                .map_err(|e| anyhow!("could not read this PDF: {e}"))?;
            if text.trim().is_empty() {
                bail!(
                    "this PDF has no text (a scanned document?): export it with text, or as Word"
                );
            }
            Ok(text_blocks(&text))
        }
        Some("word") => docx_blocks(bytes),
        Some("excel") => sheet_blocks(bytes),
        Some("text") => Ok(text_blocks(&String::from_utf8_lossy(bytes))),
        _ => bail!("use a PDF, Word (.docx), Excel (.xlsx, .xls, .ods) or text (.txt, .md) file"),
    }
}

fn docx_blocks(bytes: &[u8]) -> Result<Vec<Block>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| anyhow!("this is not a Word (.docx) file"))?;
    let mut xml = String::new();
    zip.by_name("word/document.xml")
        .map_err(|_| anyhow!("this is not a Word (.docx) file"))?
        .read_to_string(&mut xml)
        .context("could not read the Word file")?;
    // a table row is one line ("REQ-3 | The system shall …"), other paragraphs one each
    let part = Regex::new(r"(?s)<w:tbl>.*?</w:tbl>|<w:p[ >].*?</w:p>").unwrap();
    let row = Regex::new(r"(?s)<w:tr[ >].*?</w:tr>").unwrap();
    let para = Regex::new(r"(?s)<w:p[ >].*?</w:p>").unwrap();
    let style = Regex::new(r#"<w:pStyle w:val="([^"]+)""#).unwrap();
    let run = Regex::new(r"(?s)<w:t(?:\s[^>]*)?>([^<]*)</w:t>|<w:tab/>|<w:br/>").unwrap();
    let heading = Regex::new(r"(?i)heading|ba[sş]l[ıi]k|^title$").unwrap();
    let text_of = |p: &str| {
        let mut text = String::new();
        for c in run.captures_iter(p) {
            match c.get(1) {
                Some(t) => text.push_str(&unescape(t.as_str())),
                None => text.push(' '),
            }
        }
        squash(&text)
    };
    let mut out = Vec::new();
    for m in part.find_iter(&xml) {
        let p = m.as_str();
        if p.starts_with("<w:tbl>") {
            for r in row.find_iter(p) {
                let cells: Vec<String> = para
                    .find_iter(r.as_str())
                    .map(|c| text_of(c.as_str()))
                    .filter(|t| !t.is_empty())
                    .collect();
                if !cells.is_empty() {
                    out.push(Block::Para(cells.join(" ")));
                }
            }
            continue;
        }
        let text = text_of(p);
        if text.is_empty() {
            continue;
        }
        let is_heading = style.captures(p).is_some_and(|c| heading.is_match(&c[1]));
        out.push(if is_heading {
            Block::Heading(text)
        } else {
            Block::Para(text)
        });
    }
    Ok(out)
}

/// Every row of every sheet with text is a requirement: the ID and section come from columns
/// whose header says so, the text from the requirement / description column (else the longest).
fn sheet_blocks(bytes: &[u8]) -> Result<Vec<Block>> {
    use calamine::Reader;
    let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
        .map_err(|e| anyhow!("could not read this spreadsheet: {e}"))?;
    let mut out = Vec::new();
    for name in wb.sheet_names() {
        let Ok(range) = wb.worksheet_range(&name) else {
            continue;
        };
        let rows: Vec<Vec<String>> = range
            .rows()
            .map(|r| r.iter().map(|c| squash(&c.to_string())).collect())
            .filter(|r: &Vec<String>| r.iter().any(|c| !c.is_empty()))
            .collect();
        let section = named_sheet(&name).then_some(name.as_str());
        out.extend(rows_of(&rows, section));
    }
    if out.is_empty() {
        bail!("no requirements found in this spreadsheet: put one requirement per row");
    }
    Ok(out)
}

/// The rows of a table as requirements, one per row, with the ID and section from the columns
/// whose header says so. `section`: the one of rows without a section column.
fn rows_of(rows: &[Vec<String>], section: Option<&str>) -> Vec<Block> {
    let mut out = Vec::new();
    let (id_head, text_head, section_head) = table_heads();
    let Some(head) = rows.first() else {
        return out;
    };
    let find = |re: &Regex| head.iter().position(|h| re.is_match(h.trim()));
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    // text column: the requirement header, else the column with the longest texts
    let text_col = head
        .iter()
        .position(|h| text_head.is_match(h) && !id_head.is_match(h.trim()))
        .unwrap_or_else(|| {
            (0..width)
                .max_by_key(|c| {
                    rows.iter()
                        .skip(1)
                        .map(|r| r.get(*c).map_or(0, |t| t.chars().count()))
                        .sum::<usize>()
                })
                .unwrap_or(0)
        });
    let id_col = find(&id_head).filter(|c| *c != text_col);
    let sec_col = find(&section_head).filter(|c| *c != text_col);
    // a first row that is no header is a requirement too
    let has_head = id_col.is_some()
        || sec_col.is_some()
        || text_head.is_match(&head[text_col.min(head.len().saturating_sub(1))]);
    for r in rows.iter().skip(usize::from(has_head)) {
        let text = r.get(text_col).cloned().unwrap_or_default();
        if text.chars().count() < 12 {
            continue;
        }
        let cell = |c: Option<usize>| {
            c.and_then(|c| r.get(c))
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
        };
        let section = cell(sec_col).or_else(|| section.map(String::from));
        out.push(Block::Row {
            id: cell(id_col),
            section,
            text,
        });
    }
    out
}

/// What the header of an ID, a text and a section column looks like.
fn table_heads() -> (Regex, Regex, Regex) {
    let id_head = Regex::new(r"(?i)^(id|req\.?\s*(id|no|#)?|requirement\s*(id|no|#)|no\.?|#|ref(erence)?|numara|kimlik|madde\s*no|gereksinim\s*(no|id))$").unwrap();
    let text_head = Regex::new(r"(?i)requirement|description|text|statement|shall|gereksinim|açıklama|aciklama|tanım|tanim|metin").unwrap();
    let section_head = Regex::new(
        r"(?i)^(section|chapter|category|feature|area|module|bölüm|bolum|kategori|modül|modul)$",
    )
    .unwrap();
    (id_head, text_head, section_head)
}

/// A table in a page: one requirement per row when a header names the requirement or ID column,
/// else every row as a line of text.
pub fn table_blocks(rows: &[Vec<String>]) -> Vec<Block> {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .filter(|r| r.iter().any(|c| !c.is_empty()))
        .cloned()
        .collect();
    let (id_head, text_head, _) = table_heads();
    let requirements = rows.len() > 1
        && rows[0].iter().any(|h| {
            h.chars().count() <= 40 && (id_head.is_match(h.trim()) || text_head.is_match(h))
        });
    if requirements {
        return rows_of(&rows, None);
    }
    rows.iter()
        .map(|r| {
            let cells: Vec<&str> = r
                .iter()
                .map(String::as_str)
                .filter(|c| !c.is_empty())
                .collect();
            Block::Para(cells.join(" "))
        })
        .collect()
}

/// Sheet names other than the default ones are worth showing as the section.
fn named_sheet(name: &str) -> bool {
    let n = name.to_lowercase();
    !(n.starts_with("sheet")
        || n.starts_with("sayfa")
        || n.starts_with("tablo")
        || n == "requirements")
}

/// Plain text (from a PDF or a text file) into paragraphs: a paragraph ends at an empty line or
/// where a numbered item, an ID'd requirement, a bullet or a markdown heading starts.
pub fn text_blocks(text: &str) -> Vec<Block> {
    let starts = Regex::new(
        r"^\s*(#{1,6}\s|\d+(\.\d+)*[.)]?\s+\S|[A-Z][A-Z0-9]*([-_.][A-Z0-9]+)*[-_]\d+\b|[-•*▪●◦–]\s|\(?[a-z]\)\s)",
    )
    .unwrap();
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<Block>| {
        let t = squash(cur);
        if !t.is_empty() {
            match t.strip_prefix('#') {
                Some(h) => out.push(Block::Heading(h.trim_start_matches('#').trim().to_string())),
                None => out.push(Block::Para(t)),
            }
        }
        cur.clear();
    };
    let bullet = Regex::new(r"^\s*([-•*▪●◦–]|\(?[a-z]\))\s").unwrap();
    let numbered = Regex::new(r"^\s*\d+(\.\d+)*\.?\s+\S").unwrap();
    for line in text.lines() {
        let l = line.trim();
        // a new sentence after a finished one or after a bullet item starts a new paragraph
        let capital = l.chars().next().is_some_and(char::is_uppercase);
        let done = cur.trim_end().ends_with(['.', ';', ':', '!', '?'])
            || bullet.is_match(&cur)
            || (numbered.is_match(&cur) && cur.trim().chars().count() <= 80);
        if l.is_empty() || starts.is_match(line) || (capital && done) {
            flush(&mut cur, &mut out);
        }
        // page numbers and the like
        if l.chars()
            .all(|c| c.is_ascii_digit() || c == ' ' || c == '/' || c == '-')
            && l.chars().count() < 10
        {
            continue;
        }
        if !l.is_empty() {
            cur.push(' ');
            cur.push_str(l);
        }
    }
    flush(&mut cur, &mut out);
    out
}

struct Rules {
    modal: Regex,
    boiler: Regex,
    req_id: Regex,
    num: Regex,
    bullet: Regex,
    chapter: Regex,
}

fn rules() -> Rules {
    Rules {
        modal: Regex::new(
            r"(?i)\b(shall|must|should|will|is required to|are required to|needs? to|has to|have to|is able to)\b|\w(m[ae]l[ıi]d[ıi]r|m[ae]l[ıi]|mamal[ıi]d[ıi]r|memelidir)\b|\b(zorunludur|gerekir|gereklidir|gerekmektedir|sağlanacaktır|yapılacaktır|olacaktır|edilecektir|desteklenecektir)\b",
        )
        .unwrap(),
        boiler: Regex::new(
            r"(?i)^(this (document|section|chapter|specification|paragraph)|the purpose of (this|the) (document|section)|see |refer to |for more|note:|bu (doküman|döküman|belge|bölüm|şartname)|bkz\.?)",
        )
        .unwrap(),
        // REQ-012, SRS-4.2, SYS_REQ_7, [UR-3]
        req_id: Regex::new(r"^\[?([A-Z][A-Z0-9]*(?:[-_.][A-Z0-9]+)*[-_]\d+(?:\.\d+)*)\]?[\s:.)–-]+(.+)$").unwrap(),
        // 3.2.1 Text / 3.2.1. Text
        num: Regex::new(r"^(\d+(?:\.\d+)+)\.?\s+(.+)$").unwrap(),
        chapter: Regex::new(r"^(\d{1,2})\.?\s+(\p{Lu}.{1,80})$").unwrap(),
        bullet: Regex::new(r"^([-•*▪●◦–]|\(?[a-z]\)|\d+[.)])\s+(.+)$").unwrap(),
    }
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

/// The requirements in a document's blocks, with the section each is in.
pub fn requirements(blocks: &[Block]) -> Vec<Req> {
    let r = rules();
    let mut out: Vec<Req> = Vec::new();
    let mut section = String::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut ids: HashSet<String> = HashSet::new();
    let mut n = 0usize;
    let mut push = |out: &mut Vec<Req>, id: Option<String>, section: &str, text: &str| {
        let text = clip(text.trim(), 1000);
        if text.chars().count() < 12 || !seen.insert(text.to_lowercase()) {
            return;
        }
        n += 1;
        let mut id = id.unwrap_or_else(|| format!("R-{n:03}"));
        if !ids.insert(id.clone()) {
            let mut k = 2;
            while ids.contains(&format!("{id}-{k}")) {
                k += 1;
            }
            id = format!("{id}-{k}");
            ids.insert(id.clone());
        }
        out.push(Req {
            id,
            section: clip(section, 160),
            text,
        });
    };
    // a requirement ending in ":" takes the bullets that follow it
    let mut open_list = false;
    for b in blocks {
        match b {
            Block::Heading(h) => {
                section = h.clone();
                open_list = false;
            }
            Block::Row {
                id,
                section: s,
                text,
            } => {
                push(&mut out, id.clone(), s.as_deref().unwrap_or(&section), text);
                open_list = false;
            }
            Block::Para(p) => {
                if let Some(b) = r.bullet.captures(p) {
                    if open_list {
                        if let Some(last) = out.last_mut() {
                            last.text = clip(&format!("{} {};", last.text, b[2].trim()), 1500);
                            continue;
                        }
                    }
                }
                open_list = false;
                if let Some(c) = r.req_id.captures(p) {
                    // an ID'd item is a requirement even without "shall", unless it is a heading
                    let body = c[2].trim();
                    if body.chars().count() >= 12 {
                        push(&mut out, Some(c[1].to_string()), &section, body);
                        open_list = body.ends_with(':');
                    }
                    continue;
                }
                if let Some(c) = r.num.captures(p) {
                    let body = c[2].trim();
                    if !r.modal.is_match(body) {
                        // "3.2 Password reset": a numbered heading
                        if body.chars().count() <= 100 && !body.ends_with('.') {
                            section = format!("{} {}", &c[1], body);
                        }
                        continue;
                    }
                    if r.modal.is_match(body) && !r.boiler.is_match(body) {
                        push(&mut out, Some(c[1].to_string()), &section, body);
                        open_list = body.ends_with(':');
                    }
                    continue;
                }
                // "1 Introduction": a chapter heading
                if let Some(c) = r.chapter.captures(p) {
                    if !r.modal.is_match(p) && !p.ends_with('.') {
                        section = format!("{} {}", &c[1], c[2].trim());
                        continue;
                    }
                }
                for s in sentences(p) {
                    if r.modal.is_match(&s) && !r.boiler.is_match(&s) {
                        push(&mut out, None, &section, &s);
                        open_list = s.ends_with(':');
                    }
                }
            }
        }
    }
    out
}

/// A story just created describes this requirement.
pub(crate) fn covered_by(r: &mut Value, key: &str, summary: &str) {
    let mut stories = r["stories"].as_array().cloned().unwrap_or_default();
    stories.push(json!({"key": key, "summary": summary, "status": "", "done": false}));
    r["stories"] = json!(stories);
    r["status"] = json!("covered");
    r["missing"] = json!("");
    r["how"] = json!("created");
}

fn recount(doc: &mut Value) {
    let reqs = doc["requirements"].as_array().cloned().unwrap_or_default();
    let mut c: BTreeMap<&str, usize> = BTreeMap::new();
    for r in &reqs {
        let s = if r["ignored"] == true {
            "ignored"
        } else {
            r["status"].as_str().unwrap_or("unchecked")
        };
        *c.entry(match s {
            "covered" | "partial" | "missing" | "not_requirement" | "ignored" => s,
            _ => "unchecked",
        })
        .or_default() += 1;
    }
    let untested = reqs
        .iter()
        .filter(|r| {
            r["ignored"] != true
                && r["status"] == "covered"
                && r["tests"].as_array().is_none_or(Vec::is_empty)
        })
        .count();
    doc["counts"] = json!({
        "requirements": reqs.len(),
        "covered": c.get("covered").copied().unwrap_or(0),
        "partial": c.get("partial").copied().unwrap_or(0),
        "missing": c.get("missing").copied().unwrap_or(0),
        "not_requirement": c.get("not_requirement").copied().unwrap_or(0),
        "ignored": c.get("ignored").copied().unwrap_or(0),
        "unchecked": c.get("unchecked").copied().unwrap_or(0),
        "untested": untested,
    });
}

impl Analyzer {
    pub(crate) fn spec_docs(&self, project: &str) -> Result<Vec<Value>> {
        Ok(self
            .store
            .get_setting(&setting_key(project))?
            .and_then(|v| v["docs"].as_array().cloned())
            .unwrap_or_default())
    }

    fn put_spec_docs(&self, project: &str, docs: Vec<Value>) -> Result<()> {
        self.store
            .put_setting(&setting_key(project), &json!({ "docs": docs }))
    }

    /// Change one saved document (read, change, write without waiting in between).
    pub(crate) fn update_spec(
        &self,
        project: &str,
        doc: &str,
        f: impl FnOnce(&mut Value),
    ) -> Result<Value> {
        let mut docs = self.spec_docs(project)?;
        let d = docs
            .iter_mut()
            .find(|d| d["id"] == doc)
            .ok_or_else(|| anyhow!("no document {doc}"))?;
        f(d);
        recount(d);
        let out = d.clone();
        self.put_spec_docs(project, docs)?;
        Ok(out)
    }

    /// For the portfolio: missing stories by status, and the requirements of every checked
    /// specification by coverage. Null when neither was looked at.
    pub fn story_gap_summary(&self, project: &str) -> Result<Value> {
        let stories = self.missing_stories(project)?;
        let docs = self.spec_docs(project)?;
        if stories.is_none() && docs.is_empty() {
            return Ok(Value::Null);
        }
        let mut by: BTreeMap<String, u64> = BTreeMap::new();
        for g in stories
            .as_ref()
            .and_then(|s| s["gaps"].as_array())
            .into_iter()
            .flatten()
        {
            *by.entry(g["status"].as_str().unwrap_or("open").to_string())
                .or_default() += 1;
        }
        let mut spec: BTreeMap<&str, u64> = BTreeMap::new();
        let mut checked = 0;
        for d in docs.iter().filter(|d| !d["checked_at"].is_null()) {
            checked += 1;
            for f in [
                "requirements",
                "covered",
                "partial",
                "missing",
                "untested",
                "not_requirement",
                "ignored",
            ] {
                *spec.entry(f).or_default() += d["counts"][f].as_u64().unwrap_or(0);
            }
        }
        let n = |k: &str| by.get(k).copied().unwrap_or(0);
        Ok(json!({
            "found_at": stories.as_ref().map(|s| s["found_at"].clone()).unwrap_or(Value::Null),
            "open": n("open"), "drafted": n("drafted"), "published": n("published"), "dismissed": n("dismissed"),
            "docs": docs.len(), "docs_checked": checked, "spec": spec,
        }))
    }

    /// The uploaded documents with their requirements.
    pub fn specs(&self, project: &str) -> Result<Value> {
        Ok(json!({ "docs": self.spec_docs(project)? }))
    }

    /// Read a document and save its requirements (not the file). A document with the same name
    /// replaces the old one; requirements the user ignored stay ignored.
    pub fn add_spec(&self, project: &str, name: &str, bytes: &[u8]) -> Result<Value> {
        let name = clip(name.trim().rsplit(['/', '\\']).next().unwrap_or(""), 200);
        let kind = kind_of(&name).ok_or_else(|| {
            anyhow!("use a PDF, Word (.docx), Excel (.xlsx, .xls, .ods) or text (.txt, .md) file")
        })?;
        if bytes.is_empty() {
            bail!("the file is empty");
        }
        if bytes.len() > MAX_UPLOAD {
            bail!(
                "the file is too large (at most {} MB)",
                MAX_UPLOAD / 1024 / 1024
            );
        }
        let blocks = extract(&name, bytes)?;
        let id = format!("d{}", &fingerprint(&[&name.to_lowercase()])[..10]);
        self.save_spec(project, id, &name, kind, bytes.len(), &blocks, Value::Null)
    }

    /// Read a Confluence page (its address or id), with the pages below it when `children`, and
    /// save its requirements. The same page read again replaces what was read before.
    pub async fn add_page(&self, project: &str, page: &str, children: bool) -> Result<Value> {
        let Some(c) = crate::confluence::Confluence::new(&self.s)? else {
            bail!("set the address of Confluence in Settings first");
        };
        let page = crate::confluence::page_ref(page, &crate::confluence::base_of(&self.s))?;
        let (pages, more) = c.read(&page, children).await?;
        let blocks = crate::confluence::blocks(&pages);
        let id = format!("d{}", &fingerprint(&["confluence", &pages[0].id])[..10]);
        let size = pages.iter().map(|p| p.html.len()).sum();
        let mut source = crate::confluence::source_of(&pages, children);
        source["more"] = json!(more);
        let name = clip(pages[0].title.trim(), 200);
        self.save_spec(project, id, &name, "confluence", size, &blocks, source)
    }

    /// How many of a specification's Confluence pages changed, were added or removed since they
    /// were read. None: it was not read from Confluence.
    pub async fn page_changes(&self, project: &str, doc: &str) -> Result<Option<Value>> {
        let docs = self.spec_docs(project)?;
        let d = docs
            .iter()
            .find(|d| d["id"] == doc)
            .ok_or_else(|| anyhow!("no document {doc}"))?;
        let source = &d["source"];
        let (Some(page), Some(read)) = (source["page"].as_str(), source["versions"].as_object())
        else {
            return Ok(None);
        };
        let Some(c) = crate::confluence::Confluence::new(&self.s)? else {
            return Ok(None);
        };
        let now = c.versions(page, source["children"] == true).await?;
        let changed = now
            .iter()
            .filter(|(id, v)| read.get(*id).is_some_and(|r| r != *v))
            .count();
        // more pages than are read: which are missing says nothing
        let whole = source["more"] != true;
        let added = now.keys().filter(|id| !read.contains_key(*id)).count();
        let removed = read.keys().filter(|id| !now.contains_key(*id)).count();
        Ok(Some(json!({
            "changed": changed,
            "added": if whole { added } else { 0 },
            "removed": if whole { removed } else { 0 },
        })))
    }

    /// Save a document's requirements. One with the same id replaces the old one; requirements
    /// the user ignored stay ignored.
    #[allow(clippy::too_many_arguments)]
    fn save_spec(
        &self,
        project: &str,
        id: String,
        name: &str,
        kind: &str,
        size: usize,
        blocks: &[Block],
        source: Value,
    ) -> Result<Value> {
        let mut reqs = requirements(blocks);
        let mut notes: Vec<String> = Vec::new();
        if reqs.is_empty() {
            bail!("no requirements found in this document: requirements are sentences with \"shall\", \"must\" or \"should\" (\"-malıdır\", \"-melidir\"), numbered or ID'd items (REQ-012), or the rows of a requirements table");
        }
        if reqs.len() > MAX_REQS {
            notes.push(format!(
                "{} requirements found; the first {MAX_REQS} are kept.",
                reqs.len()
            ));
            reqs.truncate(MAX_REQS);
        }
        let sections = reqs
            .iter()
            .map(|r| r.section.as_str())
            .filter(|s| !s.is_empty())
            .collect::<HashSet<_>>()
            .len();
        if source["more"] == true {
            notes.push(format!(
                "There are more pages below this one: the first {} are read.",
                crate::confluence::MOST_PAGES
            ));
        }
        let mut docs = self.spec_docs(project)?;
        let old = docs
            .iter()
            .position(|d| d["id"] == id.as_str())
            .map(|i| docs.remove(i));
        if old.is_none() && docs.len() >= MAX_DOCS {
            bail!("at most {MAX_DOCS} documents per project: remove one first");
        }
        if let Some(old) = old.as_ref().and_then(|o| o["requirements"].as_array()) {
            let before: HashSet<&str> = old.iter().filter_map(|r| r["text"].as_str()).collect();
            let after: HashSet<&str> = reqs.iter().map(|r| r.text.as_str()).collect();
            let (new, gone) = (
                after.difference(&before).count(),
                before.difference(&after).count(),
            );
            notes.push(if new + gone == 0 {
                "The requirements are the same as when it was last read.".into()
            } else {
                format!("Since it was last read: {new} new or changed, {gone} no longer in it.")
            });
        }
        let was = |text: &str, field: &str| -> Value {
            old.as_ref()
                .and_then(|o| o["requirements"].as_array())
                .and_then(|a| a.iter().find(|r| r["text"] == text))
                .map(|r| r[field].clone())
                .unwrap_or(Value::Null)
        };
        let requirements: Vec<Value> = reqs
            .iter()
            .map(|r| {
                json!({
                    "id": r.id, "section": r.section, "text": r.text, "status": "unchecked",
                    "ignored": was(&r.text, "ignored") == true, "gap": was(&r.text, "gap"),
                })
            })
            .collect();
        let mut doc = json!({
            "id": id, "name": name, "kind": kind, "size": size, "source": source,
            "uploaded_at": crate::dates::stamp_exact(), "sections": sections,
            "notes": notes, "requirements": requirements, "checked_at": null,
        });
        recount(&mut doc);
        docs.insert(0, doc.clone());
        self.put_spec_docs(project, docs)?;
        Ok(doc)
    }

    pub fn remove_spec(&self, project: &str, doc: &str) -> Result<()> {
        let mut docs = self.spec_docs(project)?;
        let n = docs.len();
        docs.retain(|d| d["id"] != doc);
        if docs.len() == n {
            bail!("no document {doc}");
        }
        self.put_spec_docs(project, docs)?;
        self.store
            .delete_feedback(project, &format!("plan:{doc}:"))?;
        self.store
            .delete_setting(&format!("specplan:{project}:{doc}"))
    }

    /// Leave a requirement out of the counts (or take it back in).
    pub fn ignore_spec_req(
        &self,
        project: &str,
        doc: &str,
        req: &str,
        ignored: bool,
    ) -> Result<Value> {
        let mut found = false;
        let d = self.update_spec(project, doc, |d| {
            if let Some(r) = d["requirements"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|r| r["id"] == req))
            {
                r["ignored"] = json!(ignored);
                found = true;
            }
        })?;
        if !found {
            bail!("no requirement {req}");
        }
        Ok(d)
    }

    /// Check every requirement of a document against the project's stories.
    pub async fn check_spec(
        &self,
        project: &str,
        doc_id: &str,
        tracker: &Tracker,
    ) -> Result<Value> {
        tracker.attach_meter(self.ai.meter(), self.s.ai_token_budget);
        let doc = self
            .spec_docs(project)?
            .into_iter()
            .find(|d| d["id"] == doc_id)
            .ok_or_else(|| anyhow!("no document {doc_id}"))?;
        tracker.stage(Stage::Fetch);
        let (fetched, ncrs) =
            tokio::join!(self.fetch_all(project), self.fetch_ncrs_with_note(project));
        let fetched = fetched?;
        // a finished story covers a requirement too
        let (reqs, tests) = (fetched.all(), fetched.tests);
        let ncr_keys: HashSet<String> = match ncrs {
            Ok((n, _)) => n.into_iter().map(|n| n.key).collect(),
            Err(_) => HashSet::new(),
        };
        let stories: Vec<&Issue> = reqs
            .iter()
            .filter(|r| {
                let t = r.issue_type.to_lowercase();
                t != "bug" && t != "defect" && t != "epic" && !ncr_keys.contains(&r.key)
            })
            .collect();
        let cov = coverage_map(&reqs, &tests);
        let items: Vec<Value> = doc["requirements"].as_array().cloned().unwrap_or_default();

        tracker.stage(Stage::Embed);
        let mut texts: Vec<String> = items
            .iter()
            .map(|r| r["text"].as_str().unwrap_or("").to_string())
            .collect();
        texts.extend(stories.iter().map(|s| issue_text(s)));
        let vecs = self.vectors(&texts).await;
        let n = items.len();
        let nearest: Vec<Vec<(usize, f32)>> = (0..n)
            .map(|i| {
                let mut v: Vec<(usize, f32)> = (0..stories.len())
                    .map(|s| (s, vecs.sim(i, n + s)))
                    .filter(|(_, sim)| *sim > 0.0)
                    .collect();
                v.sort_by(|a, b| b.1.total_cmp(&a.1));
                v.truncate(CANDIDATES);
                v
            })
            .collect();

        // the AI judges each requirement with its nearest stories; ignored ones and ones with no
        // similar story at all are not sent
        let ask: Vec<usize> = (0..n)
            .filter(|i| items[*i]["ignored"] != true && !nearest[*i].is_empty())
            .collect();
        let system = SPEC_SYSTEM.to_string();
        let head = format!(
            "Project {project}. Specification: {}",
            doc["name"].as_str().unwrap_or("")
        );
        // the requirements of a request, and the text of each under its number
        type Call = (Vec<usize>, Vec<(String, String)>);
        let calls: Vec<Call> = ask
            .chunks(REQS_PER_CALL)
            .map(|chunk| {
                let entry = |(k, i): (usize, &usize)| {
                    let r = &items[*i];
                    let mut text = format!(
                        "=== Requirement {} [{}]{}\n{}\nCandidate stories:",
                        k + 1,
                        r["id"].as_str().unwrap_or(""),
                        match r["section"].as_str() {
                            Some(s) if !s.is_empty() => format!(" (section: {s})"),
                            _ => String::new(),
                        },
                        r["text"].as_str().unwrap_or("")
                    );
                    for (s, _) in &nearest[*i] {
                        let st = stories[*s];
                        let body = clip(
                            &format!("{} {}", st.description, st.acceptance_criteria)
                                .replace('\n', " "),
                            300,
                        );
                        text.push_str(&format!(
                            "\n- {} {} | {}",
                            st.key,
                            clip(&st.summary, 120),
                            body
                        ));
                    }
                    ((k + 1).to_string(), text)
                };
                (
                    chunk.to_vec(),
                    chunk.iter().enumerate().map(entry).collect(),
                )
            })
            .collect();
        tracker.set_total(calls.len());
        tracker.stage(Stage::Specs);
        let (head, system, learned) = (head.as_str(), system.as_str(), &Learned::default());
        type Answered = (Vec<usize>, SpecVerdicts, Option<anyhow::Error>);
        let answers: Vec<Answered> = stream::iter(calls)
            .map(|(chunk, entries)| async move {
                let nothing = SpecVerdicts::default;
                let stop = || tracker.cancelled() || tracker.over_budget();
                if stop() {
                    return (chunk, nothing(), None);
                }
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head,
                    entries,
                    redact_pii: self.s.redact_pii,
                    learned,
                    stop: &stop,
                };
                let user = question.whole() + "\n";
                let fp = self.fingerprint(Tier::Main, &format!("{SPECS_VERSION}{system}"), &user);
                let item = format!("specs:{}", &fp[..16]);
                let saved = self.store.cached_result(project, &item, &fp).ok().flatten();
                if let Some(v) = saved.and_then(|v| serde_json::from_value(v).ok()) {
                    tracker.batch_done(1, 0);
                    return (chunk, v, None);
                }
                let call = question.each(false, |r: SpecVerdicts| {
                    let named = |v: SpecVerdict| (v.n.to_string(), v);
                    r.items.into_iter().map(named).collect()
                });
                let answers = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return (chunk, nothing(), None),
                };
                let found = answers.found.into_iter();
                let items = found.map(|(i, v)| SpecVerdict {
                    n: i as u32 + 1,
                    ..v
                });
                let v = SpecVerdicts {
                    items: items.collect(),
                };
                if v.items.len() == chunk.len() {
                    let _ = self.store.put_cached_result(project, &item, &fp, &json!(v));
                }
                let none = usize::from(v.items.is_empty());
                tracker.batch_done(1 - none, none);
                (chunk, v, answers.error)
            })
            .buffer_unordered(3)
            .collect()
            .await;
        if tracker.cancelled() {
            return Err(crate::analyzer::Cancelled.into());
        }

        // without an AI answer the similarity decides
        let (matched, _) = self.sim_thresholds();
        let (covered_at, partial_at) = if vecs.embedded() {
            (matched + 0.08, matched)
        } else {
            (0.55, 0.3)
        };
        let mut verdicts: HashMap<usize, (String, Vec<String>, String, &'static str)> =
            HashMap::new();
        let mut why = None;
        for (chunk, v, e) in answers {
            why = why.or(e);
            for a in v.items {
                let Some(i) = (a.n as usize).checked_sub(1).and_then(|k| chunk.get(k)) else {
                    continue;
                };
                let allowed: Vec<&str> = nearest[*i]
                    .iter()
                    .map(|(s, _)| stories[*s].key.as_str())
                    .collect();
                let keys: Vec<String> = a
                    .stories
                    .iter()
                    .map(|k| jira_key(k))
                    .filter(|k| allowed.contains(&k.as_str()))
                    .collect();
                let mut verdict = a.verdict.trim().to_lowercase().replace([' ', '-'], "_");
                if !matches!(
                    verdict.as_str(),
                    "covered" | "partial" | "missing" | "not_requirement"
                ) {
                    continue;
                }
                // "covered" with no real story is not covered
                if matches!(verdict.as_str(), "covered" | "partial") && keys.is_empty() {
                    verdict = "missing".into();
                }
                verdicts.insert(*i, (verdict, keys, clip(a.missing.trim(), 300), "ai"));
            }
        }
        let failed = ask.iter().filter(|i| !verdicts.contains_key(i)).count();
        let mut out: Vec<Value> = Vec::with_capacity(n);
        for (i, r) in items.iter().enumerate() {
            let mut r = r.clone();
            if r["ignored"] == true {
                out.push(r);
                continue;
            }
            let (status, keys, missing, how) = verdicts.remove(&i).unwrap_or_else(|| {
                let best = nearest[i].first();
                match best {
                    Some((s, sim)) if *sim >= covered_at => (
                        "covered".into(),
                        vec![stories[*s].key.clone()],
                        String::new(),
                        "similarity",
                    ),
                    Some((s, sim)) if *sim >= partial_at => (
                        "partial".into(),
                        vec![stories[*s].key.clone()],
                        String::new(),
                        "similarity",
                    ),
                    _ => ("missing".into(), vec![], String::new(), "similarity"),
                }
            });
            let story_rows: Vec<Value> = keys
                .iter()
                .filter_map(|k| stories.iter().find(|s| &s.key == k))
                .map(|s| json!({"key": s.key, "summary": s.summary, "status": s.status, "done": s.done}))
                .collect();
            let mut test_keys: Vec<String> = keys
                .iter()
                .flat_map(|k| cov.get(k).into_iter().flatten().map(|t| t.key.clone()))
                .collect();
            test_keys.sort();
            test_keys.dedup();
            r["status"] = json!(status);
            r["stories"] = json!(story_rows);
            r["tests"] = json!(test_keys);
            r["missing"] = json!(missing);
            r["how"] = json!(how);
            out.push(r);
        }
        let mut notes: Vec<String> = Vec::new();
        if failed > 0 {
            notes.push(format!(
                "The AI could not check {failed} requirement{}: they were judged by similarity only.",
                if failed == 1 { "" } else { "s" }
            ));
            if let Some(e) = why {
                notes.push(format!("Reason: {e:#}"));
            }
        }
        let with_embeddings = vecs.embedded();
        let stories_n = stories.len();
        self.update_spec(project, doc_id, move |d| {
            d["requirements"] = json!(out);
            d["checked_at"] = json!(crate::dates::stamp_exact());
            d["with_embeddings"] = json!(with_embeddings);
            d["stories"] = json!(stories_n);
            d["check_notes"] = json!(notes);
        })
    }

    /// Send requirements of a document to Missing stories as one gap, for the AI to draft.
    pub fn spec_to_gap(&self, project: &str, doc_id: &str, ids: &[String]) -> Result<Value> {
        if ids.is_empty() || ids.len() > 20 {
            bail!("pick 1-20 requirements");
        }
        let doc = self
            .spec_docs(project)?
            .into_iter()
            .find(|d| d["id"] == doc_id)
            .ok_or_else(|| anyhow!("no document {doc_id}"))?;
        let name = doc["name"].as_str().unwrap_or("").to_string();
        let picked: Vec<Value> = ids
            .iter()
            .map(|id| {
                doc["requirements"]
                    .as_array()
                    .and_then(|a| a.iter().find(|r| r["id"] == id.as_str()).cloned())
                    .ok_or_else(|| anyhow!("no requirement {id}"))
            })
            .collect::<Result<_>>()?;
        let gap = self.add_spec_gap(project, doc_id, &name, &picked)?;
        let gid = gap["id"].clone();
        self.update_spec(project, doc_id, |d| {
            for r in d["requirements"].as_array_mut().into_iter().flatten() {
                if ids.iter().any(|i| r["id"] == i.as_str()) {
                    r["gap"] = gid.clone();
                }
            }
        })?;
        Ok(gap)
    }

    /// A story created from requirements covers them: shown at once, before the next check.
    pub(crate) fn spec_story_created(&self, project: &str, gap: &Value, key: &str, summary: &str) {
        let Some(doc_id) = gap["spec_doc"].as_str() else {
            return;
        };
        let ids: Vec<&str> = gap["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["kind"] == "spec")
            .filter_map(|e| e["key"].as_str())
            .collect();
        let r = self.update_spec(project, doc_id, |d| {
            for r in d["requirements"].as_array_mut().into_iter().flatten() {
                if ids.iter().any(|i| r["id"] == *i) {
                    covered_by(r, key, summary);
                }
            }
        });
        if let Err(e) = r {
            tracing::warn!("specification not updated after creating {key}: {e:#}");
        }
    }

    /// Every document's requirements as an Excel workbook: requirement → stories → tests.
    pub fn specs_xlsx(&self, project: &str) -> Result<Vec<u8>> {
        use crate::traceability::{sheet, text, Cell};
        let docs = self.spec_docs(project)?;
        if docs.is_empty() {
            bail!("upload a specification first");
        }
        let browse = (!self.s.demo_mode && !self.s.jira_base_url.is_empty())
            .then_some(self.s.jira_base_url.as_str());
        let label = |r: &Value| -> &str {
            if r["ignored"] == true {
                return "Ignored";
            }
            match r["status"].as_str().unwrap_or("") {
                "covered" => "Covered",
                "partial" => "Partly covered",
                "missing" => "Not covered",
                "not_requirement" => "Not a requirement",
                _ => "Not checked",
            }
        };
        let keys = |v: &Value| -> String {
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().or(x["key"].as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut summary: Vec<Vec<Cell>> = Vec::new();
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        let mut drafts = crate::specplan::PlanRows::default();
        for d in &docs {
            let plan = self.spec_plan(project, d["id"].as_str().unwrap_or(""))?;
            plan.rows(d["name"].as_str().unwrap_or(""), &mut drafts);
            let c = &d["counts"];
            let num = |f: &str| Cell::Num(c[f].as_u64().unwrap_or(0) as f64);
            summary.push(vec![
                text(d["name"].as_str().unwrap_or("")),
                num("requirements"),
                num("covered"),
                num("partial"),
                num("missing"),
                num("untested"),
                num("not_requirement"),
                num("ignored"),
                num("unchecked"),
                text(
                    d["checked_at"]
                        .as_str()
                        .map(|t| t.chars().take(10).collect::<String>())
                        .unwrap_or_default(),
                ),
            ]);
            for r in d["requirements"].as_array().into_iter().flatten() {
                let stories: Vec<String> = r["stories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s["key"].as_str().map(String::from))
                    .collect();
                rows.push(vec![
                    text(d["name"].as_str().unwrap_or("")),
                    text(r["id"].as_str().unwrap_or("")),
                    text(r["section"].as_str().unwrap_or("")),
                    text(r["text"].as_str().unwrap_or("")),
                    text(label(r)),
                    match (stories.len(), browse) {
                        (1, Some(_)) => Cell::Key(stories[0].clone()),
                        _ => text(stories.join(", ")),
                    },
                    text(keys(&r["tests"])),
                    text(r["missing"].as_str().unwrap_or("")),
                    text(match r["how"].as_str().unwrap_or("") {
                        "ai" => "AI",
                        "similarity" => "Similarity",
                        "created" => "Story created",
                        _ => "",
                    }),
                    text(plan.of_requirement(r["id"].as_str().unwrap_or(""))),
                ]);
            }
        }
        let mut wb = rust_xlsxwriter::Workbook::new();
        sheet(
            &mut wb,
            "Summary",
            &[
                ("Document", 40.0),
                ("Requirements", 13.0),
                ("Covered", 10.0),
                ("Partly covered", 14.0),
                ("Not covered", 12.0),
                ("Covered, no test", 15.0),
                ("Not a requirement", 16.0),
                ("Ignored", 9.0),
                ("Not checked", 12.0),
                ("Checked", 12.0),
            ],
            &summary,
            None,
        )?;
        sheet(
            &mut wb,
            "Requirements",
            &[
                ("Document", 24.0),
                ("ID", 12.0),
                ("Section", 24.0),
                ("Requirement", 60.0),
                ("Status", 15.0),
                ("Stories", 16.0),
                ("Tests", 16.0),
                ("Not described by a story", 40.0),
                ("Judged by", 12.0),
                ("Stories and tests drafted from it", 50.0),
            ],
            &rows,
            browse,
        )?;
        if !drafts.stories.is_empty() {
            sheet(
                &mut wb,
                "Stories from the documents",
                &[
                    ("Document", 24.0),
                    ("Status", 12.0),
                    ("Jira", 12.0),
                    ("Epic", 24.0),
                    ("Story", 40.0),
                    ("User story", 50.0),
                    ("Requirements", 16.0),
                    ("Acceptance criteria", 70.0),
                    ("Open questions", 40.0),
                ],
                &drafts.stories,
                browse,
            )?;
        }
        if !drafts.tests.is_empty() {
            sheet(
                &mut wb,
                "Tests from the documents",
                &[
                    ("Document", 24.0),
                    ("Status", 12.0),
                    ("Jira", 12.0),
                    ("Kind", 12.0),
                    ("Test", 40.0),
                    ("Stories", 34.0),
                    ("Requirements", 16.0),
                    ("Type", 12.0),
                    ("Technique", 24.0),
                    ("Priority", 10.0),
                    ("Smoke test", 11.0),
                    ("Preconditions", 34.0),
                    ("Steps", 70.0),
                    ("Test sets", 34.0),
                ],
                &drafts.tests,
                browse,
            )?;
        }
        Ok(wb.save_to_buffer()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_requirements_in_text() {
        let text = "1 Introduction\nThis document describes the shop.\n\n\
3.2 Password reset\n3.2.1 The system shall send a reset link by email. The link\nshall expire after 24 hours.\n\
REQ-014: Orders over 500 EUR need a manager's approval.\n\
The checkout shall accept:\n- credit cards\n- PayPal\n\
Sistem kullanıcı verilerini talep üzerine silmelidir.\n";
        let reqs = requirements(&text_blocks(text));
        let t: Vec<(&str, &str)> = reqs
            .iter()
            .map(|r| (r.id.as_str(), r.text.as_str()))
            .collect();
        assert_eq!(t[0].0, "3.2.1");
        assert!(t[0].1.contains("24 hours"), "{t:?}");
        assert_eq!(reqs[0].section, "3.2 Password reset");
        assert_eq!(t[1].0, "REQ-014");
        assert!(
            t[2].1.contains("credit cards") && t[2].1.contains("PayPal"),
            "{t:?}"
        );
        assert!(t[3].1.contains("silmelidir"));
        assert_eq!(reqs.len(), 4, "{t:?}");
        assert!(!t.iter().any(|(_, x)| x.contains("This document")));
        assert_eq!(reqs[3].section, "3.2 Password reset");
        let r = requirements(&text_blocks("2 Payments\nThe shop shall accept PayPal.\n"));
        assert_eq!(r[0].section, "2 Payments");
    }

    #[test]
    fn splits_sentences() {
        let s = sentences(
            "The app shall log in. E.g. users. It must lock after 5 tries. See 3.2. Done",
        );
        assert_eq!(s.len(), 4, "{s:?}");
        assert_eq!(s[1], "E.g. users.");
        assert!(s[2].starts_with("It must"));
    }

    #[test]
    fn reads_kinds() {
        assert_eq!(kind_of("Spec v2.DOCX"), Some("word"));
        assert_eq!(kind_of("reqs.xlsx"), Some("excel"));
        assert_eq!(kind_of("a.pdf"), Some("pdf"));
        assert_eq!(kind_of("a.exe"), None);
        assert!(extract("x.docx", b"not a zip").is_err());
    }
}
