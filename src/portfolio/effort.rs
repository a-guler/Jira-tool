//! How much testing is left in a project: tests of the products to run again, its own tests, and
//! tests to write for deltas and for what no product has. An estimate, by minutes per test that
//! the user sets; Jira is not asked.
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::views::World;
use crate::release::passed;
use crate::store::Store;

const KEY: &str = "portfolio:effort";
/// At most a week of work for one test.
const MOST: u32 = 2400;

/// Minutes per test.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rates {
    /// To run a test that exists
    pub run: u32,
    /// To write and run the test of a delta
    pub delta: u32,
    /// To write and run all tests of a requirement: one that no product has, or an untested one
    pub full: u32,
}

impl Default for Rates {
    fn default() -> Self {
        Rates {
            run: 15,
            delta: 60,
            full: 120,
        }
    }
}

pub(super) fn rates(store: &Store) -> Result<Rates> {
    let v = store.get_setting(KEY)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

pub fn save_rates(store: &Store, r: Rates) -> Result<()> {
    if [r.run, r.delta, r.full].iter().any(|m| *m > MOST) {
        bail!("enter 0 to {MOST} minutes per test");
    }
    store.put_setting(KEY, &json!(r))
}

/// "34 h", or "6.5 h" below ten hours.
pub(super) fn hours(minutes: u64) -> String {
    let h = minutes as f64 / 60.0;
    match h {
        h if h >= 10.0 => format!("{h:.0} h"),
        h => format!("{} h", (h * 2.0).ceil() / 2.0),
    }
}

fn rows(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

impl World {
    /// The testing that is left in an item, from its test scope (`World::scope`).
    pub(super) fn effort(&self, scope: &Value) -> Value {
        let done = |t: &&Value| {
            t["here"]["status"].as_str().is_some_and(passed) && t["here"]["repeat"] != true
        };
        let product = rows(&scope["tests"]).count();
        let product_done = rows(&scope["tests"]).filter(done).count();
        let of = ["reuse", "delta", "full"].map(|part| rows(&scope[part]));
        let mut own: Vec<&Value> = of
            .into_iter()
            .flatten()
            .flat_map(|r| rows(&r["tests"]))
            .collect();
        own.sort_by_key(|t| t["key"].as_str());
        own.dedup_by_key(|t| t["key"].as_str());
        let own_done = own.iter().filter(|t| done(t)).count();
        let to_write = |part: &str| {
            let all = rows(&scope[part]).count();
            let left = rows(&scope[part]).filter(|r| rows(&r["tests"]).next().is_none());
            (all, left.count())
        };
        let (deltas, no_delta) = to_write("delta");
        let (fulls, no_full) = to_write("full");
        // the product has it, but no test of it
        let bare = |r: &&Value| rows(&r["product_tests"]).next().is_none();
        let bare: Vec<&Value> = rows(&scope["reuse"]).filter(bare).collect();
        let no_test = |r: &&&Value| rows(&r["tests"]).next().is_none();
        let no_bare = bare.iter().filter(no_test).count();
        let r = self.rates;
        let row = |what: &str, all: usize, left: usize, minutes: u32| json!({"what": what, "all": all, "left": left, "minutes": minutes, "total": left as u64 * u64::from(minutes)});
        let rows = [
            row("product", product, product - product_done, r.run),
            row("own", own.len(), own.len() - own_done, r.run),
            row("delta", deltas, no_delta, r.delta),
            row("full", fulls, no_full, r.full),
            row("untested", bare.len(), no_bare, r.full),
        ];
        let minutes: u64 = rows.iter().filter_map(|r| r["total"].as_u64()).sum();
        json!({"rows": rows, "minutes": minutes, "rates": r, "to_check": scope["to_check"]})
    }

    /// The minutes of testing that are left in an item that uses products.
    pub(super) fn minutes_left(&self, id: &str) -> Option<u64> {
        self.effort(&self.scope(id, None))["minutes"].as_u64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portfolio::Map;

    #[test]
    fn effort_counts_what_is_left() {
        let mut w = World::of(Map::default(), vec![], vec![]);
        w.rates = Rates {
            run: 10,
            delta: 30,
            full: 100,
        };
        let ran = |s: &str| json!({"status": s, "execution": "X-1"});
        let scope = json!({
            // one passed here, one failed, one not run
            "tests": [{"key": "P-1", "here": ran("PASS")}, {"key": "P-2", "here": ran("FAIL")}, {"key": "P-3", "here": null}],
            "reuse": [{"tests": [{"key": "T-1", "here": ran("PASS")}], "product_tests": ["P-1"]}, {"tests": [], "product_tests": []}],
            // the same test for two deltas is run once
            "delta": [{"tests": [{"key": "T-2", "here": null}]}, {"tests": [{"key": "T-2", "here": null}]}, {"tests": []}],
            "full": [{"tests": []}, {"tests": [{"key": "T-1", "here": ran("PASS")}]}],
            "to_check": 2,
        });
        let v = w.effort(&scope);
        let left: Vec<u64> = rows(&v["rows"])
            .filter_map(|r| r["left"].as_u64())
            .collect();
        assert_eq!(left, [2, 1, 1, 1, 1]);
        let all: Vec<u64> = rows(&v["rows"]).filter_map(|r| r["all"].as_u64()).collect();
        assert_eq!(all, [3, 2, 3, 2, 1]);
        assert_eq!(v["minutes"], 20 + 10 + 30 + 200);
        assert_eq!(v["to_check"], 2);
    }

    #[test]
    fn hours_are_rounded() {
        let all = [0, 10, 100, 570, 3000].map(hours);
        assert_eq!(all, ["0 h", "0.5 h", "2 h", "9.5 h", "50 h"]);
    }

    #[test]
    fn rates_are_kept_and_limited() {
        let store = Store::open(":memory:").unwrap();
        assert_eq!(rates(&store).unwrap(), Rates::default());
        let mine = Rates {
            run: 20,
            ..Default::default()
        };
        save_rates(&store, mine).unwrap();
        assert_eq!(rates(&store).unwrap(), mine);
        assert!(save_rates(&store, Rates { run: 5000, ..mine }).is_err());
    }
}
