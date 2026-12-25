//! What is read of a product or project: its stories and requirements, their tests with the last
//! results, and the NCRs and bugs about them.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use futures::stream::{self, StreamExt};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{side_key, Item};
use crate::analyzer::{clip, coverage_map, fingerprint, Analyzer};
use crate::embed::issue_text;
use crate::models::{Issue, Link, Version};
use crate::notices::is_critical;
use crate::progress::Tracker;
use crate::reading::Tally;
use crate::release::passed;
use crate::store::Store;

/// Jira projects read side by side.
const AT_ONCE: usize = 3;
/// The text of a story or requirement that is kept to show, and the part the AI is given.
const MAX_TEXT: usize = 400;
const MAX_BODY: usize = 6000;
/// The part until 0.98.2: a longer text was compared without its end.
pub(super) const EARLIER_BODY: usize = 1500;

/// A story or requirement: what a product can do, or what a project needs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Ability {
    /// The story's key, or "document/requirement"
    pub id: String,
    /// What is shown: the story's key, or the requirement's ID
    pub key: String,
    pub text: String,
    /// The part of the product it belongs to: its component or epic, or the document's section
    pub area: String,
    pub status: String,
    pub done: bool,
    /// Fix versions
    pub versions: Vec<String>,
    pub tests: Vec<String>,
    pub issues: Vec<Trouble>,
    /// Of its text: another one means that it was changed
    pub hash: String,
    /// Issues of other projects it is linked with
    pub links: Vec<String>,
    /// The document a requirement is from
    pub doc: String,
    /// The stories that describe a requirement
    pub stories: Vec<String>,
    /// All of its text, while it is compared
    #[serde(skip)]
    pub body: String,
}

/// An NCR or bug about a story.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trouble {
    pub key: String,
    pub summary: String,
    /// "ncr" or "bug"
    pub kind: String,
    pub open: bool,
    pub severity: String,
    /// Of the highest severity (see `notices::is_critical`)
    pub critical: bool,
    pub fixed_in: Vec<String>,
    /// "link", or "text": no link says so, only the similar text
    pub how: String,
}

/// Test executions that are asked for the days of their runs.
const MOST_DATED: usize = 40;

/// A test's last result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ran {
    pub status: String,
    pub execution: String,
    /// In an execution of another Jira project, the one of the test
    pub elsewhere: bool,
    /// The day it was run (YYYY-MM-DD)
    pub day: String,
    /// The day is not known: it is the latest one it can be, by when the result was first read
    pub guess: bool,
}

impl Ran {
    /// Whether it was run before that day, with an earlier version of a product.
    pub fn is_before(&self, since: &str) -> bool {
        !self.day.is_empty() && self.day.as_str() < since
    }
}

/// What was read of an item.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Side {
    pub read_at: String,
    /// Its stories
    pub abilities: Vec<Ability>,
    /// The requirements of its specifications
    pub reqs: Vec<Ability>,
    /// The summaries of its tests
    pub tests: BTreeMap<String, String>,
    /// The last results in its own test executions, also of tests of other projects
    pub results: BTreeMap<String, Ran>,
    pub versions: Vec<Version>,
    /// Open NCRs and bugs that no story was found for (none for a part of a Jira project)
    pub loose: Vec<Trouble>,
    /// Links to issues of other projects, by issue
    pub outside: BTreeMap<String, usize>,
    pub notes: Vec<String>,
    /// When its stories count as finished and available, see `ready`
    #[serde(skip)]
    pub rule: super::ready::Rule,
    /// The statuses of its stories as read, before the rule was applied
    #[serde(skip)]
    pub statuses: Vec<super::ready::Status>,
}

impl Side {
    /// What the item needs, compared with the products it uses: its stories. The requirements of
    /// its specifications only where that was chosen, or while there are no stories yet: many of
    /// them are not in Jira.
    pub fn needs(&self, item: &Item) -> &[Ability] {
        let specs = match item.basis.as_str() {
            "specs" => true,
            "stories" => false,
            _ => !item.is_product() && self.abilities.is_empty(),
        };
        if specs && !self.reqs.is_empty() {
            &self.reqs
        } else {
            &self.abilities
        }
    }

    /// What the item can do for those that use it.
    pub fn offers(&self, item: &Item) -> &[Ability] {
        if item.basis == "specs" && !self.reqs.is_empty() {
            &self.reqs
        } else {
            &self.abilities
        }
    }

