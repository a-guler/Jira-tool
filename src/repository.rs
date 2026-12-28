//! The test repository: the folders of a project's tests, and one test to look at and change.
//!
//! The folders are kept in this app: Xray's own repository often may not be changed by the team
//! that writes the tests. Nothing here is written to Jira but a changed test, as approved.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::bugs::steps_from_description;
use crate::config::JiraDeployment;
use crate::jira::FieldChange;
use crate::models::{Issue, TestStep};
use crate::store::Store;
use crate::test_update::with_steps;

const MAX_FOLDERS: usize = 500;
const MAX_NAME: usize = 80;
/// Folders in folders, at most.
const MAX_DEPTH: usize = 6;
/// A suggested folder with at least this many tests is divided further.
const DIVIDED: usize = 10;

/// The spellings asked for in a search, which takes whole labels only.
const OBSOLETE: &str = "obsolete, Obsolete, OBSOLETE, obsolote, Obsolote";

/// A label that says a test is no longer used ("obsolete", also misspelt).
pub fn obsolete(labels: &[String]) -> bool {
    let old = |l: &String| l.trim().to_lowercase().starts_with("obsol");
    labels.iter().any(old)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub name: String,
    /// The folder it is in; empty: none.
    #[serde(default)]
    pub parent: String,
}

/// The folders of a project and the folder of each test.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folders {
    pub folders: Vec<Folder>,
    pub tests: BTreeMap<String, String>,
}

