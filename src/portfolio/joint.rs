//! What the products a project uses cover together: one may do one part of a requirement and
//! another one the rest.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::ask::{Entry, Numbered, Question};
use super::compare::{text_of, Decision};
use super::read::{Ability, Side};
use super::views::{Stand, World};
use super::{joint_key, kind_of, Followed, COVERED, LATER, PARTIAL, UNFINISHED};
use crate::analyzer::{clip, fingerprint, Analyzer};
use crate::progress::Tracker;
use crate::store::Store;

pub const JOINT_SYSTEM: &str = "You are a systems engineer. A project uses several products, and \
for some of its needs each of these products does only a part. You get these needs, numbered, \
each with the capabilities of every such product and what that product alone leaves open.
For each need answer:
- delta: what none of the products does, in one short sentence that names the behaviour, limit or \
  condition; empty when nothing is left open.
- kind: what the delta is about: limit (a number such as a capacity, range, time or accuracy), \
  interface (a protocol, format, device or connection to another system), data (its contents, \
  fields or units), environment (the platform, installation, power, climate or network it runs in) \
  or function (anything else it does); none without a delta.
- verdict: covered (every part of the need is done by at least one of the products as they are), \
  or partial (something of it is done by none of them).
Two products that do the same part do not add up. That the products have to be used together is \
no delta, unless the need asks for a connection between them that none of them has. Judge by \
meaning, not by wording. Answer for every need, by its number.";

const JOINT: Question = Question {
    system: JOINT_SYSTEM,
    version: "joint-1",
    head: "Needs that several products do in parts.\n",
    entry: "Need",
    most: 20,
    part: crate::diagnostics::TOGETHER,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
struct JointVerdict {
    /// The need's number
    n: u32,
    #[serde(default)]
    delta: String,
    #[serde(default)]
    #[schemars(extend("enum" = ["function", "limit", "interface", "data", "environment", "none"]))]
    kind: String,
    #[schemars(extend("enum" = ["covered", "partial"]))]
    verdict: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
struct ProductsTogether {
    items: Vec<JointVerdict>,
}

impl Numbered for JointVerdict {
    type All = ProductsTogether;
    fn each(all: ProductsTogether) -> Vec<Self> {
        all.items
    }
    fn number(&mut self) -> &mut u32 {
        &mut self.n
    }
}

/// The product of a decision about all products together.
pub const TOGETHER: &str = "*";

/// The verdict on a need that several products cover in parts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Joint {
    /// covered or partial
    pub status: String,
    /// What none of the products does, and what that is about
    pub delta: String,
    pub kind: String,
    /// "ai" or "manual"
    pub how: String,
    /// Of the need and the parts, when it was judged (`print`)
    pub of: String,
}

/// Where a need stands with everything the item uses.
pub struct Whole<'a> {
    pub status: &'static str,
    /// The verdict on the products together, where there is one
    pub joint: Option<&'a Joint>,
}

pub(super) type Joints = BTreeMap<String, Joint>;

pub(super) fn joints(store: &Store, id: &str) -> Result<Joints> {
    let v = store.get_setting(&joint_key(id))?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// The products that each do a part of a need, where there are several and none does all of it.
fn parts<'s, 'a>(stands: &'s [Stand<'a>]) -> Vec<&'s Stand<'a>> {
    let part = |s: &&Stand| s.status == PARTIAL && !s.relation.makes() && !s.caps.is_empty();
    let mut v: Vec<&Stand> = stands.iter().filter(part).collect();
    v.sort_by_key(|s| s.relation.to.as_str());
    match stands.first() {
        Some(s) if s.status == PARTIAL && v.len() > 1 => v,
        _ => vec![],
    }
}

/// Another one means that the need or what the products do of it has changed.
fn print(n: &Ability, parts: &[&Stand]) -> String {
    let mut of = vec![n.hash.as_str()];
    for s in parts {
        of.push(&s.relation.to);
        of.extend(s.caps.iter().map(|c| c.hash.as_str()));
        of.extend(s.hit.map(|m| m.delta.as_str()));
    }
    fingerprint(&of)
}