    /// The result of a test in this item's own executions.
    pub fn ran_here(&self, test: &str) -> Option<&Ran> {
        self.results.get(test).filter(|r| !r.elsewhere)
    }

    pub fn ability(&self, id: &str) -> Option<&Ability> {
        let mut all = self.abilities.iter().chain(&self.reqs);
        all.find(|a| a.id == id)
    }
}

pub fn side(store: &Store, id: &str) -> Result<Option<Side>> {
    Ok(store
        .get_setting(&side_key(id))?
        .and_then(|v| serde_json::from_value(v).ok()))
}

/// The issues of a Jira project, read once for all items in it.
pub struct Raw {
    stories: Vec<Issue>,
    tests: Vec<Issue>,
    ncrs: Vec<Issue>,
    bugs: Vec<Issue>,
    epics: HashMap<String, String>,
    results: BTreeMap<String, Ran>,
    versions: Vec<Version>,
    notes: Vec<String>,
}

fn all_links(i: &Issue) -> impl Iterator<Item = &Link> {
    i.links.iter().chain(&i.other_links)
}

pub(crate) use crate::last_results::project_of;

/// Whether the stories are better told apart by their component or by their epic: the one more
/// of them have.
fn by_component(stories: &[&Issue], epics: &HashMap<String, String>) -> bool {
    let component = stories.iter().filter(|s| !s.components.is_empty()).count();
    let epic = stories
        .iter()
        .filter(|s| epics.contains_key(&s.parent))
        .count();
    component >= epic
}

/// All that a story says besides its title.
fn body_of(s: &Issue) -> String {
    format!("{} {}", s.description, s.acceptance_criteria)
}

/// The part of it that the AI is given: of a very long one, the acceptance criteria are kept.
fn short_of(s: &Issue) -> String {
    let flat = |t: &str| t.replace('\n', " ");
    let criteria = clip(&flat(&s.acceptance_criteria), MAX_BODY / 2);
    let left = MAX_BODY - criteria.chars().count().min(MAX_BODY / 2);
    format!("{} {criteria}", clip(&flat(&s.description), left))
}

fn trouble(i: &Issue, kind: &str, how: &str, critical: &[String]) -> Trouble {
    Trouble {
        key: i.key.clone(),
        summary: clip(&i.summary, 200),
        kind: kind.into(),
        open: !i.done,
        severity: match i.severity.is_empty() {
            true => i.priority.clone(),
            false => i.severity.clone(),
        },
        critical: is_critical(i, critical),
        fixed_in: i.fix_versions.clone(),
        how: how.into(),
    }
}

impl Raw {
    /// The stories of an item.
    fn stories_of(&self, item: &Item) -> Vec<&Issue> {
        let mine = |i: &&Issue| {
            item.components.is_empty() || i.components.iter().any(|c| item.components.contains(c))
        };
        self.stories.iter().filter(mine).collect()
    }

    /// Which stories an NCR or bug is about, by the links in Jira: its own, those of the stories
    /// and those of their tests.
    fn about(&self, stories: &[&Issue], of_test: &HashMap<&str, Vec<usize>>) -> Vec<Vec<usize>> {
        let place: HashMap<&str, usize> = stories
            .iter()
            .enumerate()
            .map(|(n, s)| (s.key.as_str(), n))
            .collect();
        let mut from_story: HashMap<&str, Vec<usize>> = HashMap::new();
        for (n, s) in stories.iter().enumerate() {
            for l in all_links(s) {
                from_story.entry(l.key.as_str()).or_default().push(n);
            }
        }
        let mut from_test: HashMap<&str, Vec<usize>> = HashMap::new();
        for t in &self.tests {
            let Some(of) = of_test.get(t.key.as_str()) else {
                continue;
            };
            for l in all_links(t) {
                from_test.entry(l.key.as_str()).or_default().extend(of);
            }
        }
        let find = |i: &Issue| {
            let mut out: Vec<usize> = Vec::new();
            for l in all_links(i) {
                out.extend(place.get(l.key.as_str()));
                out.extend(of_test.get(l.key.as_str()).into_iter().flatten());
            }
            out.extend(from_story.get(i.key.as_str()).into_iter().flatten());
            out.extend(from_test.get(i.key.as_str()).into_iter().flatten());
            out.sort_unstable();
            out.dedup();
            out
        };
        self.ncrs.iter().chain(&self.bugs).map(find).collect()
    }
}