/// A folder with its tests, by name: a suggestion, or one from a colleague's file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tree {
    pub name: String,
    pub tests: Vec<String>,
    pub parts: Vec<Tree>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Change {
    Create {
        name: String,
        #[serde(default)]
        parent: String,
    },
    Rename {
        id: String,
        name: String,
    },
    Move {
        id: String,
        #[serde(default)]
        parent: String,
    },
    /// Its tests and folders go to the folder it is in.
    Delete {
        id: String,
    },
    /// Put tests into a folder; empty: into none.
    Put {
        tests: Vec<String>,
        #[serde(default)]
        folder: String,
    },
    /// Make folders with their tests. Tests that are in a folder already stay there.
    Fill {
        folders: Vec<Tree>,
    },
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

impl Folders {
    fn has(&self, id: &str) -> bool {
        self.folders.iter().any(|f| f.id == id)
    }

    /// The folders from the top down to `id`.
    fn path(&self, id: &str) -> Vec<&Folder> {
        let mut out: Vec<&Folder> = vec![];
        let mut at = id;
        while let Some(f) = self.folders.iter().find(|f| f.id == at) {
            if out.iter().any(|x| x.id == f.id) {
                break;
            }
            out.insert(0, f);
            at = &f.parent;
        }
        out
    }

    fn child(&self, parent: &str, name: &str) -> Option<&Folder> {
        let mut of = self.folders.iter().filter(|f| f.parent == parent);
        of.find(|f| same_name(&f.name, name))
    }

    /// `name`, when a folder in `parent` can be called so. `but`: the folder that is renamed.
    fn free_name(&self, parent: &str, name: &str, but: &str) -> Result<String> {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            bail!("enter a name for the folder");
        }
        if name.chars().count() > MAX_NAME {
            bail!("the name of the folder is too long");
        }
        if self.child(parent, &name).is_some_and(|f| f.id != but) {
            bail!("there is a folder \"{name}\" here already");
        }
        Ok(name)
    }

    fn may_be_in(&self, parent: &str) -> Result<()> {
        if !parent.is_empty() && !self.has(parent) {
            bail!("this folder does not exist any more");
        }
        if self.path(parent).len() >= MAX_DEPTH {
            bail!("folders can be {MAX_DEPTH} levels deep at most");
        }
        Ok(())
    }

    fn create(&mut self, parent: &str, name: &str) -> Result<String> {
        self.may_be_in(parent)?;
        let name = self.free_name(parent, name, "")?;
        if self.folders.len() >= MAX_FOLDERS {
            bail!("a project can have {MAX_FOLDERS} folders at most");
        }
        let number = |f: &Folder| f.id.trim_start_matches('f').parse::<u64>().unwrap_or(0);
        let last = self.folders.iter().map(number).max().unwrap_or(0);
        let id = format!("f{}", last + 1);
        self.folders.push(Folder {
            id: id.clone(),
            name,
            parent: parent.into(),
        });
        Ok(id)
    }

    fn fill(&mut self, parent: &str, all: &[Tree]) -> Result<()> {
        for t in all {
            let id = match self.child(parent, &t.name) {
                Some(f) => f.id.clone(),
                None => self.create(parent, &t.name)?,
            };
            for test in &t.tests {
                let test = test.trim().to_uppercase();
                if !test.is_empty() {
                    self.tests.entry(test).or_insert_with(|| id.clone());
                }
            }
            self.fill(&id, &t.parts)?;
        }
        Ok(())
    }

    /// How deep the folders in `id` go.
    fn height(&self, id: &str) -> usize {
        let deep = |f: &&Folder| self.path(&f.id).iter().any(|p| p.id == id);
        let of = self.folders.iter().filter(deep);
        let deepest = of.map(|f| self.path(&f.id).len()).max().unwrap_or(0);
        deepest.saturating_sub(self.path(id).len())
    }

    pub fn change(&mut self, c: Change) -> Result<()> {
        let gone = "this folder does not exist any more";
        match c {
            Change::Create { name, parent } => {
                self.create(&parent, &name)?;
            }
            Change::Rename { id, name } => {
                let Some(f) = self.folders.iter().find(|f| f.id == id) else {
                    bail!(gone);
                };
                let name = self.free_name(&f.parent, &name, &id)?;
                let of = self.folders.iter_mut().filter(|f| f.id == id);
                of.for_each(|f| f.name = name.clone());
            }
            Change::Move { id, parent } => {
                let Some(f) = self.folders.iter().find(|f| f.id == id).cloned() else {
                    bail!(gone);
                };
                self.may_be_in(&parent)?;
                if self.path(&parent).iter().any(|p| p.id == id) {
                    bail!("a folder cannot be moved into itself");
                }
                if self.path(&parent).len() + 1 + self.height(&id) > MAX_DEPTH {
                    bail!("folders can be {MAX_DEPTH} levels deep at most");
                }
                self.free_name(&parent, &f.name, &id)?;
                let of = self.folders.iter_mut().filter(|f| f.id == id);
                of.for_each(|f| f.parent = parent.clone());
            }
            Change::Delete { id } => {
                let Some(f) = self.folders.iter().find(|f| f.id == id).cloned() else {
                    bail!(gone);
                };
                self.folders.retain(|x| x.id != id);
                let inner: Vec<Folder> = {
                    let of = self.folders.iter().filter(|x| x.parent == id);
                    of.cloned().collect()
                };
                for i in inner {
                    // one of the same name there: they become one
                    let there = self.child(&f.parent, &i.name).map(|x| x.id.clone());
                    match there {
                        Some(to) => self.join(&i.id, &to),
                        None => {
                            let of = self.folders.iter_mut().filter(|x| x.id == i.id);
                            of.for_each(|x| x.parent = f.parent.clone());
                        }
                    }
                }
                self.move_tests(&id, &f.parent);
            }
            Change::Put { tests, folder } => {
                if !folder.is_empty() && !self.has(&folder) {
                    bail!(gone);
                }
                for t in tests {
                    match folder.is_empty() {
                        true => self.tests.remove(&t),
                        false => self.tests.insert(t, folder.clone()),
                    };
                }
            }
            Change::Fill { folders } => self.fill("", &folders)?,
        }
        Ok(())
    }

    fn move_tests(&mut self, from: &str, to: &str) {
        if to.is_empty() {
            self.tests.retain(|_, f| f != from);
        } else {
            let of = self.tests.values_mut().filter(|f| *f == from);
            of.for_each(|f| *f = to.to_string());
        }
    }

    /// Everything in `from` goes into `to`.
    fn join(&mut self, from: &str, to: &str) {
        self.move_tests(from, to);
        self.folders.retain(|f| f.id != from);
        let inner: Vec<Folder> = {
            let of = self.folders.iter().filter(|f| f.parent == from);
            of.cloned().collect()
        };
        for i in inner {
            match self.child(to, &i.name).map(|f| f.id.clone()) {
                Some(there) => self.join(&i.id, &there),
                None => {
                    let of = self.folders.iter_mut().filter(|f| f.id == i.id);
                    of.for_each(|f| f.parent = to.to_string());
                }
            }
        }
    }

    /// The folders by name, for a file.
    pub fn trees(&self, parent: &str) -> Vec<Tree> {
        let of = self.folders.iter().filter(|f| f.parent == parent);
        of.map(|f| Tree {
            name: f.name.clone(),
            tests: {
                let in_it = self.tests.iter().filter(|(_, x)| **x == f.id);
                in_it.map(|(t, _)| t.clone()).collect()
            },
            parts: self.trees(&f.id),
        })
        .collect()
    }

    /// How many folders and placed tests `other` has that are not here.
    pub fn lacks(&self, other: &Folders) -> usize {
        let new = |t: &&String| !self.tests.contains_key(*t);
        let tests = other.tests.keys().filter(new).count();
        let names = |f: &Folders, id: &str| -> Vec<String> {
            let of = f.path(id).into_iter().map(|p| p.name.to_lowercase());
            of.collect()
        };
        let mine: BTreeSet<Vec<String>> = {
            let of = self.folders.iter().map(|f| names(self, &f.id));
            of.collect()
        };
        let folders = other.folders.iter().map(|f| names(other, &f.id));
        tests + folders.filter(|p| !mine.contains(p)).count()
    }
}

/// A test, for the suggestion of folders.
#[derive(Clone, Debug, Default)]
pub struct Place {
    pub test: String,
    /// The component of its stories, else its own.
    pub component: String,
    /// The epic of its story, by name.
    pub epic: String,
}

