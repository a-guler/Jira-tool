//! What another edition of a standard changes, and taking over the work done for the old one.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use serde_json::{json, Value};

use super::read::{Content, Item, Kind};
use super::tables::{self, Table};
use super::{design, key_of, plain, whole, work, Standard};
use crate::analyzer::{clip, fingerprint};
use crate::knowledge::similar;
use crate::store::Store;

/// Changes shown of each kind, and rows of one table.
const SHOWN: usize = 300;
const ROWS: usize = 100;

/// The same text, apart from spaces, capitals and punctuation.
fn bare(t: &str) -> String {
    plain(t).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// A row in words: "WAR.AIR.TRK: SUA*-----".
fn row_text(r: &tables::Row) -> String {
    let cells: Vec<String> = r
        .cells
        .iter()
        .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|c| !c.is_empty())
        .collect();
    clip(&cells.join(" | "), 300)
}

/// Rows that are new, gone or different in a table.
fn rows(a: &Table, b: &Table) -> Value {
    let of = |t: &Table| -> Vec<(String, String)> {
        t.rows.iter().map(|r| (key_of(t, r), row_text(r))).collect()
    };
    let (old, new) = (of(a), of(b));
    let was: HashMap<&str, &str> = old.iter().map(|(k, t)| (k.as_str(), t.as_str())).collect();
    let is: HashMap<&str, &str> = new.iter().map(|(k, t)| (k.as_str(), t.as_str())).collect();
    let mut added: Vec<&str> = new
        .iter()
        .filter(|(k, _)| !was.contains_key(k.as_str()))
        .map(|x| x.1.as_str())
        .collect();
    let mut removed: Vec<&str> = old
        .iter()
        .filter(|(k, _)| !is.contains_key(k.as_str()))
        .map(|x| x.1.as_str())
        .collect();
    let changed = new.iter().filter_map(|(k, t)| {
        was.get(k.as_str())
            .filter(|o| bare(o) != bare(t))
            .map(|o| (*o, t.as_str()))
    });
    let mut changed: Vec<(&str, &str)> = changed.collect();
    let n = [added.len(), removed.len(), changed.len()];
    added.truncate(ROWS);
    removed.truncate(ROWS);
    changed.truncate(ROWS);
    json!({"added": added, "removed": removed, "changed": changed, "counts": n})
}

/// What was read of an item, to see later whether a document still says the same.
pub fn print(i: &Item) -> String {
    let mut l = format!("{}\n{}\n{}", i.number, i.title, i.text);
    if let Some(t) = &i.table {
        l.extend(t.columns.iter().map(|c| format!("\n{}", c.name)));
        l.extend(t.rows.iter().map(|r| format!("\n{}", r.cells.join("\t"))));
    }
    fingerprint(&[&l])
}

/// Puts the corrections made by hand into a new reading of the document: all of them when the
/// file is the same, else those whose place says what it said before. Returns how many are lost.
pub(super) fn keep_corrections(old: &[Item], new: &mut [Item], same_file: bool) -> usize {
    let mut at: HashMap<String, usize> = HashMap::new();
    for (n, i) in new.iter().enumerate().rev() {
        at.insert(print(i), n);
    }
    let to = pairs(old, new);
    let places: HashMap<u32, usize> = new.iter().enumerate().map(|(n, i)| (i.id, n)).collect();
    let mut taken: HashSet<usize> = HashSet::new();
    let mut lost = 0;
    for o in old.iter().filter(|o| !o.was.is_empty()) {
        // the same words where they were, somewhere else, or (a better reader) other words
        let near = to.get(&o.id).and_then(|i| places.get(i)).copied();
        let same = near
            .filter(|n| print(&new[*n]) == o.was)
            .or_else(|| at.get(&o.was).copied());
        let Some(n) = same
            .or(near.filter(|_| same_file))
            .filter(|n| taken.insert(*n))
        else {
            lost += 1;
            continue;
        };
        let i = &mut new[n];
        let by = i64::from(i.page) - i64::from(o.page);
        let moved = |p: u32| {
            if p == 0 {
                0
            } else {
                (i64::from(p) + by).max(1) as u32
            }
        };
        let mut kept = o.clone();
        (kept.id, kept.page, kept.to, kept.place) = (i.id, i.page, i.to, i.place);
        kept.was = print(i);
        for r in kept.table.iter_mut().flat_map(|t| &mut t.rows) {
            r.page = moved(r.page);
        }
        if o.chapter != i.chapter && !same_file {
            kept.chapter = i.chapter.clone();
        }
        *i = kept;
    }
    lost
}