impl Analyzer {
    /// The issues of a Jira project that the portfolio needs.
    pub(crate) async fn portfolio_raw(&self, project: &str) -> Result<Raw> {
        let (fetched, ncrs, bugs, epics, versions) = tokio::join!(
            self.fetch_all(project),
            self.fetch_ncrs_noted(project),
            self.bugs_of(project),
            self.epics_of(project),
            self.jira.versions(project),
        );
        let fetched = fetched.with_context(|| format!("{project} could not be read"))?;
        let mut notes: Vec<String> = fetched.notes.clone();
        let mut all_read = versions.is_ok();
        let mut or_note = |what: &str, r: Result<Vec<Issue>>| {
            all_read &= r.is_ok();
            r.unwrap_or_else(|e| {
                notes.push(format!(
                    "{what} of {project} not read: {}",
                    crate::trouble::text(&e)
                ));
                vec![]
            })
        };
        let mut ncrs = or_note("NCRs", ncrs.map(|(n, _)| n));
        let mut bugs = or_note("Bugs", bugs);
        let is_ncr: HashSet<&str> = ncrs.iter().map(|n| n.key.as_str()).collect();
        bugs.retain(|b| !is_ncr.contains(b.key.as_str()));
        let is_bug: HashSet<&str> = bugs.iter().map(|b| b.key.as_str()).collect();
        let epics: HashMap<String, String> =
            epics.into_iter().map(|e| (e.key, e.summary)).collect();
        let mut stories = fetched.all();
        stories.retain(|s| {
            !is_ncr.contains(s.key.as_str())
                && !is_bug.contains(s.key.as_str())
                && !epics.contains_key(&s.key)
                && crate::reading::is_work(&s.issue_type)
        });
        let versions = versions.unwrap_or_default();
        if all_read {
            Tally::of(&stories, &ncrs, &bugs, &versions).save(&self.store, project)?;
        }
        let rules = &self.s.reading;
        stories.retain(|s| !rules.cancelled(s, false));
        ncrs.retain(|n| !rules.cancelled(n, true));
        bugs.retain(|b| !rules.cancelled(b, true));
        // the tests linked with a story, wherever they are and were run
        let linked: BTreeSet<String> = coverage_map(&stories, &fetched.tests)
            .into_values()
            .flat_map(|tests| tests.into_iter().map(|t| t.key))
            .collect();
        let linked: Vec<String> = linked.into_iter().collect();
        let (last, note) = self.last_results(project, &linked).await;
        notes.extend(note);
        let results = last.into_iter().map(|(t, r)| {
            let ran = Ran {
                status: crate::run_status::plain(&r.status),
                elsewhere: project_of(&r.execution) != project,
                execution: r.execution,
                day: r.day,
                guess: false,
            };
            (t, ran)
        });
        let results = results.collect();
        Ok(Raw {
            tests: fetched.tests,
            results,
            versions,
            stories,
            ncrs,
            bugs,
            epics,
            notes,
        })
    }