/// Folders by component, large ones divided by epic; by epic where components say nothing.
pub fn suggest(tests: &[Place]) -> Vec<Tree> {
    let named = |t: &&Place| !t.component.is_empty();
    let components: BTreeSet<&str> = {
        let of = tests.iter().filter(named).map(|t| t.component.as_str());
        of.collect()
    };
    let by_component = components.len() > 1;
    let mut top: BTreeMap<&str, Vec<&Place>> = BTreeMap::new();
    for t in tests {
        let name = match by_component && !t.component.is_empty() {
            true => &t.component,
            false => &t.epic,
        };
        let name = if name.is_empty() { &t.component } else { name };
        if !name.is_empty() {
            top.entry(name).or_default().push(t);
        }
    }
    let of = top.into_iter().map(|(name, l)| {
        let mut parts: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for t in l.iter().filter(|t| !t.epic.is_empty() && t.epic != name) {
            parts.entry(&t.epic).or_default().push(t.test.clone());
        }
        parts.retain(|_, l| l.len() > 1);
        if l.len() < DIVIDED || parts.len() < 2 {
            parts.clear();
        }
        let inside: BTreeSet<&String> = parts.values().flatten().collect();
        let rest = l.iter().filter(|t| !inside.contains(&t.test));
        Tree {
            name: name.chars().take(MAX_NAME).collect(),
            tests: rest.map(|t| t.test.clone()).collect(),
            parts: {
                let of = parts.iter().map(|(n, l)| Tree {
                    name: n.chars().take(MAX_NAME).collect(),
                    tests: l.clone(),
                    parts: vec![],
                });
                of.collect()
            },
        }
    });
    of.collect()
}

fn setting(project: &str) -> String {
    format!("folders:{project}")
}

pub fn folders(store: &Store, project: &str) -> Result<Folders> {
    let kept = store.get_setting(&setting(project))?;
    Ok(kept
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

pub fn change_folders(store: &Store, project: &str, c: Change) -> Result<Folders> {
    let new = store.change_setting(&setting(project), |old| {
        let mut f: Folders = match old {
            Some(v) => serde_json::from_value(v)?,
            None => Folders::default(),
        };
        f.change(c)?;
        Ok(json!(f))
    })?;
    Ok(serde_json::from_value(new)?)
}

/// Take over the folders of a colleague's file: what is not here is added; with `replace` they
/// take the place of those here.
pub fn import_folders(store: &Store, project: &str, new: &[Tree], replace: bool) -> Result<()> {
    if replace {
        let mut f = Folders::default();
        f.fill("", new)?;
        return store.put_setting(&setting(project), &json!(f));
    }
    let folders = new.to_vec();
    change_folders(store, project, Change::Fill { folders }).map(|_| ())
}

/// What can be changed on a test besides its steps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fields {
    pub title: String,
    pub priority: String,
    pub components: Vec<String>,
    pub labels: Vec<String>,
    /// The text of its precondition field; None: it has none that can be changed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preconditions: Option<String>,
}

impl Fields {
    fn of(i: &Issue) -> Fields {
        Fields {
            title: i.summary.clone(),
            priority: i.priority.clone(),
            components: i.components.clone(),
            labels: i.labels.clone(),
            preconditions: None,
        }
    }

    fn clean(self) -> Result<Fields> {
        let list = |l: Vec<String>| {
            let mut out: Vec<String> = vec![];
            for x in l.into_iter().map(|x| x.trim().to_string()) {
                if !x.is_empty() && !out.contains(&x) {
                    out.push(x);
                }
            }
            out
        };
        let title = self.title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            bail!("the test needs a title");
        }
        if title.chars().count() > 255 {
            bail!("the title is too long: Jira takes 255 characters");
        }
        let labels = list(self.labels);
        if let Some(l) = labels.iter().find(|l| l.contains(char::is_whitespace)) {
            bail!("a label cannot have spaces: {l}");
        }
        Ok(Fields {
            title,
            priority: self.priority.trim().into(),
            components: list(self.components),
            labels,
            preconditions: self.preconditions.map(|p| p.trim().to_string()),
        })
    }

    /// The changes from these to `new`.
    fn changes(&self, new: &Fields) -> Vec<FieldChange> {
        let set = |l: &[String]| l.iter().cloned().collect::<BTreeSet<_>>();
        let mut out = vec![];
        if self
            .title
            .split_whitespace()
            .ne(new.title.split_whitespace())
        {
            out.push(FieldChange::Title(new.title.clone()));
        }
        if self.priority != new.priority && !new.priority.is_empty() {
            out.push(FieldChange::Priority(new.priority.clone()));
        }
        if set(&self.components) != set(&new.components) {
            out.push(FieldChange::Components(new.components.clone()));
        }
        if set(&self.labels) != set(&new.labels) {
            out.push(FieldChange::Labels(new.labels.clone()));
        }
        out
    }
}

/// A test as it was shown and as it should be. Steps are left out where they stay.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Edit {
    pub was: Fields,
    pub now: Fields,
    pub steps_were: Vec<TestStep>,
    pub steps: Option<Vec<TestStep>>,
}