/// The chapters in which nothing else was read than before: what was confirmed there still holds.
pub(super) fn as_before(old: &[Item], new: &[Item]) -> HashSet<String> {
    let by_chapter = |items: &[Item]| {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for i in items {
            m.entry(i.chapter.clone()).or_default().push(print(i));
        }
        m
    };
    let a = by_chapter(old);
    by_chapter(new)
        .into_iter()
        .filter(|(c, p)| a.get(c) == Some(p))
        .map(|(c, _)| c)
        .collect()
}

/// The item of the new edition for each of the old one: by number and title, then by its text.
pub fn pairs(old: &[Item], new: &[Item]) -> BTreeMap<u32, u32> {
    let (a, b) = (design::marks(old), design::marks(new));
    let by_mark: HashMap<&str, u32> = b.iter().map(|(i, m)| (m.as_str(), *i)).collect();
    let find: HashMap<u32, &Item> = new.iter().map(|i| (i.id, i)).collect();
    let mut out: BTreeMap<u32, u32> = BTreeMap::new();
    let mut taken: HashSet<u32> = HashSet::new();
    // the same number with something quite different: the clauses were numbered anew
    let alike = |x: &Item, y: &Item| {
        let (p, q) = (
            format!("{} {}", x.title, x.text),
            format!("{} {}", y.title, y.text),
        );
        bare(&p) == bare(&q)
            || (!x.title.is_empty() && bare(&x.title) == bare(&y.title))
            || similar(&p, &q) >= 0.35
    };
    for i in old {
        if let Some(j) = by_mark
            .get(a[&i.id].as_str())
            .filter(|j| alike(i, find[*j]))
        {
            out.insert(i.id, *j);
            taken.insert(*j);
        }
    }
    let same: HashMap<String, u32> = new
        .iter()
        .filter(|i| !taken.contains(&i.id))
        .map(|i| (bare(&format!("{}{}", i.title, i.text)), i.id))
        .filter(|(t, _)| t.len() > 12)
        .collect();
    for i in old
        .iter()
        .filter(|i| i.kind != Kind::Definition || !i.title.is_empty())
    {
        if out.contains_key(&i.id) {
            continue;
        }
        let exact = same
            .get(&bare(&format!("{}{}", i.title, i.text)))
            .filter(|j| !taken.contains(j))
            .copied();
        let near = || {
            let its = new
                .iter()
                .filter(|j| !taken.contains(&j.id) && j.kind == i.kind && i.text.len() > 40);
            let best = its
                .map(|j| (similar(&i.text, &j.text), j.id))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            best.filter(|b| b.0 >= 0.75).map(|b| b.1)
        };
        if let Some(j) = exact.or_else(near) {
            out.insert(i.id, j);
            taken.insert(j);
        }
    }
    out
}

