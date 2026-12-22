//! The requirements of a document over time: a new version of it, and changes by hand.
//!
//! A new version is compared with the one before. Requirements with an id are the same when the id
//! is the same; the others when their text is the same or nearly so. Each keeps its number, its
//! stories and its result as long as its text is the same, so a sentence added in the middle of a
//! document moves nothing. What the user changed by hand is done again on the new version when the
//! text it was made from is still there.
use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::analyzer::{clip, Analyzer};
use crate::specread::{Named, Req};

/// Requirements one change by hand can be about, and pieces one can be split into.
const MOST_AT_ONCE: usize = 20;
const LONGEST: usize = 2000;
/// Entries kept in the list of changes, and versions in the history.
const MOST_CHANGES: usize = 400;
const HISTORY: usize = 10;

fn field<'a>(r: &'a Value, f: &str) -> &'a str {
    r[f].as_str().unwrap_or("")
}

fn plain(t: &str) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    t.trim_end_matches(['.', ';', ',', ':', ' ']).to_lowercase()
}

/// Whether two texts say the same: capitals, spaces and the last full stop do not count.
pub(crate) fn same_text(a: &str, b: &str) -> bool {
    a == b || plain(a) == plain(b)
}

fn words(t: &str) -> HashSet<String> {
    let all = t.split(|c: char| !c.is_alphanumeric());
    all.filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// How much two texts have in common, 0 to 1.
fn alike(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    match a.len() + b.len() {
        0 => 0.0,
        n => 2.0 * a.intersection(b).count() as f32 / n as f32,
    }
}

/// Where the id of a saved requirement comes from. Documents saved before do not say it.
fn named(r: &Value) -> Named {
    let id = field(r, "id");
    let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
    match field(r, "named") {
        "id" => Named::Id,
        "number" => Named::Number,
        "no" => Named::No,
        _ if id.strip_prefix("R-").is_some_and(digits) => Named::No,
        _ if id.split('.').all(digits) => Named::Number,
        _ => Named::Id,
    }
}

fn name_of(n: Named) -> &'static str {
    match n {
        Named::Id => "id",
        Named::Number => "number",
        Named::No => "no",
    }
}

fn unchecked(id: &str, n: Named, section: &str, text: &str) -> Value {
    json!({
        "id": id, "named": name_of(n), "section": section, "text": text,
        "status": "unchecked", "ignored": false, "gap": null,
    })
}

/// Numbers for requirements without an id. A number is never given twice, also not when its
/// requirement is gone: stories of the plan can still name it.
struct Numbers {
    taken: HashSet<String>,
    last: u64,
}

impl Numbers {
    fn of(doc: &Value) -> Self {
        let mut out = Self {
            taken: HashSet::new(),
            last: doc["last"].as_u64().unwrap_or(0),
        };
        for r in list(&doc["requirements"]) {
            out.seen(field(r, "id"));
        }
        out
    }
    fn seen(&mut self, id: &str) {
        let n = id.strip_prefix("R-").and_then(|n| n.parse().ok());
        self.last = self.last.max(n.unwrap_or(0));
        self.taken.insert(id.to_lowercase());
    }
    fn next(&mut self) -> String {
        loop {
            self.last += 1;
            let id = format!("R-{:03}", self.last);
            if self.taken.insert(id.to_lowercase()) {
                return id;
            }
        }
    }
    /// `id`, or with a number behind it when another requirement has it.
    fn free(&mut self, id: &str) -> String {
        let mut new = id.to_string();
        let mut n = 2;
        while !self.taken.insert(new.to_lowercase()) {
            new = format!("{id}-{n}");
            n += 1;
        }
        new
    }
}

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// A document read again.
pub(crate) struct Merged {
    pub requirements: Vec<Value>,
    /// Changes by hand that are still made
    pub hand: Vec<Value>,
    /// Changes by hand whose text is gone
    pub lost: usize,
    /// {kind: new | changed | removed, id, …}
    pub changes: Vec<Value>,
    /// Requirements that have another number now: before → now
    pub renamed: HashMap<String, Vec<String>>,
    pub last: u64,
}