impl Edit {
    /// Nothing changed yet.
    fn same(f: Fields) -> Edit {
        Edit {
            was: f.clone(),
            now: f,
            ..Edit::default()
        }
    }
}

/// The label the app sets on a test that is no longer used.
const RETIRED: &str = "obsolete";

/// What is changed on several tests at once. Everything else on them stays.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Many {
    pub priority: String,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub add_components: Vec<String>,
    pub remove_components: Vec<String>,
    /// true: no longer used; false: used again
    pub obsolete: Option<bool>,
}

impl Many {
    fn on(&self, was: &Fields) -> Result<Fields> {
        let list = |have: &[String], add: &[String], remove: &[String]| {
            let gone = |x: &&String| !remove.iter().any(|r| r.trim() == x.as_str());
            let mut out: Vec<String> = have.iter().filter(gone).cloned().collect();
            out.extend(add.iter().cloned());
            out
        };
        let mut now = was.clone();
        now.components = list(
            &was.components,
            &self.add_components,
            &self.remove_components,
        );
        now.labels = list(&was.labels, &self.add_labels, &self.remove_labels);
        match self.obsolete {
            Some(true) if !obsolete(&now.labels) => now.labels.push(RETIRED.into()),
            Some(false) => now.labels.retain(|l| !obsolete(std::slice::from_ref(l))),
            _ => {}
        }
        if !self.priority.trim().is_empty() {
            now.priority = self.priority.clone();
        }
        now.clean()
    }
}

/// Two tests that check the same thing, made one.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Merge {
    pub keep: String,
    pub drop: String,
    pub steps_were: Vec<TestStep>,
    /// The steps of the kept test with those taken over; none: they stay as they are
    pub steps: Option<Vec<TestStep>>,
    /// Stories that only the other test verifies
    pub stories: Vec<String>,
    /// Test sets of the other test, and whether the kept one is in them already
    pub sets: Vec<(String, bool)>,
}

/// Where the steps of a test are and whether the app can write them.
enum Steps {
    /// In the test tool, or none yet
    Tool(Vec<TestStep>),
    Description(Vec<TestStep>),
    /// Shown only, with the reason
    Fixed(Vec<TestStep>, &'static str),
}

impl Analyzer {
    /// Take out the links to tests of the project that are no longer used: they test nothing.
    pub async fn unlink_obsolete(&self, project: &str, issues: &mut [Issue]) {
        let is_test = |t: &str| t.eq_ignore_ascii_case(self.s.test_issue_type.trim());
        let links = |i: &Issue| i.links.iter().any(|l| is_test(&l.issue_type));
        if !issues.iter().any(links) {
            return;
        }
        let q = format!(
            "project = \"{project}\" AND issuetype = \"{}\" AND labels in ({OBSOLETE}) ORDER BY key",
            self.s.test_issue_type
        );
        let old: BTreeSet<String> = match self.jira.search(&q, 5000).await {
            Ok(l) => {
                let of = l.into_iter().filter(|t| obsolete(&t.labels));
                of.map(|t| t.key).collect()
            }
            Err(e) => return tracing::warn!("obsolete tests of {project} not read: {e:#}"),
        };
        for i in issues.iter_mut() {
            i.links.retain(|l| !old.contains(&l.key));
        }
    }

    async fn steps_place(&self, test: &Issue) -> Steps {
        const ELSE: &str = "These steps cannot be written by the app. Change them in Jira.";
        let cloud = !self.s.demo_mode && self.s.jira_deployment == JiraDeployment::Cloud;
        match self.jira.test_steps(&test.key).await {
            Err(e) => {
                tracing::warn!("steps of {} not read: {e:#}", test.key);
                return Steps::Fixed(vec![], "The steps could not be read from the test tool.");
            }
            Ok(l) if !l.is_empty() && cloud => return Steps::Fixed(l, ELSE),
            Ok(l) if !l.is_empty() => return Steps::Tool(l),
            Ok(_) => {}
        }
        let written = steps_from_description(&test.description);
        if !written.is_empty() {
            return match with_steps(&test.description, &written) {
                Some(_) => Steps::Description(written),
                None => Steps::Fixed(written, ELSE),
            };
        }
        // a Gherkin scenario is kept in a field of its own
        let one = [test.key.clone()];
        let other = self.jira.steps_of(&one).await.unwrap_or_default();
        match other.into_values().next().filter(|l| !l.is_empty()) {
            Some(l) => Steps::Fixed(l, ELSE),
            None if cloud => Steps::Fixed(vec![], ELSE),
            None => Steps::Tool(vec![]),
        }
    }

    /// What can be changed on a test, or why its steps cannot be.
    pub(crate) async fn editable(&self, test: &str) -> Result<(Fields, Vec<TestStep>)> {
        let (issue, own) = tokio::join!(self.issue(test), self.jira.precondition_text(test));
        let issue = issue?;
        let mut fields = Fields::of(&issue);
        fields.preconditions = own.unwrap_or_default().map(|t| t.trim().to_string());
        match self.steps_place(&issue).await {
            Steps::Tool(l) | Steps::Description(l) => Ok((fields, l)),
            Steps::Fixed(_, why) => bail!("{why}"),
        }
    }