impl Store {
    /// What `new` changes in `old`. `project`: with the tests that are affected.
    pub fn compare_standards(&self, old: &str, new: &str, project: &str) -> Result<Value> {
        let (a, b) = (self.the_standard(old)?, self.the_standard(new)?);
        let (x, y) = (self.items_of(old, None)?, self.items_of(new, None)?);
        let u = self.the_use(project, old)?;
        let mut tests: BTreeMap<u32, usize> = BTreeMap::new();
        for i in u.tests.values().flat_map(|m| &m.items) {
            *tests.entry(*i).or_default() += 1;
        }
        let to = pairs(&x, &y);
        let find: HashMap<u32, &Item> = y.iter().map(|i| (i.id, i)).collect();
        let brief = |s: &Standard, i: &Item| {
            json!({"item": i.id, "clause": s.number_of(i), "title": i.title, "page": i.page, "kind": i.kind,
            "matters": i.content != Content::Info, "text": clip(&i.text, 900)})
        };
        let (mut changed, mut removed, mut added, mut moved) = (vec![], vec![], vec![], 0);
        let mut affected = 0;
        for i in &x {
            let has = tests.get(&i.id).copied().unwrap_or(0);
            let Some(j) = to.get(&i.id).map(|j| find[j]) else {
                let mut v = brief(&a, i);
                v["tests"] = json!(has);
                v["applies"] = json!(u.has(i));
                affected += has;
                removed.push(v);
                continue;
            };
            let words = bare(&i.text) != bare(&j.text) || bare(&i.title) != bare(&j.title);
            let table = match (&i.table, &j.table) {
                (Some(p), Some(q)) => Some(rows(p, q)).filter(|r| r["counts"] != json!([0, 0, 0])),
                _ => None,
            };
            let numbered = !i.number.is_empty() && i.number != j.number;
            moved += usize::from(numbered && !words && table.is_none());
            if words || table.is_some() {
                let mut v = brief(&b, j);
                v["before"] = json!({"item": i.id, "clause": a.number_of(i), "title": i.title, "page": i.page, "text": clip(&i.text, 900)});
                v["rows"] = json!(table);
                v["tests"] = json!(has);
                v["applies"] = json!(u.has(i));
                affected += has;
                changed.push(v);
            }
        }
        let there: HashSet<u32> = to.values().copied().collect();
        added.extend(
            y.iter()
                .filter(|j| !there.contains(&j.id))
                .map(|j| brief(&b, j)),
        );
        let counts = json!({"changed": changed.len(), "removed": removed.len(), "added": added.len(), "moved": moved,
            "same": to.len() - changed.len(), "tests": affected});
        // what matters for tests first
        for v in [&mut changed, &mut removed, &mut added] {
            v.sort_by_key(|i| i["matters"] != true);
            v.truncate(SHOWN);
        }
        let name = |s: &Standard| json!({"id": s.id, "name": s.name, "edition": s.edition, "title": s.title});
        Ok(
            json!({"old": name(&a), "new": name(&b), "counts": counts, "changed": changed, "removed": removed, "added": added,
            "used": u.applies(), "taken": self.the_use(project, new)?.applies()}),
        )
    }

