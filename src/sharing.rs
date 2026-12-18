//! Project knowledge shared with the team through Jira: the knowledge is kept in a project
//! property, so every tester's Jira Test Assistant can read it. Getting it and sharing it merge
//! three ways (the version last synced, yours, the team's), so nobody's additions or removals
//! are lost when two people change the knowledge between syncs.
use std::collections::HashMap;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::analyzer::{fingerprint, Analyzer};
use crate::knowledge::{BRIEF_FIELDS, MAX_ITEMS};
use crate::store::now;

/// The project property that holds the knowledge (and, when it is big, its parts `….1`, `….2`).
pub const PROPERTY: &str = "jira-test-assistant.knowledge";
/// Jira keeps at most 32 KB in one property value.
pub const PART_BYTES: usize = 30_000;
pub const MAX_PARTS: usize = 20;
pub const FORMAT: &str = "jira-test-assistant-knowledge";
/// The lists of the knowledge, as in the export file.
pub const LISTS: &[&str] = &[
    "glossary",
    "rules",
    "test_rules",
    "story_rules",
    "out_of_scope",
    "environment",
    "answers",
];

fn state_key(project: &str) -> String {
    format!("knowledge-shared:{project}")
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
    fingerprint(&[&canon(k).to_string()])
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

/// What a merge changes in your knowledge.
#[derive(Default, Debug, PartialEq)]
pub struct Merged {
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    /// Changed on both sides since the last sync: yours is kept.
    pub conflicts: usize,
}

impl Merged {
    pub fn any(&self) -> bool {
        self.added + self.removed + self.changed > 0
    }
    pub fn json(&self) -> Value {
        json!({"added": self.added, "removed": self.removed, "changed": self.changed, "conflicts": self.conflicts})
    }
}

/// Merge the team's knowledge (`theirs`) into yours, given the version both started from
/// (`base`, None the first time: then nothing is removed). An entry is matched by its glossary
/// term, answer id or text. Removed on one side and unchanged on the other: removed. Changed on
/// one side only: that change. Changed on both: yours. Added on either side: kept.
pub fn merge3(base: Option<&Value>, mine: &Value, theirs: &Value) -> (Value, Merged) {
    let mut st = Merged::default();
    let mut out = serde_json::Map::new();
    let mut brief = serde_json::Map::new();
    for f in BRIEF_FIELDS {
        let (m, t) = (&mine["brief"][*f], &theirs["brief"][*f]);
        let b = base.map(|b| &b["brief"][*f]);
        let v = if m == t || b == Some(t) || (b.is_none() && t.is_null()) {
            m.clone()
        } else if b == Some(m) || (b.is_none() && m.is_null()) {
            st.changed += 1;
            t.clone()
        } else {
            st.conflicts += 1;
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
                // the team removed it; yours is unchanged since
                (Some(old), None) if old == m => st.removed += 1,
                (_, Some(their)) if their != m => {
                    if b.get(&id) == Some(m) {
                        st.changed += 1;
                        items.push(their.clone());
                    } else if b.get(&id) == Some(their) {
                        items.push(m.clone());
                    } else {
                        st.conflicts += 1;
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
            // you removed it and the team did not change it since: it stays removed
            if b.get(&id) == Some(their) {
                continue;
            }
            st.added += 1;
            items.push(their.clone());
        }
        out.insert(list.to_string(), json!(items));
    }
    (Value::Object(out), st)
}

/// Split a text into parts of at most `max` bytes once written as JSON strings.
pub fn split(text: &str, max: usize) -> Vec<String> {
    let mut parts = vec![];
    let (mut cur, mut size) = (String::new(), 2);
    for c in text.chars() {
        let n = match c {
            '"' | '\\' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        };
        if size + n > max && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
            size = 2;
        }
        cur.push(c);
        size += n;
    }
    if !cur.is_empty() || parts.is_empty() {
        parts.push(cur);
    }
    parts
}

/// The property value and, when the document does not fit in one, its parts: the value then
/// keeps the document's details without the knowledge, the number of parts and a hash of the text.
pub fn pack(doc: &Value) -> Result<(Value, Vec<String>)> {
    let text = doc.to_string();
    if text.len() <= PART_BYTES {
        return Ok((doc.clone(), vec![]));
    }
    let parts = split(&text, PART_BYTES);
    if parts.len() > MAX_PARTS {
        bail!(
            "the project knowledge is too big to share in Jira ({} KB, at most {} KB)",
            text.len() / 1024,
            PART_BYTES * MAX_PARTS / 1024
        );
    }
    let mut head = doc.clone();
    if let Some(o) = head.as_object_mut() {
        o.remove("knowledge");
        o.insert("parts".into(), json!(parts.len()));
        o.insert("text_hash".into(), json!(fingerprint(&[&text])));
    }
    Ok((head, parts))
}

/// The document back from the property value and its parts.
pub fn unpack(head: &Value, parts: &[String]) -> Result<Value> {
    let text = parts.concat();
    if head["text_hash"].as_str() != Some(fingerprint(&[&text]).as_str()) {
        bail!("the knowledge in Jira is being changed right now: try again in a moment");
    }
    serde_json::from_str(&text).map_err(|e| anyhow!("the knowledge in Jira cannot be read: {e}"))
}

/// A short description for the Jira changes list.
pub fn describe(doc: &Value) -> String {
    let k = &doc["knowledge"];
    let n = |l: &str| k[l].as_array().map_or(0, Vec::len);
    let parts: Vec<String> = [
        ("glossary", "glossary term", "glossary terms"),
        ("rules", "business rule", "business rules"),
        ("out_of_scope", "out-of-scope note", "out-of-scope notes"),
        ("environment", "environment note", "environment notes"),
        ("test_rules", "test style rule", "test style rules"),
        ("story_rules", "story rule", "story rules"),
        ("answers", "answer", "answers"),
    ]
    .iter()
    .filter(|(l, ..)| n(l) > 0)
    .map(|(l, one, many)| format!("{} {}", n(l), if n(l) == 1 { one } else { many }))
    .collect();
    let brief = BRIEF_FIELDS
        .iter()
        .filter(|f| !k["brief"][**f].is_null())
        .count();
    let mut d = format!("project knowledge shared: {}", entries(k));
    d.push_str(if entries(k) == 1 {
        " entry"
    } else {
        " entries"
    });
    if !parts.is_empty() || brief > 0 {
        d.push_str(" (");
        let mut all = parts;
        if brief > 0 {
            all.push(format!("{brief} of the brief"));
        }
        d.push_str(&all.join(", "));
        d.push(')');
    }
    d
}

impl Analyzer {
    /// Your shareable knowledge, in the shared shape.
    fn my_shared(&self, project: &str) -> Result<Value> {
        Ok(normal(&self.export_knowledge(project)?))
    }

    /// What was last synced with Jira: `{base, hash, synced_at}`.
    fn shared_state(&self, project: &str) -> Value {
        self.store
            .get_setting(&state_key(project))
            .ok()
            .flatten()
            .unwrap_or(Value::Null)
    }

    fn put_shared_state(&self, project: &str, base: &Value) -> Result<()> {
        self.store.put_setting(
            &state_key(project),
            &json!({"base": base, "hash": hash(base), "synced_at": now()}),
        )
    }

    /// The team's knowledge in Jira, checked.
    async fn team_knowledge(&self, project: &str) -> Result<Option<Value>> {
        let Some(doc) = self.jira.shared_knowledge(project).await? else {
            return Ok(None);
        };
        if doc["format"] != FORMAT {
            bail!("the project property {PROPERTY} in {project} holds something else");
        }
        let k = normal(&doc["knowledge"]);
        if let Some(l) = LISTS
            .iter()
            .find(|l| k[**l].as_array().map_or(0, Vec::len) > MAX_ITEMS)
        {
            bail!("the knowledge in Jira has too many entries in {l} (at most {MAX_ITEMS})");
        }
        let mut doc = doc;
        doc["knowledge"] = k;
        Ok(Some(doc))
    }

    /// Where your knowledge stands against the team's in Jira.
    pub async fn shared_status(&self, project: &str) -> Result<Value> {
        let team = self.team_knowledge(project).await?;
        let mine = self.my_shared(project)?;
        let can = self.jira.can_administer(project).await.unwrap_or(None);
        Ok(self.status(project, team.as_ref(), &mine, can))
    }

    fn status(
        &self,
        project: &str,
        team: Option<&Value>,
        mine: &Value,
        can: Option<bool>,
    ) -> Value {
        let state = self.shared_state(project);
        let synced = state["hash"].as_str();
        let theirs = team.map(|d| &d["knowledge"]);
        let same = theirs.is_some_and(|t| hash(t) == hash(mine));
        // the team shared since your last sync (or you never got it)
        let jira_changed = !same && theirs.is_some_and(|t| synced != Some(hash(t).as_str()));
        // you changed yours since your last sync (or never shared it), or Jira lost it
        let mine_changed =
            !same && entries(mine) > 0 && (synced != Some(hash(mine).as_str()) || theirs.is_none());
        let incoming = theirs.filter(|_| jira_changed).map(|t| {
            let base = state.get("base").filter(|b| b.is_object());
            merge3(base, mine, t).1.json()
        });
        json!({
            "project": project,
            "in_jira": team.is_some(),
            "jira": team.map(|d| json!({
                "updated_at": d["updated_at"], "updated_by": d["updated_by"],
                "app_version": d["app_version"], "entries": entries(&d["knowledge"]),
            })),
            "mine_entries": entries(mine),
            "same": same,
            "jira_changed": jira_changed,
            "mine_changed": mine_changed,
            "incoming": incoming,
            "synced_at": state["synced_at"],
            "can_share": can,
            "dry_run": self.s.dry_run,
            "property": PROPERTY,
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

    /// Take the team's knowledge from Jira into yours (merged: what you added stays).
    pub async fn get_shared(&self, project: &str) -> Result<Value> {
        let team = self
            .team_knowledge(project)
            .await?
            .ok_or_else(|| anyhow!("nobody has shared knowledge of {project} in Jira yet"))?;
        let mine = self.my_shared(project)?;
        let state = self.shared_state(project);
        let base = state.get("base").filter(|b| b.is_object());
        let (merged, st) = merge3(base, &mine, &team["knowledge"]);
        if hash(&merged) != hash(&mine) {
            self.apply_shared(project, &merged)?;
        }
        self.put_shared_state(project, &team["knowledge"])?;
        let mut out = self.status(project, Some(&team), &merged, None);
        out["got"] = st.json();
        Ok(out)
    }

    /// Share your knowledge with the team: the team's changes since your last sync are merged in
    /// first, then the result is written to Jira (unless it is the same already).
    pub async fn share_knowledge(&self, project: &str) -> Result<Value> {
        let _writing = self
            .store
            .begin_write(project, "sharing the project knowledge")?;
        let team = self.team_knowledge(project).await?;
        let mine = self.my_shared(project)?;
        let state = self.shared_state(project);
        let base = state.get("base").filter(|b| b.is_object());
        let (merged, st) = match &team {
            Some(t) => merge3(base, &mine, &t["knowledge"]),
            None => (mine.clone(), Merged::default()),
        };
        if let Some(l) = LISTS
            .iter()
            .find(|l| merged[**l].as_array().map_or(0, Vec::len) > MAX_ITEMS)
        {
            bail!("{l}: at most {MAX_ITEMS} entries");
        }
        if entries(&merged) == 0 && team.is_none() {
            bail!("there is no project knowledge to share yet: add a glossary term, a rule or an answer first");
        }
        if hash(&merged) != hash(&mine) {
            self.apply_shared(project, &merged)?;
        }
        let unchanged = team
            .as_ref()
            .is_some_and(|t| hash(&t["knowledge"]) == hash(&merged));
        let mut wrote = false;
        if self.s.dry_run {
            if let Some(t) = &team {
                self.put_shared_state(project, &t["knowledge"])?;
            }
        } else {
            if !unchanged {
                let by = self.jira.me().await.unwrap_or_default();
                let doc = json!({
                    "format": FORMAT, "version": 1, "project": project,
                    "updated_at": now(), "updated_by": by,
                    "app_version": env!("CARGO_PKG_VERSION"),
                    "knowledge": merged,
                });
                self.jira.set_shared_knowledge(project, Some(&doc)).await?;
                wrote = true;
            }
            self.put_shared_state(project, &merged)?;
        }
        let team_now = if wrote {
            self.team_knowledge(project).await.ok().flatten()
        } else {
            team
        };
        let mut out = self.status(project, team_now.as_ref(), &merged, None);
        out["got"] = st.json();
        out["shared"] = json!(wrote);
        Ok(out)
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
            st,
            Merged {
                added: 1,
                removed: 1,
                changed: 1,
                conflicts: 0
            }
        );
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
    fn big_knowledge_is_split_into_parts() {
        let rules: Vec<String> = (0..400)
            .map(|i| {
                format!(
                    "Rule {i}: \"quoted\" and ünicode text that takes some room {}",
                    "x".repeat(150)
                )
            })
            .collect();
        let doc = json!({"format": FORMAT, "updated_by": "Ayşe",
            "knowledge": k(&[], &rules.iter().map(String::as_str).collect::<Vec<_>>(), None)});
        let (head, parts) = pack(&doc).unwrap();
        assert!(parts.len() > 1);
        assert!(head.get("knowledge").is_none());
        assert_eq!(head["updated_by"], "Ayşe");
        assert!(parts
            .iter()
            .all(|p| json!(p).to_string().len() <= PART_BYTES));
        assert_eq!(unpack(&head, &parts).unwrap(), doc);
        // a part from another version
        let mut bad = parts.clone();
        bad[1].push(' ');
        assert!(unpack(&head, &bad).is_err());
        // small knowledge stays in one property
        let small = json!({"format": FORMAT, "knowledge": k(&[("SKU", "x")], &[], None)});
        assert_eq!(pack(&small).unwrap(), (small.clone(), vec![]));
        assert_eq!(
            describe(&small),
            "project knowledge shared: 1 entry (1 glossary term)"
        );
    }
}
