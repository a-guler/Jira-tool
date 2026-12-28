//! Project knowledge shared with the team as a file: you export it, post it where your team keeps
//! things (a chat, an email, a shared folder) and a colleague imports it. Nothing is written to
//! Jira. An import merges three ways (the version you both come from, yours, theirs), so what you
//! added stays and their changes and removals reach you. Each file lists the fingerprints of the
//! versions it comes from; the newest one the importer has exported or imported too is the version
//! both come from. With none in common (a first file, or one from an older app) nothing of yours
//! is removed and, where you both have an entry, yours is kept.
use std::collections::HashMap;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::analyzer::{fingerprint, Analyzer};
use crate::knowledge::{BRIEF_FIELDS, MAX_ITEMS};
use crate::repository::{Change, Folders, Tree};
use crate::store::now;

pub const FORMAT: &str = "jira-test-assistant-knowledge";
/// Version 2 adds who exported the file, its fingerprint and the versions it comes from. The
/// knowledge stays at the top of the file as in version 1, so older apps still import it.
pub const VERSION: u64 = 2;
/// The versions kept per project (exported or imported, newest first) to find the one a file and
/// yours both come from.
pub const MAX_SNAPSHOTS: usize = 20;
/// The lists of the knowledge, as in the file.
pub const LISTS: &[&str] = &[
    "glossary",
    "rules",
    "test_rules",
    "story_rules",
    "application",
    "out_of_scope",
    "environment",
    "answers",
];

fn state_key(project: &str) -> String {
    format!("knowledge-exchange:{project}")
}

/// The same value with every object's keys in order (Jira may give them back in another order).
fn canon(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.clone(), canon(&m[k])))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(canon).collect()),
        x => x.clone(),
    }
}

/// A fingerprint of the knowledge, whatever the order of keys.
pub fn hash(k: &Value) -> String {
    let mut k = k.clone();
    // a list added later: without entries, the version is the one older apps know
    if let Some(o) = k.as_object_mut() {
        if o.get("application").is_some_and(|a| *a == json!([])) {
            o.remove("application");
        }
    }
    fingerprint(&[&canon(&k).to_string()])
}

/// One entry's identity in its list: the glossary term, the answer's id, else the text.
fn ident(list: &str, x: &Value) -> Option<String> {
    match list {
        "glossary" => x["term"].as_str().map(|t| t.trim().to_lowercase()),
        "answers" => x["id"].as_str().map(String::from),
        _ => x["text"].as_str().map(|t| t.trim().to_lowercase()),
    }
    .filter(|s| !s.is_empty())
}

fn valid(list: &str, x: &Value) -> bool {
    match list {
        "glossary" => x["term"].is_string() && x["meaning"].is_string(),
        "answers" => x["id"].is_string() && x["question"].is_string() && x["answer"].is_string(),
        _ => x["text"].is_string(),
    }
}

/// The shareable part of the knowledge in one shape: every brief field (null when the AI's is
/// used) and every list, without entries that are not well formed.
pub fn normal(k: &Value) -> Value {
    let mut brief = serde_json::Map::new();
    for f in BRIEF_FIELDS {
        let v = &k["brief"][*f];
        let ok = if *f == "summary" {
            v.is_string()
        } else {
            v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
        };
        brief.insert(f.to_string(), if ok { v.clone() } else { Value::Null });
    }
    let mut out = serde_json::Map::new();
    out.insert("brief".into(), Value::Object(brief));
    for list in LISTS {
        let items: Vec<Value> = k[*list]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|x| valid(list, x) && ident(list, x).is_some())
            .cloned()
            .collect();
        out.insert(list.to_string(), json!(items));
    }
    Value::Object(out)
}

/// How many entries: brief fields of your own and list entries.
pub fn entries(k: &Value) -> usize {
    BRIEF_FIELDS
        .iter()
        .filter(|f| !k["brief"][**f].is_null())
        .count()
        + LISTS
            .iter()
            .map(|l| k[*l].as_array().map_or(0, Vec::len))
            .sum::<usize>()
}

