//! Which products and projects a status report is about: all of them, or those of one family,
//! customer, product or project.
use std::collections::BTreeSet;

use anyhow::{anyhow, bail, Result};

use super::views::World;

/// The part of the portfolio a report is about.
pub struct Scope {
    /// "Customer: Alfa"
    pub title: String,
    /// The items it is about
    pub ids: BTreeSet<String>,
}

impl World {
    /// `scope` is "family:<name>", "customer:<name>", "product:<id>" (with the projects and
    /// products that use it) or "project:<id>"; empty: all, which is no scope.
    pub fn scope_of(&self, scope: &str) -> Result<Option<Scope>> {
        if scope.is_empty() {
            return Ok(None);
        }
        let (kind, name) = scope.split_once(':').unwrap_or((scope, ""));
        let item = || self.map.item(name).ok_or_else(|| anyhow!("no item {name}"));
        let same = |a: &str| !a.is_empty() && a.trim().to_lowercase() == name.trim().to_lowercase();
        let of = |f: &dyn Fn(&super::Item) -> bool| -> BTreeSet<String> {
            let all = self.map.items.iter().filter(|i| f(i));
            all.map(|i| i.id.clone()).collect()
        };
        // the name as it is written in the portfolio
        let written = |what: &str, f: &dyn Fn(&super::Item) -> &String| {
            let mut all = self.map.items.iter().map(f);
            format!(
                "{what}: {}",
                all.find(|n| same(n)).map_or(name, |n| n.as_str())
            )
        };
        let (title, ids) = match kind {
            "family" => (written("Family", &|i| &i.family), of(&|i| same(&i.family))),
            "customer" => (
                written("Customer", &|i| &i.customer),
                of(&|i| same(&i.customer)),
            ),
            "product" => {
                let i = item()?;
                let used = self.map.relations.iter().filter(|r| r.to == i.id);
                let mut ids: BTreeSet<String> = used.map(|r| r.from.clone()).collect();
                let title = format!("Product: {} (used by {})", i.name, ids.len());
                ids.insert(i.id.clone());
                (title, ids)
            }
            "project" => {
                let i = item()?;
                (format!("Project: {}", i.name), [i.id.clone()].into())
            }
            _ => bail!("a report is about a family, customer, product or project"),
        };
        if ids.is_empty() {
            bail!("no item of {kind} {name}");
        }
        Ok(Some(Scope { title, ids }))
    }
}