    /// One test with all that is shown and can be changed on its page.
    pub async fn repository_test(&self, test: &str) -> Result<Value> {
        let project = crate::last_results::project_of(test).to_string();
        let (issue, own, runs, before, priorities, components) = tokio::join!(
            self.issue(test),
            self.jira.precondition_text(test),
            self.jira.runs_of_test(test),
            self.jira.test_preconditions(test),
            self.jira.priorities(),
            self.jira.components(&project),
        );
        let issue = issue?;
        let mut fields = Fields::of(&issue);
        fields.preconditions = own.unwrap_or_default().map(|t| t.trim().to_string());
        // those that are issues of their own are only shown
        let mut before = before.unwrap_or_default();
        before.retain(|t| fields.preconditions.as_deref() != Some(t.trim()));
        let (steps, place, fixed) = match self.steps_place(&issue).await {
            Steps::Tool(l) => (l, "tool", None),
            Steps::Description(l) => (l, "description", None),
            Steps::Fixed(l, why) => (l, "", Some(why)),
        };
        let mut runs = runs.ok().flatten().unwrap_or_default();
        runs.retain(|r| crate::release::is_result(&r.status));
        if runs.is_empty() {
            // the test tool does not tell: the recent executions of the project
            let recent = self.recent_execution_runs(&project, "").await;
            for (execution, l) in &recent.runs {
                let mine = l.iter().filter(|r| r.test == issue.key);
                let mine = mine.filter(|r| crate::release::is_result(&r.status));
                runs.extend(mine.map(|r| {
                    let day = recent.days.get(&(execution.clone(), r.test.clone()));
                    crate::release::LastRun {
                        status: r.status.clone(),
                        execution: execution.clone(),
                        day: day.cloned().unwrap_or_default(),
                    }
                }));
            }
        }
        runs.sort_by(|a, b| {
            let of = |r: &crate::release::LastRun| {
                (r.day.clone(), crate::testsets::key_order(&r.execution))
            };
            of(b).cmp(&of(a))
        });
        runs.truncate(50);
        // the names of the test runs
        let mut execs = std::collections::BTreeMap::new();
        let of = runs.iter().filter(|r| !r.execution.is_empty());
        let of = of.map(|r| r.execution.clone()).collect();
        self.read_keys(of, &mut execs).await;
        let name = |k: &str| execs.get(k).map(|i| i.summary.as_str()).unwrap_or("");
        let runs: Vec<Value> = {
            let of = runs.iter().map(|r| {
                json!({"execution": r.execution, "name": name(&r.execution), "day": r.day,
                       "status": r.status, "kind": crate::run_status::kind(&r.status)})
            });
            of.collect()
        };
        // a description that is more than the steps is shown too
        let text = match place {
            "description" => String::new(),
            _ => issue.description.trim().chars().take(4000).collect(),
        };
        Ok(json!({
            "key": issue.key, "fields": fields, "status": issue.status,
            "description": text, "steps": steps, "steps_in": place, "steps_fixed": fixed,
            "preconditions": before, "runs": runs,
            "priorities": priorities.unwrap_or_default(),
            "components": components.unwrap_or_default(), "updated": issue.updated,
        }))
    }

    /// Write the approved changes of a test. Nothing is written when somebody changed the same
    /// field in Jira meanwhile. What was written before an error is told with it.
    pub async fn edit_test(&self, project: &str, test: &str, e: Edit) -> Result<Value> {
        let now = e.now.clean()?;
        let changes = e.was.changes(&now);
        let trimmed = |p: &Option<String>| p.as_ref().map(|p| p.trim().to_string());
        let before = trimmed(&e.was.preconditions);
        let first = now
            .preconditions
            .clone()
            .filter(|p| before.as_ref().is_some_and(|b| b != p));
        if changes.is_empty() && e.steps.is_none() && first.is_none() {
            bail!("nothing was changed");
        }
        let issue = self.issue(test).await?;
        let there = Fields::of(&issue).changes(&e.was);
        let other = changes.iter().find(|c| {
            let same = |x: &&FieldChange| x.name() == c.name();
            there.iter().any(|x| same(&x))
        });
        if let Some(c) = other {
            bail!(
                "the {} of {test} was changed in Jira meanwhile. Open the test again",
                c.name()
            );
        }
        if first.is_some() && trimmed(&self.jira.precondition_text(test).await?) != before {
            bail!(
                "the preconditions of {test} were changed in Jira meanwhile. Open the test again"
            );
        }
        let mut saved: Vec<&str> = vec![];
        if let Some(steps) = e.steps {
            match e.steps_were.is_empty() {
                true => self.first_steps(project, &issue, steps).await?,
                false => {
                    self.update_test(project, test, &e.steps_were, steps)
                        .await?;
                }
            }
            saved.push("steps");
        }
        let mut failed = None;
        if !changes.is_empty() {
            let _writing = self.store.begin_write(project, "changing a test")?;
            for c in &changes {
                if self.s.dry_run {
                    tracing::info!("[dry-run] would change the {} of {test}", c.name());
                } else if let Err(err) = self.jira.set_field(test, c).await {
                    if saved.is_empty() {
                        return Err(err);
                    }
                    failed = Some(json!({"field": c.name(), "why": format!("{err:#}")}));
                    break;
                }
                saved.push(c.name());
            }
        }
        if let (Some(text), None) = (first, &failed) {
            match self.write_preconditions(project, test, &text).await {
                Ok(()) => saved.push("preconditions"),
                Err(err) if saved.is_empty() => return Err(err),
                Err(err) => {
                    failed = Some(json!({"field": "preconditions", "why": format!("{err:#}")}));
                }
            }
        }
        Ok(json!({"dry_run": self.s.dry_run, "saved": saved, "failed": failed}))
    }