/// How an entry reads in a preview: its name (term, question or text) and what it says.
fn label(list: &str, x: &Value) -> (String, String) {
    let s = |k: &str| x[k].as_str().unwrap_or_default().to_string();
    match list {
        "glossary" => (s("term"), s("meaning")),
        "answers" => (s("question"), s("answer")),
        _ => (s("text"), String::new()),
    }
}

/// A brief field's value as text.
fn brief_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; "),
        _ => String::new(),
    }
}

/// What a merge changes in your knowledge.
#[derive(Default, Debug, PartialEq)]
pub struct Merged {
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    /// Changed on both sides: yours is kept.
    pub conflicts: usize,
    /// Each of them: `{what, list, label, mine, theirs}` (list `brief`: label is the field).
    pub details: Vec<Value>,
}

impl Merged {
    pub fn any(&self) -> bool {
        self.added + self.removed + self.changed > 0
    }
    fn note(
        &mut self,
        what: &str,
        list: &str,
        label: &str,
        mine: Option<String>,
        theirs: Option<String>,
    ) {
        match what {
            "added" => self.added += 1,
            "removed" => self.removed += 1,
            "changed" => self.changed += 1,
            _ => self.conflicts += 1,
        }
        self.details.push(
            json!({"what": what, "list": list, "label": label, "mine": mine, "theirs": theirs}),
        );
    }
    fn entry(&mut self, what: &str, list: &str, mine: Option<&Value>, theirs: Option<&Value>) {
        let (name, m) = mine.map(|x| label(list, x)).unzip();
        let (tname, t) = theirs.map(|x| label(list, x)).unzip();
        let name = tname.or(name).unwrap_or_default();
        self.note(what, list, &name, m, t);
    }
    /// The counts, and the details unless `counts_only`.
    pub fn json(&self, counts_only: bool) -> Value {
        let mut v = json!({"added": self.added, "removed": self.removed, "changed": self.changed, "conflicts": self.conflicts});
        if !counts_only {
            v["details"] = json!(self.details);
        }
        v
    }
}

