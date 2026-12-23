//! How the figures of the products and projects changed: one point per item and day, taken when
//! it was read from Jira or compared. Kept by the app, since Jira does not tell what a project
//! looked like a month ago.
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::views::World;
use super::{Followed, Item, Map};
use crate::analyzer::Analyzer;
use crate::dates::{days_between, plus_days, Day};
use crate::store::Store;

/// Every day is kept for so long, then one day a week.
const EVERY_DAY: i64 = 100;
/// So many points are kept of an item: with one a week, about two years more.
const MOST: usize = 200;
/// An item read longer ago than this gets no point: nothing is known of today.
const FRESH_HOURS: i64 = 20;

/// The figures of an item on one day.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Point {
    pub day: String,
    pub stories: usize,
    pub with_test: usize,
    /// What the item needs or offers, and how much of it was tested successfully
    pub tested: usize,
    pub passed: usize,
    pub failed: usize,
    pub ncrs: usize,
    pub bugs: usize,
    /// Requirements a product could provide, and those that products provide
    pub asked: usize,
    pub covered: usize,
    /// Deltas that are not tested yet
    pub deltas: usize,
}

impl Point {
    fn add(&mut self, p: &Point) {
        for (a, b) in [
            (&mut self.stories, p.stories),
            (&mut self.with_test, p.with_test),
            (&mut self.tested, p.tested),
            (&mut self.passed, p.passed),
            (&mut self.failed, p.failed),
            (&mut self.ncrs, p.ncrs),
            (&mut self.bugs, p.bugs),
            (&mut self.asked, p.asked),
            (&mut self.covered, p.covered),
            (&mut self.deltas, p.deltas),
        ] {
            *a += b;
        }
    }

    /// The figures with their shares, for a page.
    fn shown(&self) -> Value {
        let share = |n: usize, all: usize| {
            (all > 0).then(|| (1000.0 * n as f64 / all as f64).round() / 10.0)
        };
        let mut v = json!(self);
        v["with_test_pct"] = json!(share(self.with_test, self.stories));
        v["passed_pct"] = json!(share(self.passed, self.tested));
        v["covered_pct"] = json!(share(self.covered, self.asked));
        v
    }
}

fn key(id: &str) -> String {
    format!("portfolio:trend:{id}")
}

/// The points of each item, oldest first.
pub type Trends = HashMap<String, Vec<Point>>;

fn points(v: Option<Value>) -> Vec<Point> {
    v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub fn load(store: &Store, map: &Map) -> Result<Trends> {
    let of = |i: &Item| Ok((i.id.clone(), points(store.get_setting(&key(&i.id))?)));
    map.items.iter().map(of).collect()
}

/// `p` added to what is kept: the last one of a day counts, and of older days one a week.
fn with(mut all: Vec<Point>, p: Point, today: Day) -> Vec<Point> {
    all.retain(|x| x.day != p.day);
    all.push(p);
    all.sort_by(|a, b| a.day.cmp(&b.day));
    // weeks of the calendar: counted from today, they would move on and lose more every day
    let start = Day::constant(2024, 1, 1);
    let mut weeks: HashSet<i64> = HashSet::new();
    all.retain(|x| match crate::dates::day(&x.day) {
        Some(d) => days_between(d, today) < EVERY_DAY || weeks.insert(days_between(start, d) / 7),
        None => false,
    });
    let extra = all.len().saturating_sub(MOST);
    all.drain(..extra);
    all
}

/// The last point on or before `day`.
fn at<'a>(all: &'a [Point], day: &str) -> Option<&'a Point> {
    all.iter().rev().find(|p| p.day.as_str() <= day)
}

/// How the items `ids` (none: all) stand today against `days` ago, together and one by one.
/// Without a point that old, the oldest day there is counts. Items added after that day are left
/// out, so that a new project does not look like a change.
pub fn view(all: &Trends, items: &[&Item], days: i64, today: Day) -> Value {
    let now = today.to_string();
    let wanted = plus_days(today, -days).to_string();
    let of = |i: &&Item| all.get(&i.id).map_or(&[][..], Vec::as_slice);
    let first = items.iter().filter_map(|i| of(i).first()).map(|p| &p.day);
    let since = match first.min() {
        Some(oldest) if *oldest < now => oldest.clone().max(wanted),
        _ => return json!({"since": null, "days": days, "items": [], "series": [], "added": 0}),
    };
    let mut known: Vec<(&&Item, &Point, &Point)> = Vec::new();
    let mut added = 0;
    for i in items {
        match (at(of(i), &since), of(i).last()) {
            (Some(a), Some(b)) => known.push((i, a, b)),
            (None, Some(_)) => added += 1,
            _ => {}
        }
    }
    let sum = |of: &mut dyn Iterator<Item = &Point>| {
        let mut s = Point::default();
        of.for_each(|p| s.add(p));
        s
    };
    let mut on: Vec<&str> = known
        .iter()
        .flat_map(|(i, ..)| of(i))
        .map(|p| p.day.as_str())
        .filter(|d| *d > since.as_str())
        .collect();
    on.push(&since);
    on.sort_unstable();
    on.dedup();
    let series: Vec<Value> = on
        .iter()
        .map(|d| {
            let mut s = sum(&mut known.iter().filter_map(|(i, ..)| at(of(i), d)));
            s.day = d.to_string();
            s.shown()
        })
        .collect();
    let each: Vec<Value> = known
        .iter()
        .map(|(i, a, b)| {
            json!({"id": i.id, "name": i.name, "kind": i.kind, "then": a.shown(), "now": b.shown()})
        })
        .collect();
    json!({
        "since": since, "days": days, "added": added, "items": each, "series": series,
        "then": sum(&mut known.iter().map(|x| x.1)).shown(),
        "now": sum(&mut known.iter().map(|x| x.2)).shown(),
    })
}