/// Which requirement of before each new one is.
fn pairs(old: &[&Value], new: &[Req]) -> Vec<Option<usize>> {
    let mut of: Vec<Option<usize>> = vec![None; new.len()];
    let mut used = vec![false; old.len()];
    let was: Vec<(Named, String)> = old
        .iter()
        .map(|o| (named(o), plain(field(o, "text"))))
        .collect();
    let now: Vec<String> = new.iter().map(|r| plain(&r.text)).collect();
    let same_id = |i: usize, j: usize| new[i].id.eq_ignore_ascii_case(field(old[j], "id"));
    let settle =
        |fits: &dyn Fn(usize, usize) -> bool, of: &mut Vec<Option<usize>>, used: &mut Vec<bool>| {
            for (i, o) in of.iter_mut().enumerate().filter(|(_, o)| o.is_none()) {
                if let Some(j) = (0..old.len()).find(|j| !used[*j] && fits(i, *j)) {
                    (*o, used[j]) = (Some(j), true);
                }
            }
        };
    let formal = |i: usize, j: usize| new[i].named == Named::Id && was[j].0 == Named::Id;
    settle(&|i, j| formal(i, j) && same_id(i, j), &mut of, &mut used);
    settle(
        &|i, j| same_id(i, j) && now[i] == was[j].1,
        &mut of,
        &mut used,
    );
    settle(&|i, j| now[i] == was[j].1, &mut of, &mut used);
    // the rest: nearly the same text, the best fit first
    let left: Vec<(usize, HashSet<String>)> = (0..new.len())
        .filter(|i| of[*i].is_none())
        .map(|i| (i, words(&now[i])))
        .collect();
    let mut fits: Vec<(f32, usize, usize)> = vec![];
    for (j, w) in was.iter().enumerate().filter(|(j, _)| !used[*j]) {
        let its = words(&w.1);
        for (i, mine) in &left {
            let place = new[*i].named == Named::Number && w.0 == Named::Number && same_id(*i, j);
            // two different ids: only when nearly nothing changed
            let least = match (place, formal(*i, j)) {
                (true, _) => 0.4,
                (_, true) => 0.85,
                _ => 0.6,
            };
            let sim = alike(mine, &its);
            if sim >= least {
                fits.push((sim + if place { 1.0 } else { 0.0 }, *i, j));
            }
        }
    }
    fits.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    for (_, i, j) in fits {
        if of[i].is_none() && !used[j] {
            (of[i], used[j]) = (Some(j), true);
        }
    }
    of
}