/// The needs of an item to judge, and the fingerprints of all that several products cover in parts.
struct Asked<'a> {
    needs: Vec<(&'a Ability, Vec<Stand<'a>>)>,
    prints: BTreeMap<String, String>,
}

impl World {
    /// `stands`: of the need `n` of `id`, the best first.
    pub(super) fn whole<'a>(&'a self, id: &str, n: &Ability, stands: &[Stand]) -> Whole<'a> {
        let mut out = Whole {
            status: Self::overall(stands),
            joint: None,
        };
        let Some(j) = self.joints.get(id).and_then(|all| all.get(&n.id)) else {
            return out;
        };
        let parts = parts(stands);
        if parts.is_empty() || j.of != print(n, &parts) {
            return out;
        }
        if j.status == COVERED {
            let unfinished = parts.iter().any(|s| s.unfinished);
            let later = parts.iter().any(|s| s.from_version.is_some());
            out.status = match (unfinished, later) {
                (true, _) => UNFINISHED,
                (_, true) => LATER,
                _ => COVERED,
            };
        }
        out.joint = Some(j);
        out
    }

    /// The names of the products that each cover a part of a need, where there are several.
    pub(super) fn together(&self, stands: &[Stand]) -> Vec<String> {
        let parts = parts(stands);
        parts.iter().map(|s| self.name(&s.relation.to)).collect()
    }

    #[cfg(test)]
    pub(super) fn print_of(&self, id: &str, need: &str) -> String {
        let n = self.needs(id).iter().find(|n| n.id == need).unwrap();
        print(n, &parts(&self.stands(id, n, None)))
    }

    /// `again`: also what the AI has judged before.
    fn to_judge<'a>(&'a self, id: &'a str, again: bool) -> Asked<'a> {
        let (mut needs, mut prints) = (Vec::new(), BTreeMap::new());
        for n in self.needs(id) {
            let stands = self.stands(id, n, None);
            let of = match parts(&stands) {
                p if p.is_empty() => continue,
                p => print(n, &p),
            };
            prints.insert(n.id.clone(), of);
            let old = self.whole(id, n, &stands).joint;
            if old.is_none_or(|j| again && j.how != "manual") {
                needs.push((n, stands));
            }
        }
        Asked { needs, prints }
    }
}

fn verdict(v: &JointVerdict, of: &str) -> Option<Joint> {
    let said = v.verdict.trim().to_lowercase();
    let covered = said == COVERED;
    if !covered && said.is_empty() {
        return None;
    }
    Some(Joint {
        status: if covered { COVERED } else { PARTIAL }.into(),
        delta: if covered {
            String::new()
        } else {
            clip(v.delta.trim(), 500)
        },
        kind: if covered { "" } else { kind_of(&v.kind) }.into(),
        how: "ai".into(),
        of: of.into(),
    })
}