    async fn write_preconditions(&self, project: &str, test: &str, text: &str) -> Result<()> {
        let Some((id, name)) = self.jira.precondition_field().await? else {
            bail!("Jira has no field for preconditions any more");
        };
        let _writing = self.store.begin_write(project, "changing a test")?;
        if self.s.dry_run {
            tracing::info!("[dry-run] would write {name} of {test}");
            return Ok(());
        }
        self.jira.set_text(test, &id, text).await
    }

    /// Change several tests in the same way. What Jira refuses for one test does not stop the
    /// others: `failed` says why.
    pub async fn edit_tests(&self, project: &str, tests: &[String], m: &Many) -> Result<Value> {
        let q = format!("key in ({})", tests.join(", "));
        let found = self.jira.search(&q, tests.len()).await?;
        let _writing = self.store.begin_write(project, "changing tests")?;
        let (mut changed, mut same, mut failed) = (vec![], vec![], vec![]);
        for key in tests {
            let is = |i: &&Issue| {
                &i.key == key
                    && i.issue_type
                        .eq_ignore_ascii_case(self.s.test_issue_type.trim())
            };
            let Some(issue) = found.iter().find(is) else {
                failed.push(json!({"test": key, "why": "the test was not found in Jira"}));
                continue;
            };
            let was = Fields::of(issue);
            let now = m.on(&was)?;
            let changes = was.changes(&now);
            if changes.is_empty() {
                same.push(key);
                continue;
            }
            let mut refused = None;
            for c in &changes {
                if self.s.dry_run {
                    tracing::info!("[dry-run] would change the {} of {key}", c.name());
                } else if let Err(e) = self.jira.set_field(key, c).await {
                    refused = Some(format!("{}: {e:#}", c.name()));
                    break;
                }
            }
            match refused {
                Some(why) => failed.push(json!({"test": key, "why": why})),
                None => changed.push(json!({"test": key, "fields": now})),
            }
        }
        Ok(json!({"dry_run": self.s.dry_run, "changed": changed, "same": same, "failed": failed}))
    }

    /// Link a test with what it covers, as the link rules or the setting say.
    pub async fn link_test(&self, test: &str, to: &str) -> Result<()> {
        let keys = [to.to_string()].into();
        let kinds = crate::linkrules::types_of(self.jira.as_ref(), &self.s.link_rules, &keys).await;
        crate::linkrules::connect(
            self.jira.as_ref(),
            &self.s.link_rules,
            &["covers", "verifies", "other"],
            (test, &self.s.test_issue_type),
            (to, kinds.get(to).map(String::as_str).unwrap_or_default()),
            &self.s.test_link_type,
        )
        .await
    }

    /// The link type for "is the same as", if Jira has one.
    async fn same_link(&self) -> Option<String> {
        let kinds = self.jira.link_kinds().await.unwrap_or_default();
        let named = |w: &str| {
            let of = kinds
                .iter()
                .find(|k| k.name.to_lowercase().starts_with(w) || k.outward.starts_with(w));
            of.map(|k| k.name.clone())
        };
        named("duplicate").or_else(|| named("relate"))
    }