/// The requirements of a document read again, with what is known about the ones of before.
pub(crate) fn merge(old: &Value, mut new: Vec<Req>) -> Merged {
    let before: Vec<&Value> = list(&old["requirements"]).collect();
    let by_id = |id: &str| before.iter().find(|r| field(r, "id") == id).copied();
    // what was changed by hand: the original goes, the user's version stays in its place
    let (mut hand, mut lost) = (vec![], 0);
    let mut kept: HashSet<&str> = HashSet::new();
    let mut instead: Vec<(usize, Vec<Value>)> = vec![];
    let mut added: Vec<(&Value, Vec<Value>)> = vec![];
    let mut gone: HashSet<usize> = HashSet::new();
    for op in list(&old["hand"]) {
        let mine: Vec<Value> = list(&op["to"])
            .filter_map(|id| by_id(id.as_str()?).cloned())
            .collect();
        let there = |text: &str| new.iter().any(|r| same_text(&r.text, text));
        let from: Vec<&Value> = list(&op["from"]).collect();
        let places: Option<Vec<usize>> = from
            .iter()
            .map(|f| {
                let fits = |(i, r): &(usize, &Req)| {
                    let id = named(f) != Named::Id || r.id.eq_ignore_ascii_case(field(f, "id"));
                    !gone.contains(i) && id && same_text(&r.text, field(f, "text"))
                };
                new.iter().enumerate().find(fits).map(|(i, _)| i)
            })
            .collect();
        match places {
            // added by hand: the document can have it by now
            Some(p) if p.is_empty() => {
                if mine.iter().all(|r| there(field(r, "text"))) {
                    continue;
                }
                added.push((op, mine));
            }
            Some(p) => {
                instead.push((p.iter().copied().min().unwrap_or(0), mine));
                gone.extend(p);
            }
            None => {
                lost += 1;
                continue;
            }
        }
        kept.extend(list(&op["to"]).filter_map(Value::as_str));
        hand.push(op.clone());
    }
    let others: Vec<&Value> = before
        .iter()
        .filter(|r| !kept.contains(field(r, "id")))
        .copied()
        .collect();
    let mut at = 0;
    new.retain(|_| {
        at += 1;
        !gone.contains(&(at - 1))
    });
    let moved = |i: usize| i - gone.iter().filter(|g| **g < i).count();
    let mut instead: Vec<(usize, Vec<Value>)> =
        instead.into_iter().map(|(i, v)| (moved(i), v)).collect();
    instead.sort_by_key(|(i, _)| *i);

    let of = pairs(&others, &new);
    let mut numbers = Numbers::of(old);
    // ids of before are free again, but for the ones that stay; the numbers go on
    numbers.taken = kept.iter().map(|id| id.to_lowercase()).collect();
    let mut ids: Vec<String> = vec![String::new(); new.len()];
    for (i, r) in new.iter().enumerate().filter(|(_, r)| r.named != Named::No) {
        ids[i] = numbers.free(&r.id);
    }
    let first = old["requirements"].is_null();
    for (i, r) in new.iter().enumerate().filter(|(_, r)| r.named == Named::No) {
        let id = of[i].map(|j| others[j]).filter(|o| named(o) == Named::No);
        let id = id
            .map(|o| field(o, "id"))
            .or(first.then_some(r.id.as_str()));
        if let Some(id) = id.filter(|id| !numbers.taken.contains(&id.to_lowercase())) {
            numbers.seen(id);
            ids[i] = id.to_string();
        }
    }
    let mut out: Vec<Value> = vec![];
    let (mut changes, mut renamed) = (vec![], HashMap::new());
    let mut instead = instead.into_iter().peekable();
    for (i, r) in new.iter().enumerate() {
        while instead.peek().is_some_and(|(at, _)| *at <= i) {
            out.extend(instead.next().into_iter().flat_map(|(_, v)| v));
        }
        let id = match ids[i].is_empty() {
            true => numbers.next(),
            false => ids[i].clone(),
        };
        let mut v = unchecked(&id, r.named, &r.section, &r.text);
        let Some(o) = of[i].map(|j| others[j]) else {
            changes.push(json!({"kind": "new", "id": id}));
            out.push(v);
            continue;
        };
        if field(o, "id") != id {
            renamed.insert(field(o, "id").to_string(), vec![id.clone()]);
        }
        let open = field(o, "status") == "unchecked";
        if same_text(field(o, "text"), &r.text) {
            for f in [
                "status", "ignored", "gap", "stories", "tests", "missing", "how", "ai",
            ] {
                if !o[f].is_null() {
                    v[f] = o[f].clone();
                }
            }
            if open && !o["was"].is_null() {
                v["was"] = o["was"].clone();
            }
        } else {
            let was = match o["was"].as_str().filter(|_| open) {
                Some(w) => w,
                None => field(o, "text"),
            };
            v["was"] = json!(was);
            v["gap"] = o["gap"].clone();
            changes.push(json!({
                "kind": "changed", "id": id, "was": was, "stories": o["stories"], "tests": o["tests"],
            }));
        }
        out.push(v);
    }
    out.extend(instead.flat_map(|(_, v)| v));
    for (op, mine) in added {
        let after = out.iter().position(|r| r["id"] == op["after"]);
        let at = after.map_or(out.len(), |i| i + 1);
        out.splice(at..at, mine);
    }
    let still: HashSet<usize> = of.iter().flatten().copied().collect();
    for (_, o) in others
        .iter()
        .enumerate()
        .filter(|(j, _)| !still.contains(j))
    {
        changes.push(json!({
            "kind": "removed", "id": o["id"], "section": o["section"], "text": o["text"],
            "stories": o["stories"], "tests": o["tests"],
        }));
    }
    if first {
        changes.clear();
    }
    Merged {
        requirements: out,
        hand,
        lost,
        changes,
        renamed,
        last: numbers.last,
    }
}

