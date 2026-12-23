//! Specification documents → stories traceability.
//!
//! 1. Upload: a PDF, Word (.docx), Excel (.xlsx/.xls/.ods), CSV or text file. Its text is read here
//!    and the requirements are picked out by rule, not by AI (`specread`): numbered or ID'd
//!    requirements ("REQ-012", "3.2.1 The system shall …"), sentences with "shall / must / should /
//!    -malıdır …", or the rows of a requirements table. The file itself is not kept, only the
//!    requirements and what was left out. A new version is compared with the one before
//!    (`specdoc`), and requirements can be changed by hand.
//! 2. Check: each requirement is compared with the project's stories (embeddings, else shared
//!    words) and the AI judges, for the nearest stories only, whether they describe it fully,
//!    partly or not at all. The tests of the covering stories are listed, so the matrix reads
//!    requirement → story → test.
//! 3. A requirement no story describes can be sent to Missing stories, where the AI drafts the story
//!    from the requirement's text and the user reviews it before anything is created in Jira.
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use futures::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{Entries, Learned};
use crate::ai_work::Work;
use crate::analyzer::{clip, coverage_map, fingerprint, wait_cancelled, Analyzer};
use crate::answer::jira_key;
use crate::embed::issue_text;
use crate::models::Issue;
use crate::progress::{Stage, Tracker};
use crate::specdoc::{change, merge, put_changes, similar, HandChange, Merged};
use crate::specread::{extract, kind_of, requirements, Block, KINDS};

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
pub(crate) const REQS_PER_CALL: usize = 20;
const CANDIDATES: usize = 4;
/// Limits: documents per project, upload size, requirements per document.
pub const MAX_DOCS: usize = 10;
pub const MAX_UPLOAD: usize = 30 * 1024 * 1024;
const MAX_REQS: usize = 1500;
/// Pieces of a document that were left out: how many are kept to look at.
const MAX_LEFT: usize = 400;

/// Where a document that is read goes.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Into {
    /// Over the one with the same name
    #[default]
    SameName,
    /// Like `SameName`; when another document has mostly the same requirements, nothing is saved
    /// and the answer names it
    Ask,
    /// Over this document
    Version(String),
    /// A document of its own
    New,
}

/// A document as it was read.
struct Read<'a> {
    name: &'a str,
    kind: &'a str,
    size: usize,
    blocks: &'a [Block],
    source: Value,
}

/// What the user says about requirements.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Verdict {
    pub ids: Vec<String>,
    pub ignored: Option<bool>,
    /// covered, partial, missing or not_requirement; "auto": what the check said
    pub status: Option<String>,
    pub stories: Vec<String>,
    pub missing: String,
}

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

/// What a check says about a requirement.
const RESULT: [&str; 5] = ["status", "stories", "tests", "missing", "how"];

fn setting_key(project: &str) -> String {
    format!("specs:{project}")
}

fn story_row(s: &Issue) -> Value {
    json!({"key": s.key, "summary": s.summary, "status": s.status, "done": s.done})
}

fn story_keys(r: &Value) -> Vec<String> {
    let all = r["stories"].as_array().into_iter().flatten();
    all.filter_map(|s| s["key"].as_str())
        .map(String::from)
        .collect()
}