impl Analyzer {
    /// Judge the needs of `items` that several products cover in parts. `sides`: as they were read
    /// now, with their whole texts; `known`: what the comparison has found out already; `again`:
    /// also what the AI has judged before. Returns how many could not be judged, and why.
    pub(super) async fn judge_together(
        &self,
        followed: &[Followed],
        items: &BTreeSet<String>,
        sides: &HashMap<String, Side>,
        mut known: HashMap<String, Joints>,
        again: bool,
        tracker: &Tracker,
    ) -> Result<(usize, Option<anyhow::Error>)> {
        let w = World::load(self, followed)?;
        let whole = |item: &str, a: &Ability| {
            let read = sides.get(item).and_then(|s| s.ability(&a.id));
            text_of(read.unwrap_or(a))
        };
        let mut asked: Vec<(&String, Asked, Joints)> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut places: Vec<(usize, String)> = Vec::new();
        for id in items {
            let mut a = w.to_judge(id, again);
            let mut new = known.remove(id).unwrap_or_default();
            new.retain(|need, _| a.needs.iter().any(|(n, _)| n.id == *need));
            new.iter_mut()
                .for_each(|(need, j)| j.of = a.prints[need].clone());
            a.needs.retain(|(n, _)| !new.contains_key(&n.id));
            for (n, stands) in &a.needs {
                let mut text = whole(id, n);
                for s in parts(stands) {
                    text.push_str(&format!("\n--- Product {}", w.name(&s.relation.to)));
                    for c in &s.caps {
                        text.push_str(&format!("\n- {} {}", c.key, whole(&s.relation.to, c)));
                    }
                    let open = s.hit.map_or("", |m| m.delta.as_str());
                    if !open.is_empty() {
                        text.push_str(&format!("\nLeaves open: {open}"));
                    }
                }
                places.push((asked.len(), n.id.clone()));
                entries.push(Entry {
                    project: w.map.item(id).map_or(String::new(), |i| i.project.clone()),
                    name: format!("joint:{id}>{}", n.id),
                    key: n.key.clone(),
                    text,
                    ..Entry::default()
                });
            }
            asked.push((id, a, new));
        }
        let said = self
            .ask_about::<JointVerdict>(&JOINT, &entries, tracker)
            .await;
        for (k, v) in &said.about {
            let (t, need) = &places[*k];
            let (_, a, new) = &mut asked[*t];
            new.extend(verdict(v, &a.prints[need]).map(|j| (need.clone(), j)));
        }
        let mut failed = 0;
        for (id, a, new) in asked {
            let old = w.joints.get(id);
            let is_open = |need: &String| {
                let of = old.and_then(|all| all.get(need)).map(|j| &j.of);
                !new.contains_key(need) && of != a.prints.get(need)
            };
            failed += a.needs.iter().filter(|n| is_open(&n.0.id)).count();
            if a.prints.is_empty() && !w.joints.contains_key(id) {
                continue;
            }
            self.store.change_setting(&joint_key(id), |now| {
                // what was decided on the page while the comparison ran stays
                let mut all: Joints = now
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                all.retain(|need, j| a.prints.get(need) == Some(&j.of));
                for (need, j) in new {
                    if all
                        .get(&need)
                        .is_none_or(|old| again && old.how != "manual")
                    {
                        all.insert(need, j);
                    }
                }
                Ok(json!(all))
            })?;
        }
        Ok((failed, said.why))
    }

    /// Keep what the user decided about needs that several products cover in parts. "auto"
    /// forgets it: the next comparison decides.
    pub fn decide_together(&self, followed: &[Followed], d: &Decision) -> Result<()> {
        let w = World::load(self, followed)?;
        let mut new = Joints::new();
        for id in &d.needs {
            let n = w.needs(&d.from).iter().find(|n| &n.id == id);
            let n = n.ok_or_else(|| anyhow::anyhow!("no need {id}"))?;
            let stands = w.stands(&d.from, n, None);
            let parts = parts(&stands);
            if parts.is_empty() {
                anyhow::bail!("{}: it is not covered in parts by several products", n.key);
            }
            let covered = d.status == COVERED;
            let j = Joint {
                status: if covered { COVERED } else { PARTIAL }.into(),
                delta: match covered {
                    true => String::new(),
                    false => clip(d.delta.trim(), 500),
                },
                kind: if covered { "" } else { kind_of(&d.kind) }.into(),
                how: "manual".into(),
                of: print(n, &parts),
            };
            new.insert(id.clone(), j);
        }
        self.store.change_setting(&joint_key(&d.from), |now| {
            let mut all: Joints = now
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            match d.status == "auto" {
                true => all.retain(|need, _| !new.contains_key(need)),
                false => all.extend(new),
            }
            Ok(json!(all))
        })?;
        Ok(())
    }
}