/// Of a document saved before, how many requirements this one has too.
fn common(doc: &Value, new: &[Req]) -> usize {
    let known: HashSet<String> = list(&doc["requirements"])
        .map(|r| plain(field(r, "text")))
        .collect();
    new.iter()
        .filter(|r| known.contains(&plain(&r.text)))
        .count()
}

/// The saved document that this one is most likely a new version of.
pub(crate) fn similar<'a>(docs: &'a [Value], new: &[Req]) -> Option<(&'a Value, usize)> {
    let most = docs
        .iter()
        .map(|d| (d, common(d, new)))
        .max_by_key(|(_, n)| *n)?;
    let of = new.len().min(list(&most.0["requirements"]).count());
    (most.1 > 0 && most.1 * 10 >= of * 4).then_some(most)
}

/// Write down what is new in a document that was read again.
pub(crate) fn put_changes(doc: &mut Value, old: &Value, merged: &mut Merged) {
    let count = |kind: &str| merged.changes.iter().filter(|c| c["kind"] == kind).count();
    let (new, changed, removed) = (count("new"), count("changed"), count("removed"));
    let mut history: Vec<Value> = list(&old["history"]).cloned().collect();
    history.insert(
        0,
        json!({"name": old["name"], "at": old["uploaded_at"], "requirements": old["counts"]["requirements"]}),
    );
    history.truncate(HISTORY);
    merged.changes.truncate(MOST_CHANGES);
    doc["history"] = json!(history);
    doc["changes"] = json!({
        "new": new, "changed": changed, "removed": removed, "items": merged.changes,
    });
}

/// A change of requirements by hand: `from` become `to` (edit, split, merge); without `from`, `to`
/// is added; `restore` puts back what the document says.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HandChange {
    pub from: Vec<String>,
    pub to: Vec<HandReq>,
    /// Where an added one goes
    pub after: Option<String>,
    pub restore: Option<String>,
}
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HandReq {
    pub id: String,
    pub section: Option<String>,
    pub text: String,
}

/// Which requirements are now what one was before.
pub(crate) type Now = HashMap<String, Vec<String>>;

fn has(ids: &Value, id: &str) -> bool {
    list(ids).any(|x| x == id)
}

fn restore(d: &mut Value, id: &str) -> Result<Now> {
    let ops: Vec<Value> = list(&d["hand"]).cloned().collect();
    let at = ops.iter().position(|o| has(&o["to"], id));
    let at = at.ok_or_else(|| anyhow!("{id} was not changed by hand"))?;
    let (op, mut ops) = (ops[at].clone(), ops);
    let mut reqs: Vec<Value> = list(&d["requirements"]).cloned().collect();
    let added = list(&op["from"]).next().is_none();
    let mine = |r: &Value| match added {
        true => field(r, "id") == id,
        false => has(&op["to"], field(r, "id")),
    };
    let first = reqs
        .iter()
        .position(mine)
        .ok_or_else(|| anyhow!("no requirement {id}"))?;
    let away: Vec<String> = reqs
        .iter()
        .filter(|r| mine(r))
        .map(|r| field(r, "id").to_string())
        .collect();
    reqs.retain(|r| !mine(r));
    let mut numbers = Numbers::of(d);
    for a in &away {
        numbers.taken.remove(&a.to_lowercase());
    }
    let back: Vec<Value> = list(&op["from"])
        .map(|f| {
            unchecked(
                &numbers.free(field(f, "id")),
                named(f),
                field(f, "section"),
                field(f, "text"),
            )
        })
        .collect();
    let ids: Vec<String> = back.iter().map(|r| field(r, "id").to_string()).collect();
    reqs.splice(first..first, back);
    let others: Vec<Value> = list(&op["to"]).filter(|x| *x != id).cloned().collect();
    match added && !others.is_empty() {
        true => ops[at]["to"] = json!(others),
        false => {
            ops.remove(at);
        }
    }
    d["last"] = json!(numbers.last);
    d["requirements"] = json!(reqs);
    d["hand"] = json!(ops);
    Ok(away.into_iter().map(|a| (a, ids.clone())).collect())
}