/// A story just created describes this requirement.
pub(crate) fn covered_by(r: &mut Value, key: &str, summary: &str) {
    let mut stories = r["stories"].as_array().cloned().unwrap_or_default();
    stories.retain(|s| s["key"] != key);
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
    let sections: HashSet<&str> = reqs.iter().filter_map(|r| r["section"].as_str()).collect();
    doc["sections"] = json!(sections.iter().filter(|s| !s.is_empty()).count());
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

/// Why a document has no requirements, in words the user can act on.
fn nothing_found(read: &Read) -> String {
    let texts = read.blocks.iter().filter(|b| match b {
        Block::Heading(t) | Block::Level(_, t) => !t.is_empty(),
        _ => true,
    });
    let (name, n) = (read.name, texts.count());
    let sheet = matches!(read.kind, "excel" | "csv");
    let asks = |b: &Block| matches!(b, Block::Left(t, _) if crate::specread::asks(t));
    if read.blocks.iter().any(asks) {
        return format!("No requirements were found in {name}. The only text with shall, must or should is in a table of revisions or terms, or is marked as deleted or as information.");
    }
    match (n, sheet) {
        (0, true) => format!("No requirements were found in {name}: its sheets are empty."),
        (0, false) => format!("No requirements were found in {name}: it has no text. A scanned document has to go through text recognition (OCR) first."),
        (_, true) => format!("No requirements were found in {name}. It was read, but no row contains shall, must or should, and no column is named Requirement. Rename the column that contains the requirements to Requirement and upload the file again."),
        (_, false) => format!("No requirements were found in {name}. It was read, but no sentence contains shall, must or should, and no item has a requirement ID such as REQ-012."),
    }
}

impl Analyzer {
    pub(crate) fn spec_docs(&self, project: &str) -> Result<Vec<Value>> {
        Ok(self
            .store
            .get_setting(&setting_key(project))?
            .and_then(|v| v["docs"].as_array().cloned())
            .unwrap_or_default())
    }

    /// Change the documents from what they are now, in one step: nothing that is changed meanwhile,
    /// by a check or on the page, is lost.
    fn change_specs<R>(
        &self,
        project: &str,
        f: impl FnOnce(&mut Vec<Value>) -> Result<R>,
    ) -> Result<R> {
        let mut out = None;
        self.store.change_setting(&setting_key(project), |old| {
            let docs = old.and_then(|v| v["docs"].as_array().cloned());
            let mut docs = docs.unwrap_or_default();
            out = Some(f(&mut docs)?);
            Ok(json!({ "docs": docs }))
        })?;
        out.ok_or_else(|| anyhow!("the specification was not saved"))
    }

    /// Change one saved document.
    pub(crate) fn update_spec(
        &self,
        project: &str,
        doc: &str,
        f: impl FnOnce(&mut Value),
    ) -> Result<Value> {
        self.try_update_spec(project, doc, |d| {
            f(d);
            Ok(())
        })
    }

    fn try_update_spec(
        &self,
        project: &str,
        doc: &str,
        f: impl FnOnce(&mut Value) -> Result<()>,
    ) -> Result<Value> {
        self.change_specs(project, |docs| {
            let d = docs.iter_mut().find(|d| d["id"] == doc);
            let d = d.ok_or_else(|| anyhow!("no document {doc}"))?;
            f(d)?;
            recount(d);
            Ok(d.clone())
        })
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

    /// Read a document and save its requirements (not the file). A document with the same name is
    /// a new version of it.
    pub fn add_spec(&self, project: &str, name: &str, bytes: &[u8]) -> Result<Value> {
        self.add_spec_to(project, name, bytes, Into::SameName)
    }

    pub fn add_spec_to(&self, project: &str, name: &str, bytes: &[u8], to: Into) -> Result<Value> {
        let name = clip(name.trim().rsplit(['/', '\\']).next().unwrap_or(""), 200);
        let kind = kind_of(&name).ok_or_else(|| anyhow!(KINDS))?;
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
        let read = Read {
            name: &name,
            kind,
            size: bytes.len(),
            blocks: &blocks,
            source: Value::Null,
        };
        self.save_spec(project, id, read, to)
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
        let read = Read {
            name: &name,
            kind: "confluence",
            size,
            blocks: &blocks,
            source,
        };
        self.save_spec(project, id, read, Into::SameName)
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

    /// Save a document's requirements, over the version before when there is one: what did not
    /// change keeps its number, stories and result.
    fn save_spec(&self, project: &str, id: String, read: Read, to: Into) -> Result<Value> {
        let reading = requirements(read.blocks);
        let mut reqs = reading.reqs;
        let mut notes: Vec<String> = Vec::new();
        if reqs.is_empty() {
            bail!(nothing_found(&read));
        }
        if reqs.len() > MAX_REQS {
            notes.push(format!(
                "{} requirements found; the first {MAX_REQS} are kept.",
                reqs.len()
            ));
            reqs.truncate(MAX_REQS);
        }
        if read.source["more"] == true {
            notes.push(format!(
                "There are more pages below this one: the first {} are read.",
                crate::confluence::MOST_PAGES
            ));
        }
        let left_total = reading.left.len();
        let left: Vec<Value> = reading
            .left
            .iter()
            .take(MAX_LEFT)
            .map(|l| json!(l))
            .collect();
        let mut renamed = HashMap::new();
        let doc = self.change_specs(project, |docs| {
            let there = |docs: &[Value], id: &str| docs.iter().position(|d| d["id"] == id);
            let by_name = |d: &Value| {
                let name = d["name"].as_str().unwrap_or("");
                read.source.is_null() && d["source"].is_null() && name.eq_ignore_ascii_case(read.name)
            };
            // a document that got another name with a new version is found by the name it has now
            let mut at = docs.iter().position(by_name);
            if !read.source.is_null() {
                at = there(docs, &id);
            }
            match &to {
                Into::Version(id) => {
                    at = Some(there(docs, id).ok_or_else(|| anyhow!("no document {id}"))?);
                }
                Into::New => at = None,
                Into::Ask if at.is_none() => {
                    if let Some((d, same)) = similar(docs, &reqs) {
                        return Ok(json!({"similar": {
                            "id": d["id"], "name": d["name"], "same": same,
                            "requirements": reqs.len(), "before": d["counts"]["requirements"],
                        }}));
                    }
                }
                _ => {}
            }
            let old = at.map(|i| docs.remove(i));
            if old.is_none() && docs.len() >= MAX_DOCS {
                bail!("at most {MAX_DOCS} documents per project: remove one first");
            }
            let id = match &old {
                Some(o) => o["id"].as_str().unwrap_or("").to_string(),
                None => {
                    let used = |id: &String| docs.iter().any(|d| d["id"] == id.as_str());
                    let mut free = id.clone();
                    let mut n = 2;
                    while used(&free) {
                        (free, n) = (format!("{id}-{n}"), n + 1);
                    }
                    free
                }
            };
            let old = old.unwrap_or(Value::Null);
            let mut merged: Merged = merge(&old, reqs);
            let mut doc = json!({
                "id": id, "name": read.name, "kind": read.kind, "size": read.size,
                "source": read.source, "uploaded_at": crate::dates::stamp_exact(),
                "requirements": merged.requirements, "hand": merged.hand, "last": merged.last,
                "left": left, "left_total": left_total,
                "checked_at": old["checked_at"], "check_notes": [],
                "stories": old["stories"], "with_embeddings": old["with_embeddings"],
            });
            if !old.is_null() {
                put_changes(&mut doc, &old, &mut merged);
                if merged.changes.is_empty() {
                    notes.push("The requirements are the same as when it was last read.".into());
                }
                if merged.lost > 0 {
                    notes.push(format!(
                        "{} of your changes could not be made again: the text they were made from is not in this version.",
                        merged.lost
                    ));
                }
            }
            doc["notes"] = json!(notes);
            recount(&mut doc);
            renamed = std::mem::take(&mut merged.renamed);
            docs.insert(0, doc.clone());
            Ok(doc)
        })?;
        if let Some(id) = doc["id"].as_str() {
            self.follow_requirements(project, id, &renamed)?;
        }
        Ok(doc)
    }

    /// Edit, split, merge or add requirements by hand, or put back what the document says.
    pub fn change_spec_reqs(&self, project: &str, doc: &str, b: &HandChange) -> Result<Value> {
        let mut now = HashMap::new();
        let d = self.try_update_spec(project, doc, |d| {
            now = change(d, b, MAX_REQS)?;
            Ok(())
        })?;
        self.follow_requirements(project, doc, &now)?;
        Ok(d)
    }

    /// The stories a requirement can be put to, newest first.
    pub async fn spec_stories(&self, project: &str) -> Result<Value> {
        let all = Self::project_stories(self.fetch_all(project).await?.all());
        let mut rows: Vec<Value> = all.iter().map(story_row).collect();
        rows.reverse();
        Ok(json!(rows))
    }

    /// What the user says about requirements: left out of the counts, or how the stories cover
    /// them. A check does not change it, only another text of the requirement does.
    pub async fn judge_spec_reqs(&self, project: &str, doc: &str, b: &Verdict) -> Result<Value> {
        let status = b.status.as_deref();
        let known = ["covered", "partial", "missing", "not_requirement", "auto"];
        if status.is_some_and(|s| !known.contains(&s)) {
            bail!("the verdict is covered, partial, missing or not_requirement");
        }
        if b.ids.is_empty() || (b.ignored.is_none() && status.is_none()) {
            bail!("pick a requirement");
        }
        let has_stories = matches!(status, Some("covered" | "partial"));
        let keys: Vec<String> = b.stories.iter().map(|k| jira_key(k)).collect();
        if has_stories && keys.is_empty() {
            bail!("pick the story that covers it");
        }
        let (mut stories, mut tests): (Vec<Value>, Vec<String>) = (vec![], vec![]);
        if has_stories {
            let fetched = self.fetch_all(project).await?;
            let all = fetched.all();
            let cov = coverage_map(&all, &fetched.tests);
            for k in &keys {
                let s = all.iter().find(|s| &s.key == k);
                let s = s.ok_or_else(|| anyhow!("no story {k} in {project}"))?;
                stories.push(story_row(s));
                tests.extend(cov.get(k).into_iter().flatten().map(|t| t.key.clone()));
            }
            tests.sort();
            tests.dedup();
        }
        self.try_update_spec(project, doc, |d| {
            let all = d["requirements"].as_array_mut().into_iter().flatten();
            let mut found = 0;
            for r in all.filter(|r| b.ids.iter().any(|i| r["id"] == i.as_str())) {
                found += 1;
                if let Some(i) = b.ignored {
                    r["ignored"] = json!(i);
                }
                let Some(status) = status else { continue };
                if status == "auto" {
                    if r["how"] == "manual" {
                        let before = r["ai"].take();
                        for f in RESULT {
                            r[f] = before[f].clone();
                        }
                        if r["status"].is_null() {
                            r["status"] = json!("unchecked");
                        }
                    }
                    continue;
                }
                if r["how"] != "manual" {
                    r["ai"] = RESULT
                        .iter()
                        .map(|f| (f.to_string(), r[*f].clone()))
                        .collect();
                }
                r["status"] = json!(status);
                r["stories"] = json!(stories);
                r["tests"] = json!(tests);
                r["missing"] = match status {
                    "partial" => json!(clip(b.missing.trim(), 300)),
                    _ => json!(""),
                };
                r["how"] = json!("manual");
            }
            if found < b.ids.len() {
                bail!("no requirement {}", b.ids.join(", "));
            }
            Ok(())
        })
    }

    pub fn remove_spec(&self, project: &str, doc: &str) -> Result<()> {
        self.change_specs(project, |docs| {
            let n = docs.len();
            docs.retain(|d| d["id"] != doc);
            if docs.len() == n {
                bail!("no document {doc}");
            }
            Ok(())
        })?;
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
        self.try_update_spec(project, doc, |d| {
            let mut all = d["requirements"].as_array_mut().into_iter().flatten();
            let r = all.find(|r| r["id"] == req);
            let r = r.ok_or_else(|| anyhow!("no requirement {req}"))?;
            r["ignored"] = json!(ignored);
            Ok(())
        })
    }

    /// Check the requirements of a document against the project's stories. `open`: only those
    /// that are not checked yet, such as the changed ones of a new version. What the user decided
    /// stays, and so does a story that was created from the requirement as it is now.
    pub async fn check_spec(
        &self,
        project: &str,
        doc_id: &str,
        open: bool,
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
        let fetched_tests: HashSet<&str> = tests.iter().map(|t| t.key.as_str()).collect();
        let plan = self.spec_plan(project, doc_id)?;
        let all: Vec<Value> = doc["requirements"].as_array().cloned().unwrap_or_default();
        let items: Vec<Value> = all
            .into_iter()
            .filter(|r| r["ignored"] != true && (!open || r["status"] == "unchecked"))
            .collect();
        let settled = |r: &Value| {
            let there = |k: &String| reqs.iter().any(|s| &s.key == k);
            r["how"] == "manual" || (r["how"] == "created" && story_keys(r).iter().any(there))
        };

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
                // stories known to belong to it come first: found before, or made from it
                let mut mine = story_keys(&items[i]);
                mine.extend(plan.made_from(items[i]["id"].as_str().unwrap_or("")));
                let known = |s: usize| mine.contains(&stories[s].key);
                let mut v: Vec<(usize, f32)> = (0..stories.len())
                    .map(|s| (s, vecs.sim(i, n + s)))
                    .filter(|(s, sim)| *sim > 0.0 || known(*s))
                    .collect();
                v.sort_by(|a, b| known(b.0).cmp(&known(a.0)).then(b.1.total_cmp(&a.1)));
                let first = v.iter().take_while(|(s, _)| known(*s)).count();
                v.truncate(CANDIDATES.max(first.min(CANDIDATES) + 2));
                v
            })
            .collect();

        // the AI judges each requirement with its nearest stories; ones with no similar story at
        // all are not sent
        let ask: Vec<usize> = (0..n)
            .filter(|i| !settled(&items[*i]) && !nearest[*i].is_empty())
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
                            1500,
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
                    learned,
                    stop: &stop,
                };
                let user = question.whole() + "\n";
                let fp =
                    self.fingerprint(Work::Analysis, &format!("{SPECS_VERSION}{system}"), &user);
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
            .buffer_unordered(self.s.ai_concurrency.max(1))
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
        let tests_of = |keys: &[String]| -> Vec<String> {
            let all = keys.iter().flat_map(|k| cov.get(k).into_iter().flatten());
            let mut out: Vec<String> = all.map(|t| t.key.clone()).collect();
            out.sort();
            out.dedup();
            out
        };
        let rows_of = |keys: &[String]| -> Vec<Value> {
            let found = keys
                .iter()
                .filter_map(|k| reqs.iter().find(|s| &s.key == k));
            found.map(story_row).collect()
        };
        // by the id and the text that was judged: the document can have changed meanwhile
        let mut results: HashMap<(String, String), Value> = HashMap::new();
        for (i, r) in items.iter().enumerate() {
            let settled = settled(r);
            let (status, keys, missing, how) = match verdicts.remove(&i) {
                Some(v) => v,
                None if settled => (
                    r["status"].as_str().unwrap_or("covered").to_string(),
                    story_keys(r),
                    r["missing"].as_str().unwrap_or("").to_string(),
                    if r["how"] == "manual" {
                        "manual"
                    } else {
                        "created"
                    },
                ),
                None => match nearest[i].iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
                    Some((s, sim)) if *sim >= partial_at => (
                        if *sim >= covered_at {
                            "covered"
                        } else {
                            "partial"
                        }
                        .to_string(),
                        vec![stories[*s].key.clone()],
                        String::new(),
                        "similarity",
                    ),
                    _ => ("missing".into(), vec![], String::new(), "similarity"),
                },
            };
            let mut tests = tests_of(&keys);
            if settled {
                // tests made from the requirement are linked to its story
                let mine = r["tests"].as_array().into_iter().flatten();
                let known = mine.filter_map(|t| t.as_str()).map(String::from);
                let known: Vec<String> = known.filter(|t| !tests.contains(t)).collect();
                let there = |k: &String| fetched_tests.contains(k.as_str());
                tests.extend(known.into_iter().filter(there));
            }
            let name = |f: &str| r[f].as_str().unwrap_or("").to_string();
            results.insert(
                (name("id"), name("text")),
                json!({
                    "status": status, "stories": rows_of(&keys), "tests": tests,
                    "missing": missing, "how": how,
                }),
            );
        }
        let mut notes: Vec<String> = Vec::new();
        if failed > 0 {
            notes.push(format!(
                "The AI could not check {failed} requirement{}: they were rated by text similarity only.",
                if failed == 1 { "" } else { "s" }
            ));
            if let Some(e) = why {
                notes.push(format!("Reason: {e:#}"));
            }
        }
        let with_embeddings = vecs.embedded();
        let stories_n = stories.len();
        self.update_spec(project, doc_id, move |d| {
            for r in d["requirements"].as_array_mut().into_iter().flatten() {
                let name = |f: &str| r[f].as_str().unwrap_or("").to_string();
                let new = results.remove(&(name("id"), name("text")));
                // decided on the page while the check ran
                let decided =
                    r["how"] == "manual" && new.as_ref().is_some_and(|v| v["how"] != "manual");
                if let Some(Value::Object(v)) = new.filter(|_| !decided) {
                    for (f, x) in v {
                        r[f.as_str()] = x;
                    }
                }
            }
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
        let Some(doc_id) = gap["spec_doc"]
            .as_str()
            .filter(|d| *d != crate::stories::PROJECT_NEEDS)
        else {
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