/// The line of the status report; none without an earlier day.
pub fn line(v: &Value) -> Option<String> {
    let since = v["since"].as_str()?;
    let share = |f: &str| {
        let (a, b) = (v["then"][f].as_f64()?, v["now"][f].as_f64()?);
        Some(format!("{a:.0}% → {b:.0}%"))
    };
    let mut out = Vec::new();
    out.extend(share("with_test_pct").map(|t| format!("stories with a test {t}")));
    out.extend(share("passed_pct").map(|t| format!("tested successfully {t}")));
    out.push(format!(
        "open NCRs {} → {}",
        v["then"]["ncrs"], v["now"]["ncrs"]
    ));
    Some(format!("- Since {since}: {}.", out.join(", ")))
}

impl World {
    /// The figures of an item now; none before it was read, or when that was long ago.
    fn point(&self, i: &Item, today: Day) -> Option<Point> {
        let facts = self.facts(&i.id)?;
        let read = crate::dates::time(&facts.read_at)?;
        if crate::dates::since(read).as_hours() >= FRESH_HOURS {
            return None;
        }
        let v = self.standing(i);
        let n = |a: &str, b: &str| v[a][b].as_u64().unwrap_or(0) as usize;
        let tested = ["passed", "failed", "repeat", "not_run", "no_test"];
        Some(Point {
            day: today.to_string(),
            stories: facts.stories,
            with_test: facts.with_test,
            tested: tested.iter().map(|s| n("tested", s)).sum(),
            passed: n("tested", "passed"),
            failed: n("tested", "failed"),
            ncrs: facts.open_ncrs,
            bugs: facts.open_bugs,
            asked: n("counts", "asked"),
            covered: n("counts", "covered"),
            deltas: n("deltas", "open") + n("deltas", "implemented"),
        })
    }
}

impl Analyzer {
    /// Keep today's figures of everything that was read lately.
    pub fn note_trend(&self, followed: &[Followed]) -> Result<()> {
        let w = World::load(self, followed)?;
        let today = crate::dates::today();
        let new: BTreeMap<&str, Point> = w
            .map
            .items
            .iter()
            .filter_map(|i| Some((i.id.as_str(), w.point(i, today)?)))
            .collect();
        for (id, p) in new {
            self.store.change_setting(&key(id), |old| {
                Ok(json!(with(points(old), p.clone(), today)))
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Day {
        crate::dates::day(s).unwrap()
    }
    fn p(day: &str, stories: usize, with_test: usize, ncrs: usize) -> Point {
        Point {
            day: day.into(),
            stories,
            with_test,
            tested: stories,
            passed: with_test,
            ncrs,
            ..Default::default()
        }
    }
    fn item(id: &str) -> Item {
        Item {
            id: id.into(),
            name: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_day_counts_once_and_older_days_are_kept_weekly() {
        let today = d("2026-12-23");
        let all = with(
            vec![p("2026-12-23", 1, 0, 0)],
            p("2026-12-23", 2, 1, 0),
            today,
        );
        assert_eq!(all, [p("2026-12-23", 2, 1, 0)]);
        let mut all = Vec::new();
        for n in (0..400).rev() {
            let day = plus_days(today, -n);
            all = with(all, p(&day.to_string(), 1, 1, 0), day);
        }
        let old = plus_days(today, -EVERY_DAY).to_string();
        assert_eq!(
            all.iter().filter(|x| x.day > old).count(),
            EVERY_DAY as usize
        );
        let weekly = all.iter().filter(|x| x.day <= old).count();
        assert!((40..=46).contains(&weekly), "{weekly}");
        assert!(all.len() <= MOST);
    }

    #[test]
    fn a_new_project_is_no_change_of_the_others() {
        let today = d("2026-12-23");
        let (a, b, c) = (item("A"), item("B"), item("C"));
        let all: Trends = [
            (
                "A".into(),
                vec![p("2026-11-01", 10, 5, 4), p("2026-12-20", 10, 8, 1)],
            ),
            (
                "B".into(),
                vec![p("2026-12-10", 90, 0, 9), p("2026-12-22", 90, 9, 9)],
            ),
        ]
        .into();
        let v = view(&all, &[&a, &b, &c], 30, today);
        assert_eq!(v["since"], "2026-11-23");
        assert_eq!(
            (&v["then"]["with_test_pct"], &v["now"]["with_test_pct"]),
            (&json!(50.0), &json!(80.0))
        );
        assert_eq!(
            (v["added"].as_u64(), v["items"].as_array().unwrap().len()),
            (Some(1), 1)
        );
        assert_eq!(
            line(&v).unwrap(),
            "- Since 2026-11-23: stories with a test 50% → 80%, tested successfully 50% → 80%, open NCRs 4 → 1."
        );
        // nothing is a month old: the oldest day there is
        let v = view(&all, &[&b], 30, today);
        assert_eq!(v["since"], "2026-12-10");
        assert_eq!(v["series"].as_array().unwrap().len(), 2);
        // the first day has nothing to be compared with
        let first: Trends = [("A".into(), vec![p("2026-12-23", 10, 5, 4)])].into();
        let v = view(&first, &[&a], 30, today);
        assert!(v["since"].is_null() && line(&v).is_none());
    }
}