    /// Merge two tests. The kept one takes over the approved steps, the stories and the test sets
    /// of the other one, which gets the label for obsolete tests last: when something before is
    /// refused, both tests are still in use. `done` tells what was written.
    pub async fn merge_tests(&self, project: &str, m: Merge) -> Result<Value> {
        let (keep, drop) = (m.keep.as_str(), m.drop.as_str());
        if keep == drop {
            bail!("choose two different tests");
        }
        let drop_steps = m.steps.is_some();
        if let Some(steps) = m.steps {
            let e = Edit {
                steps_were: m.steps_were,
                steps: Some(steps),
                ..Edit::same(Fields::of(&self.issue(keep).await?))
            };
            self.edit_test(project, keep, e).await?;
        }
        let mut done = vec![];
        if drop_steps {
            done.push("steps");
        }
        let dry = self.s.dry_run;
        let result = |done: Vec<&str>, failed: Option<String>| json!({"dry_run": dry, "done": done, "failed": failed});
        if dry {
            tracing::info!("[dry-run] would merge {drop} into {keep}");
            return Ok(result(done, None));
        }
        {
            let _writing = self.store.begin_write(project, "merging tests")?;
            for s in &m.stories {
                if let Err(e) = self.link_test(keep, s).await {
                    return Ok(result(done, Some(format!("{s}: {e:#}"))));
                }
            }
            if !m.stories.is_empty() {
                done.push("stories");
            }
            let gone = [drop.to_string()];
            for (set, there) in &m.sets {
                let add = if *there {
                    vec![]
                } else {
                    vec![keep.to_string()]
                };
                let r = self.jira.change_test_set(set, &add, &gone);
                if let Err(e) = r.await {
                    return Ok(result(done, Some(format!("{set}: {e:#}"))));
                }
            }
            if !m.sets.is_empty() {
                done.push("sets");
            }
            // only a hint for the reader in Jira: the merge does not depend on it
            if let Some(kind) = self.same_link().await {
                match self.jira.link(drop, keep, &kind).await {
                    Ok(()) => done.push("link"),
                    Err(e) => tracing::warn!("{drop} not linked with {keep}: {e:#}"),
                }
            }
        }
        let old = Many {
            obsolete: Some(true),
            ..Many::default()
        };
        let r = self.edit_tests(project, &[drop.to_string()], &old).await?;
        if let Some(why) = r["failed"][0]["why"].as_str() {
            return Ok(result(done, Some(format!("{drop}: {why}"))));
        }
        done.push("obsolete");
        Ok(result(done, None))
    }

    /// Give a test without steps its first ones: in the test tool, else in its description.
    async fn first_steps(&self, project: &str, test: &Issue, steps: Vec<TestStep>) -> Result<()> {
        let steps = crate::test_update::checked(steps)?;
        let _writing = self.store.begin_write(project, "changing a test")?;
        match self.steps_place(test).await {
            Steps::Tool(l) if l.is_empty() => {}
            Steps::Fixed(_, why) => bail!("{why}"),
            _ => bail!(
                "the steps of {} were changed in Jira meanwhile. Open the test again",
                test.key
            ),
        }
        if self.s.dry_run {
            tracing::info!(
                "[dry-run] would write {} steps to {}",
                steps.len(),
                test.key
            );
            return Ok(());
        }
        if self.jira.add_test_steps(&test.key, &steps).await?.is_none() {
            let table = "h3. Steps\n||#||Action||Expected result||\n|1|x|x|";
            let text = with_steps(table, &steps).unwrap_or_default();
            let text = format!("{}\n\n{text}", test.description.trim_end());
            let text = text.trim_start();
            self.jira.change_description(&test.key, text).await?;
        }
        Ok(())
    }

    /// The names of the epics of these stories, by key.
    pub(crate) async fn epic_names(&self, stories: &[Issue]) -> BTreeMap<String, String> {
        let keys: BTreeSet<&str> = {
            let of = stories.iter().map(|s| s.parent.as_str());
            of.filter(|k| !k.is_empty()).collect()
        };
        let keys: Vec<&str> = keys.into_iter().collect();
        let mut out = BTreeMap::new();
        for part in keys.chunks(100) {
            let q = format!("key in ({})", part.join(", "));
            match self.jira.search(&q, part.len()).await {
                Ok(l) => out.extend(l.into_iter().map(|i| (i.key, i.summary))),
                Err(e) => tracing::warn!("epics not read: {e:#}"),
            }
        }
        out
    }