    /// What an item can do and needs, from the issues of its Jira project.
    pub(crate) async fn portfolio_side(&self, item: &Item, raw: &Raw) -> Result<Side> {
        let stories = raw.stories_of(item);
        let owned: Vec<Issue> = stories.iter().map(|s| (*s).clone()).collect();
        let cov = coverage_map(&owned, &raw.tests);
        let mut of_test: HashMap<&str, Vec<usize>> = HashMap::new();
        for (n, s) in stories.iter().enumerate() {
            for t in cov.get(&s.key).into_iter().flatten() {
                of_test.entry(t.key.as_str()).or_default().push(n);
            }
        }
        // NCRs and bugs: by their links, else (open ones) by the most similar story
        let critical = &self.s.critical_severities;
        let mut issues: Vec<Vec<Trouble>> = vec![vec![]; stories.len()];
        let mut lone: Vec<(&Issue, &str)> = Vec::new();
        let mut loose: Vec<Trouble> = Vec::new();
        let kinds = raw
            .ncrs
            .iter()
            .map(|i| (i, "ncr"))
            .chain(raw.bugs.iter().map(|i| (i, "bug")));
        for ((i, kind), about) in kinds.zip(raw.about(&stories, &of_test)) {
            if about.is_empty() && !i.done {
                lone.push((i, kind));
            }
            for n in about {
                issues[n].push(trouble(i, kind, "link", critical));
            }
        }
        if !lone.is_empty() && !stories.is_empty() {
            let mut texts: Vec<String> = lone.iter().map(|(i, _)| issue_text(i)).collect();
            texts.extend(stories.iter().map(|s| issue_text(s)));
            let v = self.vectors(&texts).await;
            let at = if v.embedded() {
                self.sim_thresholds().0
            } else {
                0.4
            };
            for (k, (i, kind)) in lone.iter().enumerate() {
                let near = (0..stories.len())
                    .map(|n| (n, v.sim(k, lone.len() + n)))
                    .max_by(|a, b| a.1.total_cmp(&b.1));
                match near.filter(|(_, sim)| *sim >= at) {
                    Some((n, _)) => issues[n].push(trouble(i, kind, "text", critical)),
                    // of a part, it can be about another part
                    None if item.components.is_empty() => {
                        loose.push(trouble(i, kind, "", critical))
                    }
                    None => {}
                }
            }
        }
        let component = by_component(&stories, &raw.epics);
        let area = |s: &Issue| {
            let c = s.components.first().cloned();
            let e = raw.epics.get(&s.parent).cloned();
            let both = if component { [c, e] } else { [e, c] };
            both.into_iter().flatten().next().unwrap_or_default()
        };
        let foreign = |k: &str| project_of(k) != item.project;
        let abilities: Vec<Ability> = stories
            .iter()
            .zip(issues)
            .map(|(s, issues)| {
                let body = body_of(s);
                let mut links: Vec<String> = all_links(s).map(|l| l.key.clone()).collect();
                links.retain(|k| foreign(k));
                links.dedup();
                Ability {
                    id: s.key.clone(),
                    key: s.key.clone(),
                    text: clip(&s.summary, MAX_TEXT),
                    area: area(s),
                    status: s.status.clone(),
                    done: s.done,
                    versions: s.fix_versions.clone(),
                    tests: cov
                        .get(&s.key)
                        .into_iter()
                        .flatten()
                        .map(|t| t.key.clone())
                        .collect(),
                    issues,
                    hash: fingerprint(&[&s.summary, &body])[..16].to_string(),
                    links,
                    body: short_of(s),
                    ..Default::default()
                }
            })
            .collect();
        let reqs = self.portfolio_reqs(item, &abilities)?;
        let mut outside: BTreeMap<String, usize> = BTreeMap::new();
        let of_item = stories.iter().copied();
        let own = raw.tests.iter().filter(|t| !foreign(&t.key));
        for i in of_item.chain(own).chain(&raw.ncrs).chain(&raw.bugs) {
            for l in all_links(i).filter(|l| foreign(&l.key)) {
                *outside.entry(l.key.clone()).or_default() += 1;
            }
        }
        let shown: BTreeMap<String, String> = raw
            .tests
            .iter()
            .map(|t| (t.key.clone(), clip(&t.summary, 200)))
            .collect();
        Ok(Side {
            read_at: crate::dates::stamp_exact(),
            abilities,
            reqs,
            tests: shown,
            results: raw.results.clone(),
            versions: raw.versions.clone(),
            loose,
            outside,
            notes: raw.notes.clone(),
            ..Default::default()
        })
    }