/// Change requirements of a document. Returns what became of the ids.
pub(crate) fn change(d: &mut Value, b: &HandChange, most: usize) -> Result<Now> {
    if let Some(id) = &b.restore {
        return restore(d, id);
    }
    let mut reqs: Vec<Value> = list(&d["requirements"]).cloned().collect();
    if b.from.len() > MOST_AT_ONCE || b.to.len() > MOST_AT_ONCE {
        bail!("pick at most {MOST_AT_ONCE} requirements");
    }
    let mut places = vec![];
    for id in &b.from {
        let at = reqs.iter().position(|r| r["id"] == id.as_str());
        places.push(at.ok_or_else(|| anyhow!("no requirement {id}"))?);
    }
    places.sort_unstable();
    places.dedup();
    let old: Vec<Value> = places.iter().map(|i| reqs[*i].clone()).collect();
    let clean = |t: &str| clip(&t.split_whitespace().collect::<Vec<_>>().join(" "), LONGEST);
    let texts: Vec<String> = b.to.iter().map(|t| clean(&t.text)).collect();
    if texts.is_empty()
        || texts
            .iter()
            .any(|t| t.chars().filter(|c| c.is_alphanumeric()).count() < 3)
    {
        bail!("the requirement needs a text");
    }
    if reqs.len() + b.to.len() > most + old.len() {
        bail!("at most {most} requirements per document");
    }
    let mut numbers = Numbers::of(d);
    for o in &old {
        numbers.taken.remove(&field(o, "id").to_lowercase());
    }
    let first = old.first();
    let mut made: Vec<Value> = vec![];
    for (k, (t, text)) in b.to.iter().zip(&texts).enumerate() {
        let asked = clip(t.id.trim(), 60);
        let (id, kind) = match first {
            _ if !asked.is_empty() && first.is_none_or(|f| field(f, "id") != asked) => {
                if !numbers.taken.insert(asked.to_lowercase()) {
                    bail!("another requirement has the id {asked}");
                }
                (asked, Named::Id)
            }
            Some(f) if k == 0 => (numbers.free(field(f, "id")), named(f)),
            // REQ-4, REQ-4b, REQ-4c
            Some(f) => {
                let letter = char::from(b'a' + (k as u8).min(25));
                (
                    numbers.free(&format!("{}{letter}", field(f, "id"))),
                    Named::Id,
                )
            }
            None => (numbers.next(), Named::No),
        };
        let section = match (&t.section, first) {
            (Some(s), _) => clip(s.trim(), 160),
            (None, Some(f)) => field(f, "section").to_string(),
            (None, None) => String::new(),
        };
        // only its id or section is another one: what is known about it stays
        let same = first.filter(|f| old.len() == 1 && b.to.len() == 1 && field(f, "text") == text);
        let mut v = match same {
            Some(f) => {
                let mut v = f.clone();
                (v["id"], v["section"], v["named"]) =
                    (json!(id), json!(section), json!(name_of(kind)));
                v
            }
            None => {
                let mut v = unchecked(&id, kind, &section, text);
                if let Some(f) = first {
                    v["gap"] = f["gap"].clone();
                }
                v
            }
        };
        v["hand"] = json!(true);
        made.push(v);
    }
    let ids: Vec<String> = made.iter().map(|r| field(r, "id").to_string()).collect();
    // what the document said: of ones that were changed before, what they were first
    let (mut from, mut to, mut after) = (vec![], vec![], b.after.clone());
    let mut ops: Vec<Value> = vec![];
    let mine = |id: &Value| old.iter().any(|o| o["id"] == *id);
    for op in list(&d["hand"]) {
        if !list(&op["to"]).any(mine) {
            ops.push(op.clone());
            continue;
        }
        from.extend(list(&op["from"]).cloned());
        to.extend(list(&op["to"]).filter(|id| !mine(id)).cloned());
        after = after.or(op["after"].as_str().map(String::from));
    }
    let touched = |o: &&Value| !list(&d["hand"]).any(|op| has(&op["to"], field(o, "id")));
    from.extend(old.iter().filter(touched).map(|o| {
        json!({"id": o["id"], "named": name_of(named(o)), "section": o["section"], "text": o["text"]})
    }));
    to.extend(ids.iter().map(|id| json!(id)));
    let as_before = from.len() == 1
        && made.len() == 1
        && to.len() == 1
        && ["id", "section", "text"]
            .iter()
            .all(|f| from[0][*f] == made[0][*f]);
    if as_before {
        made[0]["hand"] = json!(false);
    } else {
        ops.push(json!({"from": from, "to": to, "after": after}));
    }
    let at = match places.first() {
        Some(i) => *i,
        None => {
            let after = b
                .after
                .as_ref()
                .and_then(|a| reqs.iter().position(|r| r["id"] == a.as_str()));
            let section = || {
                reqs.iter()
                    .rposition(|r| r["section"] == made[0]["section"])
            };
            after.or_else(section).map_or(reqs.len(), |i| i + 1)
        }
    };
    reqs.retain(|r| !mine(&r["id"]));
    reqs.splice(at..at, made);
    d["last"] = json!(numbers.last);
    d["requirements"] = json!(reqs);
    d["hand"] = json!(ops);
    Ok(old
        .iter()
        .map(|o| (field(o, "id").to_string(), ids.clone()))
        .collect())
}