    /// The tests in whose description or steps `words` occurs.
    pub async fn tests_with(&self, project: &str, words: &str) -> Result<Vec<String>> {
        let words = words.trim().to_lowercase();
        if words.chars().count() < 3 {
            bail!("enter at least three characters");
        }
        let q = format!(
            "project = \"{project}\" AND issuetype = \"{}\" ORDER BY key",
            self.s.test_issue_type
        );
        let tests = self.jira.search(&q, 5000).await?;
        let keys: Vec<String> = tests.iter().map(|t| t.key.clone()).collect();
        let steps = self.jira.steps_of(&keys).await?;
        let has = |t: &String| t.to_lowercase().contains(&words);
        let of = tests.iter().filter(|t| {
            let l = steps.get(&t.key).into_iter().flatten();
            has(&t.description)
                || l.into_iter()
                    .any(|s| has(&s.action) || has(&s.data) || has(&s.expected))
        });
        Ok(of.map(|t| t.key.clone()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(l: &[&str]) -> Vec<String> {
        l.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn folders_change() {
        let mut f = Folders::default();
        let make = |f: &mut Folders, name: &str, parent: &str| {
            f.change(Change::Create {
                name: name.into(),
                parent: parent.into(),
            })
        };
        make(&mut f, "Account", "").unwrap();
        make(&mut f, " Login  page ", "f1").unwrap();
        make(&mut f, "Cart", "").unwrap();
        assert_eq!(f.folders[1].name, "Login page");
        // the name is taken there, not elsewhere
        assert!(make(&mut f, "login page", "f1").is_err());
        make(&mut f, "Login page", "f3").unwrap();
        assert!(make(&mut f, " ", "").is_err());
        assert!(make(&mut f, "X", "f99").is_err());
        let put = |f: &mut Folders, t: &str, to: &str| {
            f.change(Change::Put {
                tests: all(&[t]),
                folder: to.into(),
            })
        };
        put(&mut f, "S-1", "f2").unwrap();
        put(&mut f, "S-2", "f4").unwrap();
        put(&mut f, "S-3", "f3").unwrap();
        assert!(put(&mut f, "S-3", "f99").is_err());
        // not into itself
        let mv = |f: &mut Folders, id: &str, to: &str| {
            f.change(Change::Move {
                id: id.into(),
                parent: to.into(),
            })
        };
        assert!(mv(&mut f, "f1", "f2").is_err());
        mv(&mut f, "f3", "f1").unwrap();
        assert_eq!(f.path("f4").len(), 3);
        // what was in a deleted folder goes one up; folders of the same name become one
        f.change(Change::Delete { id: "f3".into() }).unwrap();
        assert_eq!(f.folders.len(), 2, "{f:?}");
        assert_eq!(f.tests["S-1"], "f2");
        assert_eq!(f.tests["S-2"], "f2");
        assert_eq!(f.tests["S-3"], "f1");
        f.change(Change::Delete { id: "f1".into() }).unwrap();
        assert_eq!((f.folders[0].parent.as_str(), f.tests.len()), ("", 2));
        put(&mut f, "S-1", "").unwrap();
        assert_eq!(f.tests.len(), 1);
        // not deeper than allowed, also with what a moved folder has in it
        let mut g = Folders::default();
        for n in 0..MAX_DEPTH {
            let parent = if n == 0 {
                String::new()
            } else {
                format!("f{n}")
            };
            make(&mut g, "a", &parent).unwrap();
        }
        assert!(make(&mut g, "b", &format!("f{MAX_DEPTH}")).is_err());
        make(&mut g, "top", "").unwrap();
        let top = format!("f{}", MAX_DEPTH + 1);
        assert!(mv(&mut g, "f1", &top).is_err());
    }

    #[test]
    fn folders_of_a_colleague_are_added() {
        let mut mine = Folders::default();
        let tree = |name: &str, tests: &[&str], parts: Vec<Tree>| Tree {
            name: name.into(),
            tests: all(tests),
            parts,
        };
        let start = vec![tree(
            "Account",
            &["S-1"],
            vec![tree("Login", &["S-2"], vec![])],
        )];
        mine.fill("", &start).unwrap();
        assert_eq!(mine.trees(""), start);
        let mut theirs = Folders::default();
        let inner = vec![tree("Login", &["S-3"], vec![])];
        let new = [
            tree("account", &["S-2"], inner),
            tree("Cart", &["S-4"], vec![]),
        ];
        theirs.fill("", &new).unwrap();
        // S-3, S-4 and the folder Cart are new; S-2 stays where it is
        assert_eq!(mine.lacks(&theirs), 3);
        mine.fill("", &theirs.trees("")).unwrap();
        assert_eq!(mine.lacks(&theirs), 0);
        assert_eq!(mine.folders.len(), 3);
        assert_eq!(mine.tests["S-2"], mine.tests["S-3"]);
    }

    #[test]
    fn folders_are_suggested() {
        let t = |n: usize, component: &str, epic: &str| Place {
            test: format!("S-{n}"),
            component: component.into(),
            epic: epic.into(),
        };
        let mut l: Vec<Place> = (0..6).map(|n| t(n, "Account", "Login")).collect();
        l.extend((6..10).map(|n| t(n, "Account", "Registration")));
        l.push(t(10, "Account", "One test only"));
        l.push(t(11, "Cart", "Login"));
        l.push(t(12, "", "Reports"));
        l.push(t(13, "", ""));
        let s = suggest(&l);
        let names: Vec<&str> = s.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["Account", "Cart", "Reports"]);
        let parts: Vec<_> = {
            let of = s[0].parts.iter();
            of.map(|p| (&p.name[..], p.tests.len())).collect()
        };
        assert_eq!(parts, [("Login", 6), ("Registration", 4)]);
        assert_eq!(s[0].tests, ["S-10"]);
        assert!(s[1].parts.is_empty());
        // one component for all says nothing: by epic
        let l = [t(1, "App", "Login"), t(2, "App", "Cart"), t(3, "App", "")];
        let names: Vec<String> = suggest(&l).into_iter().map(|x| x.name).collect();
        assert_eq!(names, ["App", "Cart", "Login"]);
    }

    #[test]
    fn obsolete_tests_are_known_by_their_label() {
        assert!(obsolete(&all(&["web", "Obsolete"])));
        assert!(obsolete(&all(&["obsolote"])));
        assert!(!obsolete(&all(&["web"])));
    }
}