/// Merge their knowledge (`theirs`) into yours, given the version both come from (`base`; None:
/// nothing is removed). An entry is matched by its glossary term, answer id or text. Removed on one
/// side and unchanged on the other: removed. Changed on one side only: that change. Changed on
/// both: yours. Added on either side: kept. With `base` = yours, the result is theirs (replace).
pub fn merge3(base: Option<&Value>, mine: &Value, theirs: &Value) -> (Value, Merged) {
    let mut st = Merged::default();
    let mut out = serde_json::Map::new();
    let mut brief = serde_json::Map::new();
    for f in BRIEF_FIELDS {
        let (m, t) = (&mine["brief"][*f], &theirs["brief"][*f]);
        let b = base.map(|b| &b["brief"][*f]);
        let text = |v: &Value| (!v.is_null()).then(|| brief_text(v));
        let v = if m == t || b == Some(t) || (b.is_none() && t.is_null()) {
            m.clone()
        } else if b == Some(m) || (b.is_none() && m.is_null()) {
            let what = if m.is_null() {
                "added"
            } else if t.is_null() {
                "removed"
            } else {
                "changed"
            };
            st.note(what, "brief", f, text(m), text(t));
            t.clone()
        } else {
            st.note("conflict", "brief", f, text(m), text(t));
            m.clone()
        };
        brief.insert(f.to_string(), v);
    }
    out.insert("brief".into(), Value::Object(brief));
    for list in LISTS {
        let by = |k: Option<&Value>| -> HashMap<String, Value> {
            k.and_then(|k| k[*list].as_array())
                .into_iter()
                .flatten()
                .filter_map(|x| Some((ident(list, x)?, x.clone())))
                .collect()
        };
        let (b, t) = (by(base), by(Some(theirs)));
        let mut items = vec![];
        let mut seen = std::collections::HashSet::new();
        for m in mine[*list].as_array().into_iter().flatten() {
            let Some(id) = ident(list, m) else { continue };
            if !seen.insert(id.clone()) {
                continue;
            }
            match (b.get(&id), t.get(&id)) {
                // they removed it; yours is unchanged since
                (Some(old), None) if old == m => st.entry("removed", list, Some(m), None),
                (_, Some(their)) if their != m => {
                    if b.get(&id) == Some(m) {
                        st.entry("changed", list, Some(m), Some(their));
                        items.push(their.clone());
                    } else if b.get(&id) == Some(their) {
                        items.push(m.clone());
                    } else {
                        st.entry("conflict", list, Some(m), Some(their));
                        items.push(m.clone());
                    }
                }
                _ => items.push(m.clone()),
            }
        }
        for their in theirs[*list].as_array().into_iter().flatten() {
            let Some(id) = ident(list, their) else {
                continue;
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            // you removed it and they did not change it since: it stays removed
            if b.get(&id) == Some(their) {
                continue;
            }
            st.entry("added", list, None, Some(their));
            items.push(their.clone());
        }
        out.insert(list.to_string(), json!(items));
    }
    (Value::Object(out), st)
}

/// A file's knowledge and details, checked.
pub struct File {
    pub knowledge: Value,
    pub info: Value,
    /// The versions it comes from, newest first (its own first).
    pub seen: Vec<String>,
    /// Lists the file has not: the app that wrote it does not know them yet.
    lacks: Vec<&'static str>,
}

impl File {
    /// What to merge into `mine`: a list the file cannot have is no removal.
    fn against(&self, mine: &Value) -> Value {
        let mut k = self.knowledge.clone();
        for l in &self.lacks {
            k[*l] = mine[*l].clone();
        }
        k
    }
}

/// Read a knowledge file (version 1 or 2).
pub fn read_file(file: &Value) -> Result<File> {
    if file["format"] != FORMAT {
        bail!("this is not a project knowledge file");
    }
    let k = normal(file);
    if let Some(l) = LISTS
        .iter()
        .find(|l| k[**l].as_array().map_or(0, Vec::len) > MAX_ITEMS)
    {
        bail!("the file has too many entries in {l} (at most {MAX_ITEMS})");
    }
    let mut seen: Vec<String> = file["seen"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h.as_str().map(String::from))
        .take(MAX_SNAPSHOTS * 2)
        .collect();
    let own = hash(&k);
    if seen.first() != Some(&own) {
        seen.insert(0, own);
    }
    let s = |f: &str| file[f].as_str().unwrap_or_default();
    let info = json!({
        "project": s("project"), "exported_at": s("exported_at"), "exported_by": s("exported_by"),
        "app_version": s("app_version"), "version": file["version"].as_u64().unwrap_or(1),
        "entries": entries(&k),
    });
    Ok(File {
        lacks: LISTS
            .iter()
            .filter(|l| file.get(**l).is_none())
            .copied()
            .collect(),
        knowledge: k,
        info,
        seen,
    })
}

/// Keep a version in the exchange state, newest first, once.
fn remember(ex: &mut Value, k: &Value, how: &str, by: &str) {
    let h = hash(k);
    let mut snaps: Vec<Value> = ex["snapshots"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s["hash"] != h.as_str())
        .collect();
    snaps.insert(
        0,
        json!({"hash": h, "at": now(), "how": how, "by": by, "knowledge": k}),
    );
    snaps.truncate(MAX_SNAPSHOTS);
    ex["snapshots"] = json!(snaps);
}

impl Analyzer {
    /// Your knowledge in the shared shape.
    fn my_shared(&self, project: &str) -> Result<Value> {
        Ok(normal(&self.knowledge_raw(project)?))
    }

    /// What was exported and imported: `{snapshots, exported, imported}`.
    fn exchange(&self, project: &str) -> Value {
        self.store
            .get_setting(&state_key(project))
            .ok()
            .flatten()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    }

    fn put_exchange(&self, project: &str, ex: &Value) -> Result<()> {
        self.store.put_setting(&state_key(project), ex)
    }

    /// For the knowledge page: the last export and import, and whether you have changes that no
    /// file of yours or of a colleague's has.
    pub fn exchange_status(&self, project: &str, mine: &Value) -> Value {
        let ex = self.exchange(project);
        let h = hash(mine);
        let known = ex["snapshots"]
            .as_array()
            .is_some_and(|a| a.iter().any(|s| s["hash"] == h.as_str()));
        json!({
            "exported": ex["exported"], "imported": ex["imported"],
            "entries": entries(mine),
            "unshared": entries(mine) > 0 && !known,
        })
    }

    /// Put the merged knowledge into yours (brief fields and lists; questions and lessons stay).
    fn apply_shared(&self, project: &str, k: &Value) -> Result<()> {
        let mut v = self.knowledge_raw(project)?;
        for f in BRIEF_FIELDS {
            v["brief"][*f] = k["brief"][*f].clone();
        }
        for l in LISTS {
            v[*l] = k[*l].clone();
        }
        self.put_knowledge(project, v)
    }

    /// The knowledge as a file for the team. Who exports it is your name in Jira (read only,
    /// left out when Jira does not answer quickly).
    pub async fn knowledge_file(&self, project: &str) -> Result<Value> {
        let mine = self.my_shared(project)?;
        let by = tokio::time::timeout(Duration::from_secs(5), self.jira.me())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let mut ex = self.exchange(project);
        remember(&mut ex, &mine, "exported", &by);
        let h = hash(&mine);
        ex["exported"] = json!({"at": now(), "hash": h, "entries": entries(&mine), "by": by});
        self.put_exchange(project, &ex)?;
        let seen: Vec<&Value> = ex["snapshots"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| &s["hash"])
            .collect();
        let mut file = json!({
            "format": FORMAT, "version": VERSION, "project": project,
            "exported_at": now(), "exported_by": by, "app_version": env!("CARGO_PKG_VERSION"),
            "hash": h, "seen": seen,
        });
        file["brief"] = mine["brief"].clone();
        for l in LISTS {
            file[*l] = mine[*l].clone();
        }
        let folders = crate::repository::folders(&self.store, project)?;
        if !folders.folders.is_empty() {
            file["test_folders"] = json!(folders.trees(""));
        }
        Ok(file)
    }

    /// The version a file and yours both come from: the newest of the file's that you have too.
    fn common(&self, project: &str, f: &File) -> Option<Value> {
        let ex = self.exchange(project);
        let snaps = ex["snapshots"].as_array()?;
        f.seen.iter().find_map(|h| {
            snaps
                .iter()
                .find(|s| s["hash"] == h.as_str())
                .map(|s| s["knowledge"].clone())
        })
    }

    /// The folders of the test repository in a file, and how many of them and of their tests are
    /// not in yours. Those of another project say nothing here.
    fn shared_folders(&self, project: &str, file: &Value) -> Result<(Vec<Tree>, usize)> {
        let of = file["project"].as_str().unwrap_or_default();
        let Some(v) = file.get("test_folders").filter(|_| of == project) else {
            return Ok((vec![], 0));
        };
        let new: Vec<Tree> = serde_json::from_value(v.clone())
            .map_err(|_| anyhow::anyhow!("the test folders in the file cannot be read"))?;
        let mut theirs = Folders::default();
        theirs.change(Change::Fill {
            folders: new.clone(),
        })?;
        let n = crate::repository::folders(&self.store, project)?.lacks(&theirs);
        Ok((new, n))
    }

    /// What importing a file would change: merged (the default) and replacing yours with it.
    pub fn import_preview(&self, project: &str, file: &Value) -> Result<Value> {
        let f = read_file(file)?;
        let mine = self.my_shared(project)?;
        let base = self.common(project, &f);
        let theirs = f.against(&mine);
        let (merged, st) = merge3(base.as_ref(), &mine, &theirs);
        let (_, rep) = merge3(Some(&mine), &mine, &theirs);
        Ok(json!({
            "file": f.info,
            "other_project": f.info["project"] != project && f.info["project"] != "",
            "same": hash(&theirs) == hash(&mine),
            "common": base.is_some(),
            "changes": hash(&merged) != hash(&mine),
            "folders": self.shared_folders(project, file)?.1,
            "merge": st.json(false),
            "replace": rep.json(false),
        }))
    }

    /// Import a file: merged into yours, or with `replace` instead of yours.
    pub fn import_file(&self, project: &str, file: &Value, replace: bool) -> Result<Value> {
        let f = read_file(file)?;
        let mine = self.my_shared(project)?;
        let base = if replace {
            Some(mine.clone())
        } else {
            self.common(project, &f)
        };
        let (merged, st) = merge3(base.as_ref(), &mine, &f.against(&mine));
        if let Some(l) = LISTS
            .iter()
            .find(|l| merged[**l].as_array().map_or(0, Vec::len) > MAX_ITEMS)
        {
            bail!("{l}: at most {MAX_ITEMS} entries");
        }
        let (folders, new) = self.shared_folders(project, file)?;
        if hash(&merged) != hash(&mine) {
            self.apply_shared(project, &merged)?;
        }
        if new > 0 || replace && !folders.is_empty() {
            crate::repository::import_folders(&self.store, project, &folders, replace)?;
        }
        let by = f.info["exported_by"].as_str().unwrap_or_default();
        let mut ex = self.exchange(project);
        remember(&mut ex, &f.knowledge, "imported", by);
        ex["imported"] = json!({
            "at": now(), "hash": hash(&f.knowledge), "by": by, "exported_at": f.info["exported_at"],
            "replaced": replace, "result": st.json(true),
        });
        self.put_exchange(project, &ex)?;
        let mut view = self.knowledge_view(project)?;
        view["imported"] = st.json(true);
        view["imported"]["folders"] = json!(new);
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(glossary: &[(&str, &str)], rules: &[&str], summary: Option<&str>) -> Value {
        normal(&json!({
            "brief": {"summary": summary},
            "glossary": glossary.iter().map(|(t, m)| json!({"term": t, "meaning": m})).collect::<Vec<_>>(),
            "rules": rules.iter().map(|r| json!({"text": r})).collect::<Vec<_>>(),
        }))
    }

    fn terms(v: &Value) -> Vec<&str> {
        v["glossary"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["term"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn three_way_merge_keeps_both_sides_changes() {
        let base = k(
            &[("SKU", "Stock unit"), ("PO", "Purchase order")],
            &["Rule A"],
            Some("Shop"),
        );
        // you: removed PO, added RMA, changed the summary
        let mine = k(
            &[("SKU", "Stock unit"), ("RMA", "Return")],
            &["Rule A"],
            Some("Web shop"),
        );
        // the team: changed SKU, removed Rule A, added Rule B
        let theirs = k(
            &[("SKU", "Stock keeping unit"), ("PO", "Purchase order")],
            &["Rule B"],
            Some("Shop"),
        );
        let (m, st) = merge3(Some(&base), &mine, &theirs);
        assert_eq!(terms(&m), ["SKU", "RMA"]);
        assert_eq!(m["glossary"][0]["meaning"], "Stock keeping unit");
        assert_eq!(m["rules"][0]["text"], "Rule B");
        assert_eq!(m["rules"].as_array().unwrap().len(), 1);
        assert_eq!(m["brief"]["summary"], "Web shop");
        assert_eq!(
            st.json(true),
            json!({"added": 1, "removed": 1, "changed": 1, "conflicts": 0})
        );
        // what the preview lists
        let d = |what: &str| -> Vec<(String, String)> {
            st.details
                .iter()
                .filter(|x| x["what"] == what)
                .map(|x| {
                    (
                        x["list"].as_str().unwrap().into(),
                        x["label"].as_str().unwrap().into(),
                    )
                })
                .collect()
        };
        assert_eq!(d("changed"), [("glossary".to_string(), "SKU".to_string())]);
        assert_eq!(d("removed"), [("rules".to_string(), "Rule A".to_string())]);
        assert_eq!(d("added"), [("rules".to_string(), "Rule B".to_string())]);
        let sku = st.details.iter().find(|x| x["label"] == "SKU").unwrap();
        assert_eq!(sku["mine"], "Stock unit");
        assert_eq!(sku["theirs"], "Stock keeping unit");
        // changed on both sides: yours stays
        let mine2 = k(&[("SKU", "Item")], &[], None);
        let (m2, st2) = merge3(Some(&base), &mine2, &theirs);
        assert_eq!(m2["glossary"][0]["meaning"], "Item");
        assert_eq!(st2.conflicts, 1);
        // the first time (no base): nothing is removed, theirs is added
        let (m3, st3) = merge3(None, &mine, &theirs);
        assert_eq!(terms(&m3), ["SKU", "RMA", "PO"]);
        assert_eq!(m3["rules"].as_array().unwrap().len(), 2);
        assert_eq!(st3.removed, 0);
        // the same knowledge on both sides hashes the same, whatever the key order
        let a = json!({"b": 1, "a": [{"y": 2, "x": 1}]});
        let b: Value = serde_json::from_str(r#"{"a":[{"x":1,"y":2}],"b":1}"#).unwrap();
        assert_eq!(hash(&a), hash(&b));
    }

    #[test]
    fn replacing_gives_theirs_and_says_what_goes() {
        let mine = k(
            &[("SKU", "Stock unit"), ("RMA", "Return")],
            &["Rule A"],
            Some("Web shop"),
        );
        let theirs = k(
            &[("SKU", "Stock keeping unit"), ("PO", "Purchase order")],
            &[],
            None,
        );
        let (m, st) = merge3(Some(&mine), &mine, &theirs);
        assert_eq!(hash(&m["glossary"]), hash(&theirs["glossary"]));
        assert_eq!(m["rules"], json!([]));
        assert_eq!(m["brief"]["summary"], Value::Null, "given back to the AI");
        // SKU changed, RMA, Rule A and the summary go, PO comes
        assert_eq!(
            st.json(true),
            json!({"added": 1, "removed": 3, "changed": 1, "conflicts": 0})
        );
        let summary = st.details.iter().find(|x| x["list"] == "brief").unwrap();
        assert_eq!(summary["what"], "removed");
        assert_eq!(summary["label"], "summary");
        assert_eq!(summary["mine"], "Web shop");
    }

    #[test]
    fn files_of_both_versions_are_read() {
        // version 1 (before 0.45): the knowledge at the top, nothing about where it comes from
        let v1 = json!({"format": FORMAT, "version": 1, "project": "SHOP", "exported_at": "2026-11-02T10:00:00Z",
            "brief": {"summary": "Shop", "modules": null}, "glossary": [{"term": "SKU", "meaning": "Stock unit"}, {"term": "broken"}],
            "rules": [{"text": "Rule A", "at": "2026-11-01"}]});
        let f = read_file(&v1).unwrap();
        assert_eq!(f.info["version"], 1);
        assert_eq!(f.info["entries"], 3, "the summary, SKU and Rule A");
        assert_eq!(
            f.knowledge["glossary"].as_array().unwrap().len(),
            1,
            "not well formed: left out"
        );
        assert_eq!(f.seen, [hash(&f.knowledge)]);
        // version 2: who exported it and the versions it comes from
        let mut v2 = v1.clone();
        v2["version"] = json!(2);
        v2["exported_by"] = json!("Ali Demir");
        v2["seen"] = json!(["older", "oldest"]);
        let f2 = read_file(&v2).unwrap();
        assert_eq!(f2.info["exported_by"], "Ali Demir");
        assert_eq!(
            f2.seen,
            [hash(&f2.knowledge), "older".into(), "oldest".into()]
        );
        // not a knowledge file, or too big
        assert!(read_file(&json!({"glossary": []})).is_err());
        let many: Vec<Value> = (0..=MAX_ITEMS)
            .map(|i| json!({"text": format!("Rule {i}")}))
            .collect();
        let err = read_file(&json!({"format": FORMAT, "rules": many}))
            .err()
            .unwrap();
        assert!(format!("{err}").contains("at most"), "{err}");
    }
}
