//! The test drafts of a standard that is removed from the app: they go with it, or somebody
//! decided to keep them. Tests that are in Jira already always stay.
use std::collections::{BTreeMap, HashSet};

use anyhow::Result;
use serde_json::{json, Value};

use super::wrong;
use crate::store::{Draft, Store};

/// Standards that were removed and whose drafts were kept on purpose.
const KEPT: &str = "standards:drafts-kept";

/// Which drafts go with their standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Going {
    None,
    /// Those nobody has edited, approved or rejected
    Untouched,
    All,
}

impl Going {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "" | "none" => Some(Going::None),
            "untouched" => Some(Going::Untouched),
            "all" => Some(Going::All),
            _ => None,
        }
    }

    fn takes(self, d: &Draft) -> bool {
        match self {
            Going::None => false,
            Going::Untouched => !worked_on(d),
            Going::All => true,
        }
    }
}

/// Whether somebody has edited, approved or rejected a draft.
fn worked_on(d: &Draft) -> bool {
    d.status != "draft" || d.created_at != d.updated_at
}

fn counts(of: &[Draft]) -> Value {
    json!({"drafts": of.len(), "worked_on": of.iter().filter(|d| worked_on(d)).count()})
}

fn standard_of(d: &Draft) -> &str {
    d.test.source.as_ref().map_or("", |s| &s.standard)
}

impl Store {
    /// The drafts a standard that is there has as its tests, in any project. A newer edition takes
    /// over the tests of the one before, and these still name that one.
    fn drafts_in_use(&self, but: &str) -> Result<HashSet<i64>> {
        let mut out = HashSet::new();
        for s in self.all_standards()?.iter().filter(|s| s.id != but) {
            for p in self.standard_projects(&s.id)? {
                out.extend(self.the_use(&p, &s.id)?.tests.values().map(|m| m.draft));
            }
        }
        Ok(out)
    }

    /// The drafts that would be left without their standard when it is removed.
    fn drafts_of_standard(&self, id: &str) -> Result<Vec<Draft>> {
        let used = self.drafts_in_use(id)?;
        let all = self.drafts_from_standards(None)?;
        let its = all.into_iter().filter(|d| standard_of(d) == id);
        Ok(its.filter(|d| !used.contains(&d.id)).collect())
    }

    /// How many drafts a standard has that are not in Jira, in all projects.
    pub fn standard_drafts(&self, id: &str) -> Result<Value> {
        Ok(counts(&self.drafts_of_standard(id)?))
    }

    /// Delete those of the drafts that go. Not while tests are being created in Jira.
    fn delete_going(&self, drafts: &[Draft], going: Going) -> Result<usize> {
        let mut of: BTreeMap<&str, Vec<i64>> = BTreeMap::new();
        for d in drafts.iter().filter(|d| going.takes(d)) {
            of.entry(&d.project).or_default().push(d.id);
        }
        let what = "deleting the drafts of a standard";
        let busy = of.keys().map(|p| self.begin_write(p, what));
        let _busy = busy.collect::<Result<Vec<_>>>()?;
        for (project, ids) in &of {
            self.delete_drafts(project, ids)?;
        }
        Ok(of.values().map(Vec::len).sum())
    }

    fn keep_leftovers(&self, ids: impl IntoIterator<Item = String>) -> Result<()> {
        let mut kept = self.kept_leftovers()?;
        for id in ids {
            if !kept.contains(&id) {
                kept.push(id);
            }
        }
        self.put_setting(KEPT, &json!(kept))
    }

    fn kept_leftovers(&self) -> Result<Vec<String>> {
        let v = self.get_setting(KEPT)?;
        Ok(v.and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    /// Remove a standard, and its drafts that are not in Jira as far as they go. Returns how many
    /// drafts were deleted.
    pub fn remove_standard_with(&self, id: &str, going: Going) -> Result<usize> {
        self.the_standard(id)?;
        let its = self.drafts_of_standard(id)?;
        let n = self.delete_going(&its, going)?;
        if n < its.len() {
            self.keep_leftovers([id.to_string()])?;
        }
        self.remove_standard(id)?;
        Ok(n)
    }

    /// The drafts of a project whose standard is not in the app any more.
    fn leftovers(&self, project: &str) -> Result<Vec<Draft>> {
        let all = self.drafts_from_standards(Some(project))?;
        if all.is_empty() {
            return Ok(all);
        }
        let mut there: HashSet<String> = self.all_standards()?.into_iter().map(|s| s.id).collect();
        there.extend(self.kept_leftovers()?);
        let used = self.drafts_in_use("")?;
        let gone = |d: &Draft| !there.contains(standard_of(d)) && !used.contains(&d.id);
        Ok(all.into_iter().filter(gone).collect())
    }

    /// The drafts of a project whose standard was removed, counted for each standard.
    pub fn leftover_drafts(&self, project: &str) -> Result<Value> {
        let all = self.leftovers(project)?;
        let mut of: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for d in &all {
            let name = d.test.source.as_ref().map_or("", |s| &s.name);
            let e = of.entry(standard_of(d).to_string());
            e.or_insert_with(|| (name.to_string(), 0)).1 += 1;
        }
        let mut v = counts(&all);
        v["standards"] = (of.into_iter())
            .map(|(id, (name, n))| json!({"id": id, "name": name, "drafts": n}))
            .collect();
        Ok(v)
    }

    /// Delete the drafts of a project whose standard was removed, or keep them (nothing goes).
    /// Those that do not go are kept for good: they are not named again.
    pub fn clear_leftovers(&self, project: &str, going: Going) -> Result<usize> {
        let all = self.leftovers(project)?;
        if all.is_empty() {
            return Err(wrong("These drafts are not there any more."));
        }
        let n = self.delete_going(&all, going)?;
        let stay = all.iter().filter(|d| !going.takes(d));
        let stay: Vec<String> = stay.map(|d| standard_of(d).to_string()).collect();
        if !stay.is_empty() {
            self.keep_leftovers(stay)?;
        }
        Ok(n)
    }
}