    /// Use `new` in a project as `old` was used: the same chapters, and the tests of what did not
    /// change. Returns how many tests were taken over, and how many were not.
    pub fn take_over_standard(
        &self,
        project: &str,
        old: &str,
        new: &str,
    ) -> Result<(usize, usize)> {
        let (a, b) = (self.the_standard(old)?, self.the_standard(new)?);
        let (x, y) = (self.items_of(old, None)?, self.items_of(new, None)?);
        let u = self.the_use(project, old)?;
        let to = pairs(&x, &y);
        let olds: HashMap<u32, &Item> = x.iter().map(|i| (i.id, i)).collect();
        let news: HashMap<u32, &Item> = y.iter().map(|i| (i.id, i)).collect();
        let (from_marks, to_marks) = (design::marks(&x), design::marks(&y));
        // a chapter applies when one with its number or title does, or the clauses in it
        let named: BTreeSet<String> = u
            .chapters
            .iter()
            .filter_map(|c| a.chapter(c))
            .flat_map(|c| [c.number.clone(), plain(&c.title)])
            .filter(|t| !t.is_empty())
            .collect();
        let mut chapters: BTreeSet<String> = b
            .chapters
            .iter()
            .filter(|c| named.contains(&c.number) || named.contains(&plain(&c.title)))
            .map(|c| c.id.clone())
            .collect();
        chapters.extend(
            to.iter()
                .filter(|(i, _)| {
                    olds[*i].content != Content::Info && u.chapters.contains(&olds[*i].chapter)
                })
                .map(|(_, j)| news[j].chapter.clone()),
        );
        let moved = |its: &BTreeSet<u32>| {
            its.iter()
                .filter_map(|i| to.get(i).copied())
                .collect::<BTreeSet<u32>>()
        };
        let (mut taken, mut left) = (BTreeMap::new(), 0);
        for (k, m) in &u.tests {
            let its: Option<Vec<u32>> = m.items.iter().map(|i| to.get(i).copied()).collect();
            let same = |its: &Vec<u32>| {
                m.items.iter().zip(its).all(|(i, j)| {
                    work::said(olds[i]) == work::said(news[j])
                        && olds[i].table.is_some() == news[j].table.is_some()
                })
            };
            if k.starts_with(whole::ALL) {
                // the parts of the new edition are listed anew
                let parts = k.strip_prefix(whole::ALL) == Some("scope");
                let Some(its) = its.filter(same).filter(|_| !parts) else {
                    left += 1;
                    continue;
                };
                taken.insert(
                    k.clone(),
                    super::Made {
                        items: its,
                        ..m.clone()
                    },
                );
                continue;
            }
            let of = m
                .items
                .first()
                .and_then(|i| Some((from_marks.get(i)?, to_marks.get(to.get(i)?)?)));
            match (its.filter(same), of) {
                (Some(its), Some((from, mark))) => {
                    let key = k
                        .strip_prefix(from.as_str())
                        .map_or_else(|| k.clone(), |rest| format!("{mark}{rest}"));
                    let of: Vec<String> = its.iter().map(|j| work::said(news[j])).collect();
                    taken.insert(
                        key,
                        super::Made {
                            items: its,
                            of: of.join(" "),
                            ..m.clone()
                        },
                    );
                }
                _ => left += 1,
            }
        }
        let n = taken.len();
        self.change_use(project, new, |w| {
            w.ways = u.ways.clone();
            w.from = u.from;
            w.link = u.link.clone();
            w.chapters = chapters;
            w.with = moved(&u.with);
            w.without = moved(&u.without);
            w.also = u
                .also
                .iter()
                .filter_map(|(i, k)| Some((*to.get(i)?, k.clone())))
                .collect();
            // the aspects whose tests are taken over stay; what else the new edition is about
            // is read when its tests are designed
            w.overview = u.overview.clone().map(|mut o| {
                o.of = String::new();
                o.aspects.retain_mut(|a| {
                    a.items = a.items.iter().filter_map(|i| to.get(i).copied()).collect();
                    let start = format!("{}aspect|{}|", whole::ALL, a.id);
                    taken.keys().any(|k| k.starts_with(&start))
                });
                o
            });
            for (k, m) in taken {
                w.tests.entry(k).or_insert(m);
            }
            for q in &u.questions {
                if !w.questions.iter().any(|x| x.id == q.id) {
                    w.questions.push(super::Question {
                        item: to.get(&q.item).copied().unwrap_or(0),
                        ..q.clone()
                    });
                }
            }
            w.replaced.clear();
            Ok(())
        })?;
        // how much of the new edition goes through the steps again
        let m = self.matrix(project, new, &BTreeMap::new())?;
        let rows = m["rows"].as_array().map_or(0, Vec::len);
        let open = m["totals"][crate::steps::NONE].as_u64().unwrap_or(0) as usize;
        self.change_use(project, new, |w| {
            w.before = Some(super::Before {
                name: a.name.clone(),
                kept: rows - open.min(rows),
                changed: open,
            });
            Ok(())
        })?;
        self.change_use(project, old, |w| {
            w.replaced = new.to_string();
            Ok(())
        })?;
        Ok((n, left))
    }

    /// The same standard was read again: what the projects chose and designed is moved to the new
    /// items.
    pub(super) fn follow_items(&self, id: &str, old: &[Item], new: &[Item]) -> Result<()> {
        let to = pairs(old, new);
        for p in self.standard_projects(id)? {
            self.change_use(&p, id, |u| {
                let moved = |its: &BTreeSet<u32>| {
                    its.iter()
                        .filter_map(|i| to.get(i).copied())
                        .collect::<BTreeSet<u32>>()
                };
                (u.with, u.without) = (moved(&u.with), moved(&u.without));
                u.also = std::mem::take(&mut u.also)
                    .into_iter()
                    .filter_map(|(i, k)| Some((*to.get(&i)?, k)))
                    .collect();
                for m in u.tests.values_mut() {
                    m.items = m.items.iter().filter_map(|i| to.get(i).copied()).collect();
                }
                for a in u.overview.iter_mut().flat_map(|o| &mut o.aspects) {
                    a.items = a.items.iter().filter_map(|i| to.get(i).copied()).collect();
                }
                for q in &mut u.questions {
                    q.item = to.get(&q.item).copied().unwrap_or(0);
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}