impl Analyzer {
    /// The stories, tests and drafts that name requirements follow them to their new ids.
    pub(crate) fn follow_requirements(&self, project: &str, doc: &str, now: &Now) -> Result<()> {
        let moved: Now = now
            .iter()
            .filter(|(a, b)| b.len() != 1 || b[0] != **a)
            .map(|(a, b)| (a.clone(), b.clone()))
            .collect();
        if moved.is_empty() {
            return Ok(());
        }
        self.change_plan(project, doc, |p| {
            p.follow(&moved);
            Ok(())
        })?;
        self.gaps_follow(project, doc, &moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: &str, named: Named, text: &str) -> Req {
        Req {
            id: id.into(),
            named,
            section: "S".into(),
            text: text.into(),
        }
    }
    fn auto(texts: &[&str]) -> Vec<Req> {
        let one = |(i, t): (usize, &&str)| req(&format!("R-{:03}", i + 1), Named::No, t);
        texts.iter().enumerate().map(one).collect()
    }
    fn doc(m: Merged) -> Value {
        json!({"requirements": m.requirements, "hand": m.hand, "last": m.last})
    }
    fn ids(d: &Value) -> Vec<String> {
        list(&d["requirements"])
            .map(|r| field(r, "id").to_string())
            .collect()
    }
    fn kinds(m: &Merged) -> Vec<String> {
        let one = |c: &Value| format!("{} {}", field(c, "kind"), field(c, "id"));
        m.changes.iter().map(one).collect()
    }
    fn check(d: &mut Value, id: &str) {
        for r in d["requirements"].as_array_mut().unwrap() {
            if r["id"] == id {
                r["status"] = json!("covered");
                r["stories"] = json!([{"key": "SHOP-1"}]);
            }
        }
    }

    #[test]
    fn an_added_sentence_moves_no_number() {
        let first = merge(
            &Value::Null,
            auto(&[
                "The system shall start within 5 seconds.",
                "The user shall log in with a password.",
                "The admin shall unlock an account.",
            ]),
        );
        assert!(first.changes.is_empty());
        let mut d = doc(first);
        assert_eq!(ids(&d), ["R-001", "R-002", "R-003"]);
        check(&mut d, "R-002");
        check(&mut d, "R-003");
        let m = merge(
            &d,
            auto(&[
                "The operator shall confirm each alarm of the pump.",
                "The system shall start within 5 seconds",
                "The user shall log in with a password and a code.",
                "The admin shall unlock an account.",
            ]),
        );
        assert_eq!(kinds(&m), ["new R-004", "changed R-002"]);
        assert!(m.renamed.is_empty());
        let d = doc(m);
        assert_eq!(ids(&d), ["R-004", "R-001", "R-002", "R-003"]);
        let r = &d["requirements"];
        assert_eq!(r[2]["status"], "unchecked");
        assert_eq!(r[2]["was"], "The user shall log in with a password.");
        assert_eq!(
            (&r[3]["status"], &r[3]["stories"][0]["key"]),
            (&json!("covered"), &json!("SHOP-1"))
        );
        // one is removed: its number is not given to another
        let m = merge(
            &d,
            auto(&[
                "The admin shall unlock an account.",
                "The lamp shall blink twice.",
            ]),
        );
        assert_eq!(
            kinds(&m),
            [
                "new R-005",
                "removed R-004",
                "removed R-001",
                "removed R-002"
            ]
        );
    }

    #[test]
    fn requirements_with_ids_are_found_by_their_id() {
        let id = |id: &str, t: &str| req(id, Named::Id, t);
        let nr = |id: &str, t: &str| req(id, Named::Number, t);
        let mut d = doc(merge(
            &Value::Null,
            vec![
                id("A-1", "The door shall close."),
                id("A-2", "The door shall open."),
                nr("3.1", "The report shall list all users of the last month."),
                nr("3.2", "The export shall be a PDF file."),
            ],
        ));
        check(&mut d, "3.2");
        let m = merge(
            &d,
            vec![
                id("A-1", "Something entirely different is asked for now."),
                id("A-2", "The door shall open."),
                nr("3.1", "The clock shall show seconds."),
                nr("3.2", "The report shall list all users of the last month."),
                nr("3.3", "The export shall be a PDF file."),
            ],
        );
        assert_eq!(kinds(&m), ["changed A-1", "new 3.1"]);
        let to = |a: &str| m.renamed.get(a).cloned();
        assert_eq!(to("3.1"), Some(vec!["3.2".into()]));
        assert_eq!(to("3.2"), Some(vec!["3.3".into()]));
        assert_eq!(m.requirements[4]["status"], "covered");
    }

    #[test]
    fn a_document_saved_before_says_nothing_about_its_ids() {
        for (id, n) in [
            ("R-012", Named::No),
            ("3.2.1", Named::Number),
            ("SRS-4", Named::Id),
        ] {
            assert_eq!(named(&json!({"id": id})), n);
        }
    }

    fn to(texts: &[&str]) -> Vec<HandReq> {
        let one = |t: &&str| HandReq {
            text: t.to_string(),
            ..Default::default()
        };
        texts.iter().map(one).collect()
    }
    fn by_hand(from: &[&str], texts: &[&str]) -> HandChange {
        HandChange {
            from: from.iter().map(|f| f.to_string()).collect(),
            to: to(texts),
            ..Default::default()
        }
    }

    #[test]
    fn requirements_are_edited_split_merged_and_put_back() {
        let a = "The door shall close and the lamp shall blink.";
        let read = || {
            vec![
                req("A-1", Named::Id, a),
                req("A-2", Named::Id, "The door shall open."),
                req("A-3", Named::Id, "It shall open fast."),
            ]
        };
        let mut d = doc(merge(&Value::Null, read()));
        check(&mut d, "A-1");
        let now = change(
            &mut d,
            &by_hand(
                &["A-1"],
                &["The door shall close.", "The lamp shall blink."],
            ),
            100,
        )
        .unwrap();
        assert_eq!(now["A-1"], ["A-1", "A-1b"]);
        assert_eq!(ids(&d), ["A-1", "A-1b", "A-2", "A-3"]);
        assert_eq!(d["requirements"][0]["status"], "unchecked");
        let now = change(
            &mut d,
            &by_hand(&["A-3", "A-2"], &["The door shall open fast."]),
            100,
        )
        .unwrap();
        assert_eq!(now["A-3"], ["A-2"]);
        let mut more = by_hand(&[], &["The door shall be blue."]);
        more.after = Some("A-1".into());
        change(&mut d, &more, 100).unwrap();
        assert_eq!(ids(&d), ["A-1", "R-001", "A-1b", "A-2"]);
        // the same document read again: everything is still there
        check(&mut d, "A-1b");
        let m = merge(&d, read());
        assert_eq!((m.lost, m.changes.len()), (0, 0));
        assert_eq!(ids(&doc(m)), ["A-1", "R-001", "A-1b", "A-2"]);
        // a piece is changed once more, then the original changes in the document
        change(
            &mut d,
            &by_hand(&["A-1b"], &["The lamp shall blink twice."]),
            100,
        )
        .unwrap();
        assert_eq!(d["hand"].as_array().unwrap().len(), 3);
        let mut newer = read();
        newer[0].text = "The door shall close and the horn shall sound.".into();
        let m = merge(&d, newer);
        assert_eq!(m.lost, 1);
        assert_eq!(kinds(&m), ["changed A-1", "removed A-1b"]);
        // put back
        let now = restore(&mut d, "A-1b").unwrap();
        assert_eq!(now["A-1b"], ["A-1"]);
        restore(&mut d, "R-001").unwrap();
        restore(&mut d, "A-2").unwrap();
        assert_eq!(ids(&d), ["A-1", "A-2", "A-3"]);
        assert_eq!(d["requirements"][0]["text"], a);
        assert_eq!(d["hand"], json!([]));
        assert!(restore(&mut d, "A-2").is_err());
    }

    #[test]
    fn a_change_by_hand_is_checked() {
        let mut d = doc(merge(
            &Value::Null,
            vec![
                req("A-1", Named::Id, "The door shall close."),
                req("A-2", Named::Id, "The door shall open."),
            ],
        ));
        let mut taken = by_hand(&["A-1"], &["The door shall close."]);
        taken.to[0].id = "A-2".into();
        for (b, why) in [
            (
                by_hand(&["A-9"], &["The door shall close."]),
                "no requirement A-9",
            ),
            (by_hand(&["A-1"], &[" - "]), "the requirement needs a text"),
            (by_hand(&["A-1"], &[]), "the requirement needs a text"),
            (taken, "another requirement has the id A-2"),
        ] {
            assert_eq!(change(&mut d, &b, 100).unwrap_err().to_string(), why);
        }
        // another section: what is known stays. Changed back: no change
        check(&mut d, "A-1");
        let mut moved = by_hand(&["A-1"], &["The door shall close."]);
        moved.to[0].section = Some("Doors".into());
        change(&mut d, &moved, 100).unwrap();
        assert_eq!(d["requirements"][0]["status"], "covered");
        assert_eq!(d["hand"].as_array().unwrap().len(), 1);
        moved.to[0].section = Some("S".into());
        change(&mut d, &moved, 100).unwrap();
        assert_eq!(d["hand"], json!([]));
        assert_eq!(d["requirements"][0]["hand"], false);
    }

    #[test]
    fn a_new_version_under_another_name_is_recognised() {
        let texts = [
            "The door shall close.",
            "The lamp shall blink.",
            "The horn shall sound.",
        ];
        let mut d = doc(merge(&Value::Null, auto(&texts)));
        d["name"] = json!("rev A");
        let docs = [json!({"name": "other", "requirements": []}), d];
        let found = similar(
            &docs,
            &auto(&[
                "The door shall close.",
                "The lamp shall blink.",
                "The gate shall open.",
            ]),
        );
        assert_eq!(
            found.map(|(d, n)| (field(d, "name"), n)),
            Some(("rev A", 2))
        );
        assert!(similar(
            &docs,
            &auto(&["The gate shall open.", "The report shall be a PDF."])
        )
        .is_none());
    }
}