    /// The requirements of the item's specifications, with the stories that describe them.
    fn portfolio_reqs(&self, item: &Item, stories: &[Ability]) -> Result<Vec<Ability>> {
        // the documents are of the whole Jira project
        if !item.components.is_empty() {
            return Ok(vec![]);
        }
        let by_key: HashMap<&str, &Ability> = stories.iter().map(|s| (s.id.as_str(), s)).collect();
        let mut out = Vec::new();
        for d in self.spec_docs(&item.project)? {
            let doc = d["name"].as_str().unwrap_or("").to_string();
            for r in d["requirements"].as_array().into_iter().flatten() {
                if r["ignored"] == true || r["status"] == "not_requirement" {
                    continue;
                }
                let name = |f: &str| r[f].as_str().unwrap_or("").to_string();
                let of = |f: &str| -> Vec<String> {
                    let all = r[f].as_array().into_iter().flatten();
                    all.filter_map(|x| x.as_str().or(x["key"].as_str()))
                        .map(String::from)
                        .collect()
                };
                let mine: Vec<&Ability> = of("stories")
                    .iter()
                    .filter_map(|k| by_key.get(k.as_str()).copied())
                    .collect();
                let mut tests = of("tests");
                tests.extend(mine.iter().flat_map(|s| s.tests.clone()));
                tests.sort();
                tests.dedup();
                let mut issues: Vec<Trouble> = Vec::new();
                for t in mine.iter().flat_map(|s| &s.issues) {
                    if !issues.iter().any(|x| x.key == t.key) {
                        issues.push(t.clone());
                    }
                }
                let text = name("text");
                out.push(Ability {
                    id: format!("{}/{}", d["id"].as_str().unwrap_or(""), name("id")),
                    key: name("id"),
                    area: name("section"),
                    done: !mine.is_empty() && mine.iter().all(|s| s.done),
                    versions: vec![],
                    tests,
                    issues,
                    hash: fingerprint(&[&text])[..16].to_string(),
                    links: mine.iter().flat_map(|s| s.links.clone()).collect(),
                    doc: doc.clone(),
                    stories: mine.iter().map(|s| s.id.clone()).collect(),
                    text: clip(&text, MAX_TEXT),
                    body: match text.chars().count() > MAX_TEXT {
                        true => clip(&text, MAX_BODY),
                        false => String::new(),
                    },
                    ..Default::default()
                });
            }
        }
        Ok(out)
    }

    /// Read these items from Jira and keep what was read. A project that cannot be read keeps
    /// what is known of it; which and why is in the answer.
    pub(crate) async fn read_items(
        &self,
        items: &[Item],
        tracker: &Tracker,
    ) -> Result<(HashMap<String, Side>, Vec<Value>)> {
        let mut projects: Vec<&str> = items.iter().map(|i| i.project.as_str()).collect();
        projects.sort_unstable();
        projects.dedup();
        tracker.set_total(projects.len());
        let projects_read = projects.len();
        let read = |p| {
            async move {
                let sides = crate::progress::or_cancelled(self.project_sides(p, items)).await;
                tracker.batch_done(1, 0);
                (p, sides)
            }
            .boxed()
        };
        let work: Vec<_> = projects.into_iter().map(read).collect();
        let mut reading = stream::iter(work).buffer_unordered(AT_ONCE);
        let mut errors = Vec::new();
        let mut out = HashMap::new();
        while let Some((p, sides)) = reading.next().await {
            match sides {
                Ok(l) => out.extend(l),
                Err(e) if e.is::<crate::progress::Cancelled>() => return Err(e),
                Err(e) => {
                    tracing::warn!("{p} not read for the portfolio: {e:#}");
                    errors.push(json!({"project": p, "error": crate::trouble::text(&e)}));
                }
            }
        }
        errors.sort_by_key(|e| e["project"].as_str().map(String::from));
        let part = crate::diagnostics::READ;
        crate::progress::count(part, "Jira projects read", projects_read - errors.len());
        crate::progress::count(part, "Jira projects not read", errors.len());
        Ok((out, errors))
    }

    /// Fill in the days of the results of `items`. Jira is asked for them only where it matters:
    /// for tests that passed, once another version of a product is used.
    async fn date_results(&self, items: &[Item], new: &mut BTreeMap<String, Ran>) -> Result<()> {
        let map = super::saved_map(&self.store)?;
        let own = |id: &str| items.iter().any(|i| i.id == id);
        let of = map.relations.iter().filter(|r| own(&r.from));
        let since = of.map(|r| r.since.as_str()).max().unwrap_or("");
        let today = crate::dates::today();
        let earlier = today.yesterday().unwrap_or(today).to_string();
        for i in items {
            let old = side(&self.store, &i.id)?;
            // what the first reading finds was run at some time before it
            let first = old.as_ref().is_none_or(|s| s.read_at.is_empty());
            let old = old.unwrap_or_default().results;
            for (t, r) in new.iter_mut().filter(|(_, r)| r.day.is_empty()) {
                let same = |o: &&Ran| o.status == r.status && o.execution == r.execution;
                match old.get(t).filter(same) {
                    Some(o) if !o.day.is_empty() => (r.day, r.guess) = (o.day.clone(), o.guess),
                    None if !first => {}
                    _ => (r.day, r.guess) = (earlier.clone(), true),
                }
            }
        }
        let open = new.values().filter(|r| {
            let late = r.day.is_empty() || r.guess && r.is_before(since);
            !since.is_empty() && late && !r.execution.is_empty() && passed(&r.status)
        });
        let open: BTreeSet<String> = open.map(|r| r.execution.clone()).collect();
        let read = open.into_iter().take(MOST_DATED).map(|e| async move {
            let days = self.jira.run_dates(&e).await.unwrap_or_else(|x| {
                tracing::warn!("run dates of {e} not read: {x:#}");
                None
            });
            (e, days)
        });
        let read: Vec<_> = read.collect();
        let read: Vec<_> = stream::iter(read).buffer_unordered(4).collect().await;
        for (e, days) in read {
            for (t, day) in days.into_iter().flatten() {
                if let Some(r) = new.get_mut(&t).filter(|r| r.execution == e) {
                    r.day = day.chars().take(10).collect();
                    r.guess = false;
                }
            }
        }
        for r in new.values_mut().filter(|r| r.day.is_empty()) {
            (r.day, r.guess) = (today.to_string(), true);
        }
        Ok(())
    }

    /// What was read of these items last, with all of their texts: those are not kept, so they
    /// are read again. Nothing is saved.
    pub(super) async fn sides_with_texts(&self, items: &[&Item]) -> Result<HashMap<String, Side>> {
        let projects: BTreeSet<&str> = items.iter().map(|i| i.project.as_str()).collect();
        let read = projects
            .into_iter()
            .map(|p| async move { self.all_stories(p).await.map(|l| (p, l)) }.boxed());
        let read: Vec<_> = read.collect();
        let mut reading = stream::iter(read).buffer_unordered(AT_ONCE);
        let mut out = HashMap::new();
        while let Some(read) = reading.next().await {
            let (project, stories) = read?;
            let texts: HashMap<&str, String> = (stories.iter())
                .map(|s| (s.key.as_str(), short_of(s)))
                .collect();
            for i in items.iter().filter(|i| i.project == project) {
                let Some(mut side) = side(&self.store, &i.id)? else {
                    continue;
                };
                for a in &mut side.abilities {
                    a.body = texts.get(a.id.as_str()).cloned().unwrap_or_default();
                }
                side.reqs = self.portfolio_reqs(i, &side.abilities)?;
                out.insert(i.id.clone(), side);
            }
        }
        Ok(out)
    }

    /// The items of one Jira project, read and kept.
    async fn project_sides(&self, project: &str, items: &[Item]) -> Result<Vec<(String, Side)>> {
        let mut raw = self.portfolio_raw(project).await?;
        self.date_results(items, &mut raw.results).await?;
        let mut out = Vec::new();
        for i in items.iter().filter(|i| i.project == project) {
            let side = self.portfolio_side(i, &raw).await?;
            self.store.put_setting(&side_key(&i.id), &json!(side))?;
            out.push((i.id.clone(), side));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_acceptance_criteria_of_a_long_story_are_kept() {
        let story = |description: String| Issue {
            description,
            acceptance_criteria: "- Shown within 2 s".into(),
            ..Default::default()
        };
        let text = short_of(&story("Tracks are shown.\nAll of them.".into()));
        assert_eq!(text, "Tracks are shown. All of them. - Shown within 2 s");
        let text = short_of(&story("long ".repeat(3000)));
        assert!(text.ends_with("- Shown within 2 s"));
        let most = MAX_BODY + 30;
        assert!((EARLIER_BODY..most).contains(&text.chars().count()));
    }

    #[test]
    fn stories_are_compared_unless_specifications_were_chosen() {
        let one = |id: &str| Ability {
            id: id.into(),
            ..Default::default()
        };
        let mut side = Side {
            abilities: vec![one("K-1")],
            reqs: vec![one("doc/R-1")],
            ..Default::default()
        };
        let mut item = Item::default();
        assert_eq!(side.needs(&item)[0].id, "K-1");
        item.basis = "specs".into();
        assert_eq!(side.needs(&item)[0].id, "doc/R-1");
        // nothing in Jira yet: what the specifications say
        item.basis = String::new();
        side.abilities.clear();
        assert_eq!(side.needs(&item)[0].id, "doc/R-1");
        item.basis = "stories".into();
        assert!(side.needs(&item).is_empty());
    }
}
