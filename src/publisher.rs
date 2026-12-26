//! Creates approved drafts as Jira test issues and links them to their requirement.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{bail, Result};
use futures::future::{BoxFuture, FutureExt};
use futures::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::Settings;
use crate::jira::{FieldChange, JiraApi, Made, NewIssue};
use crate::models::{JiraUser, SuggestedTest, Version};
use crate::store::{Draft, Store};

#[derive(Debug, Serialize, Default)]
pub struct PublishResult {
    pub created: Vec<Created>,
    pub failed: Vec<Failed>,
    pub dry_run: bool,
}
#[derive(Debug, Serialize)]
pub struct Created {
    pub draft: i64,
    pub jira_key: Option<String>,
    /// Fix versions set on the test (empty: none)
    pub fix_versions: Vec<String>,
    /// Where the steps went: "xray", "zephyr" or "description"
    pub steps: String,
    /// Who the test is assigned to (empty: nobody)
    pub assignee: String,
    /// The test set it joined (empty: none)
    pub test_set: String,
    /// Where the preconditions went: the field's name or the Xray Pre-Condition's key (empty:
    /// the description, or none)
    pub preconditions: String,
    /// Problems that did not stop the test from being created
    pub warnings: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct Failed {
    pub draft: i64,
    pub error: String,
}

/// Someone rejected, reopened or deleted the draft while the ones before it were created.
#[derive(Debug)]
struct Withdrawn;

impl std::fmt::Display for Withdrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the draft is no longer approved, so it was not created")
    }
}

impl std::error::Error for Withdrawn {}

/// Jira wiki-markup description (accepted by REST v2 on Cloud and Server).
pub fn render_description(t: &SuggestedTest) -> String {
    description(t, true)
}

/// The description with the test as a Gherkin scenario in place of the steps table.
pub fn gherkin_description(t: &SuggestedTest) -> String {
    let d = description(t, false);
    let (head, foot) = d.rsplit_once("\n\n").unwrap_or((&d, ""));
    format!(
        "{}\n\nh3. Scenario\n{{code:gherkin}}\n{}{{code}}\n\n{foot}",
        head.trim_end(),
        crate::gherkin::scenario(t, &[], 0)
    )
}

/// The description; `steps`: with the steps table (when they are not written as test steps).
pub fn description(t: &SuggestedTest, steps: bool) -> String {
    description_with(t, steps, true)
}

/// [`description`]; `preconditions` false: without them (they are in a field of their own).
pub fn description_with(t: &SuggestedTest, steps: bool, preconditions: bool) -> String {
    let cell = |s: &str| s.replace('|', "/").replace('\n', " ");
    let mut l = vec![];
    if let Some(of) = &t.source {
        l.push(format!("*Checks:* {}", cited(of)));
    }
    if !t.covers.is_empty() || t.source.is_none() {
        l.push(format!("*Covers:* {}", t.covers));
    }
    l.push(format!(
        "*Type:* {}    *Scenario:* {}",
        t.test_type, t.scenario
    ));
    l.push(String::new());
    if preconditions && !t.preconditions.is_empty() {
        l.extend([
            "h3. Preconditions".into(),
            t.preconditions.clone(),
            String::new(),
        ]);
    }
    if steps {
        let with_data = t.steps.iter().any(|s| !s.data.trim().is_empty());
        l.push("h3. Steps".into());
        l.push(if with_data {
            "||#||Action||Test data||Expected result||".into()
        } else {
            "||#||Action||Expected result||".into()
        });
        for (i, s) in t.steps.iter().enumerate() {
            l.push(if with_data {
                format!(
                    "|{}|{}|{}|{}|",
                    i + 1,
                    cell(&s.action),
                    cell(if s.data.trim().is_empty() {
                        " "
                    } else {
                        &s.data
                    }),
                    cell(&s.expected)
                )
            } else {
                format!("|{}|{}|{}|", i + 1, cell(&s.action), cell(&s.expected))
            });
        }
    }
    if let Some(c) = &t.cases {
        l.extend([String::new(), "h3. Cases".into()]);
        l.push(format!(
            "||#||{}||",
            c.columns
                .iter()
                .map(|x| plain(x))
                .collect::<Vec<_>>()
                .join("||")
        ));
        let shown = shown_cases(c);
        for (i, r) in c.rows.iter().take(shown).enumerate() {
            let r: Vec<String> = r
                .iter()
                .map(|x| {
                    if x.trim().is_empty() {
                        " ".into()
                    } else {
                        plain(x)
                    }
                })
                .collect();
            l.push(format!("|{}|{}|", i + 1, r.join("|")));
        }
        if shown < c.rows.len() {
            l.push(format!(
                "_The first {shown} of {} cases. All of them are in the attached file {CASES}._",
                c.rows.len()
            ));
        }
    }
    let by = if t.source.is_some() { "" } else { " (AI)" };
    l.extend([
        String::new(),
        format!("_Drafted by Jira Test Assistant{by} and approved by a reviewer._"),
    ]);
    l.join("\n")
}

/// The file with all cases of a test, when its description has not the room for them.
const CASES: &str = "cases.xlsx";

/// "MIL-STD-2525C, 5.3.4.10, page 29"
pub fn cited(of: &crate::models::StandardSource) -> String {
    let mut t = of.name.clone();
    if !of.clause.is_empty() {
        t.push_str(&format!(", {}", of.clause));
    }
    if of.page > 0 {
        t.push_str(&format!(", page {}", of.page));
    }
    t
}

/// A value as it is, without its signs being read as Jira's markup.
fn plain(s: &str) -> String {
    let mut out = String::new();
    for c in s.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        if "|*_-+^~{}[]!?#\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// How many cases have room in the description: Jira takes no more than 32,767 characters.
fn shown_cases(c: &crate::models::Cases) -> usize {
    let mut room = 14_000usize;
    let fits = |r: &&Vec<String>| {
        let n = r.iter().map(|x| x.len() + 6).sum::<usize>();
        let fits = n <= room;
        room = room.saturating_sub(n);
        fits
    };
    let n = c.rows.iter().take_while(fits).count();
    if n == c.rows.len() && n <= 60 {
        n
    } else {
        n.min(25)
    }
}

/// The files of a test: parts of the pages of its standard, and its cases when there are many.
fn files_of(store: &Store, t: &SuggestedTest) -> (Vec<crate::models::NewFile>, Vec<String>) {
    let (mut files, mut wrong) = (vec![], vec![]);
    if let Some(c) = t.cases.as_ref().filter(|c| shown_cases(c) < c.rows.len()) {
        match crate::export::cases_xlsx(c) {
            Ok(data) => files.push(crate::models::NewFile {
                name: CASES.into(),
                mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".into(),
                data,
            }),
            Err(e) => wrong.push(format!("the cases were not attached: {e:#}")),
        }
    }
    let Some(of) = t.source.as_ref().filter(|s| !s.pictures.is_empty()) else {
        return (files, wrong);
    };
    let drawn = store
        .the_standard(&of.standard)
        .and_then(|s| store.standard_pictures(&s, &of.pictures));
    match drawn {
        Ok(all) => files.extend(all.into_iter().zip(&of.pictures).enumerate().map(
            |(n, (data, c))| crate::models::NewFile {
                name: format!(
                    "page-{}{}.png",
                    c.page,
                    if n > 0 && of.pictures[n - 1].page == c.page {
                        format!("-{}", n + 1)
                    } else {
                        String::new()
                    }
                ),
                mime: "image/png".into(),
                data,
            },
        )),
        Err(e) => wrong.push(format!(
            "the pictures of the standard were not attached: {e:#}"
        )),
    }
    (files, wrong)
}

/// The labels a new test gets: the configured ones plus the reviewer's, without repeats.
pub fn labels_for(configured: &[String], extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in configured.iter().chain(extra) {
        let l = l.trim().replace(' ', "_");
        if !l.is_empty() && !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

/// Publish approved drafts (only `ids` if given).
pub async fn publish(
    project: &str,
    s: &Settings,
    jira: &dyn JiraApi,
    store: &Store,
    ids: Option<&[i64]>,
) -> Result<PublishResult> {
    publish_with(project, s, jira, store, ids, None).await
}

/// The fix versions for a new test of `covers`: `choice` "story" copies the covered issue's,
/// "" means none, anything else is a version name.
fn versions_for(
    choice: &str,
    covers: &str,
    of_story: &HashMap<String, Vec<String>>,
    project_versions: &[Version],
) -> Vec<String> {
    match choice.trim() {
        "" => vec![],
        "story" => of_story.get(covers).cloned().unwrap_or_default(),
        // the story's versions that are not released yet; when all of them are, the next one
        "story-next" => {
            let mine = of_story.get(covers).cloned().unwrap_or_default();
            let released = |n: &str| project_versions.iter().any(|v| v.name == n && v.released);
            let open: Vec<String> = mine.iter().filter(|n| !released(n)).cloned().collect();
            if !open.is_empty() || mine.is_empty() {
                return open;
            }
            next_unreleased(project_versions)
                .map(|v| vec![v.name.clone()])
                .unwrap_or(mine)
        }
        v => vec![v.to_string()],
    }
}

/// The project's next version: the first unreleased one in the order that was chosen, else the one
/// with the earliest release date, else the first one in Jira's order.
pub fn next_unreleased(versions: &[Version]) -> Option<&Version> {
    let open = versions.iter().filter(|v| !v.released);
    if open.clone().any(|v| v.place.is_some()) {
        return open.min_by_key(|v| v.place.unwrap_or(usize::MAX));
    }
    open.clone()
        .filter(|v| !v.release_date.is_empty())
        .min_by(|a, b| a.release_date.cmp(&b.release_date))
        .or_else(|| open.clone().next())
}

/// [`publish`] with a fix version choice (None: the setting `test_fix_version`).
pub async fn publish_with(
    project: &str,
    s: &Settings,
    jira: &dyn JiraApi,
    store: &Store,
    ids: Option<&[i64]>,
    fix_version: Option<&str>,
) -> Result<PublishResult> {
    let _writing = store.begin_write(project, "creating test cases")?;
    publish_now(project, s, jira, store, ids, fix_version).await
}

/// [`publish_with`] for a caller that already holds the project's write guard.
pub(crate) fn publish_now<'a>(
    project: &'a str,
    s: &'a Settings,
    jira: &'a dyn JiraApi,
    store: &'a Store,
    ids: Option<&'a [i64]>,
    fix_version: Option<&'a str>,
) -> BoxFuture<'a, Result<PublishResult>> {
    run_all(project, s, jira, store, ids, fix_version).boxed()
}

async fn run_all(
    project: &str,
    s: &Settings,
    jira: &dyn JiraApi,
    store: &Store,
    ids: Option<&[i64]>,
    fix_version: Option<&str>,
) -> Result<PublishResult> {
    let mut candidates = store.list_drafts(project, Some("approved"))?;
    if let Some(ids) = ids {
        candidates.retain(|d| ids.contains(&d.id));
    }
    candidates.truncate(s.max_publish_per_run);
    let choice = fix_version.unwrap_or(&s.test_fix_version).to_string();
    // the covered stories' fix versions, in one search
    let mut of_story: HashMap<String, Vec<String>> = HashMap::new();
    let by_story = matches!(choice.trim(), "story" | "story-next");
    let mut unread = String::new();
    let with_story = candidates.iter().any(|d| !d.test.covers.is_empty());
    if by_story && with_story && !s.dry_run {
        let keys = candidates.iter().map(|d| d.test.covers.as_str());
        let keys: BTreeSet<&str> = keys.filter(|k| !k.is_empty()).collect();
        let jql = format!(
            "key in ({})",
            keys.iter().copied().collect::<Vec<_>>().join(", ")
        );
        match jira.search(&jql, keys.len()).await {
            Ok(found) => of_story.extend(found.into_iter().map(|i| (i.key, i.fix_versions))),
            Err(e) => {
                tracing::warn!("reading the stories' fix versions failed: {e:#}");
                unread = format!("the story could not be read: {e:#}");
            }
        }
    }
    // which versions are released, for "story-next"
    let mut project_versions: Vec<Version> = vec![];
    if choice.trim() == "story-next" && !of_story.is_empty() {
        match jira.versions(project).await {
            Ok(v) => project_versions = v,
            Err(e) => tracing::warn!("reading the project's versions failed: {e:#}"),
        }
    }

    // what the tests are linked to, for the link rules
    let linked = candidates.iter().flat_map(|d| {
        let more = d.test.also_covers.iter();
        std::iter::once(&d.test.covers).chain(more).cloned()
    });
    let kinds = match s.dry_run {
        true => HashMap::new(),
        false => crate::linkrules::types_of(jira, &s.link_rules, &linked.collect()).await,
    };
    let defaults = crate::publish_fields::defaults(store, project)?;
    let mut res = PublishResult {
        dry_run: s.dry_run,
        ..Default::default()
    };
    let versions_of =
        |d: &Draft| versions_for(&choice, &d.test.covers, &of_story, &project_versions);
    if s.dry_run {
        for d in &candidates {
            let t = &d.test;
            tracing::info!(
                "[dry-run] would create {project} test '{}' linked to {}",
                t.title,
                t.covers
            );
            let assignee = crate::publish_fields::assignee_of(&t.assignee, &defaults.assignee);
            let set = crate::publish_fields::test_set_of(&t.test_set, &defaults.test_set);
            res.created.push(Created {
                draft: d.id,
                jira_key: None,
                fix_versions: versions_of(d),
                steps: String::new(),
                assignee: assignee.map(|u| u.name.clone()).unwrap_or_default(),
                test_set: set.map(|x| x.key.clone()).unwrap_or_default(),
                preconditions: String::new(),
                warnings: vec![],
            });
        }
        return Ok(res);
    }
    // draft id -> its note, written once the tests have joined their sets
    let mut notes: Vec<(i64, Vec<String>)> = vec![];
    // test set -> the new tests (index in res.created) that join it
    let mut joins: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let run = Run {
        project,
        s,
        jira,
        store,
        kinds,
        pre: tokio::sync::Mutex::new(crate::preconditions::Preconditions::new(
            &s.test_preconditions,
            project,
            jira,
            store,
        )),
    };
    let todo = candidates.into_iter().map(|d| {
        let assignee = crate::publish_fields::assignee_of(&d.test.assignee, &defaults.assignee);
        let set = crate::publish_fields::test_set_of(&d.test.test_set, &defaults.test_set);
        let missing =
            by_story && !d.test.covers.is_empty() && !of_story.contains_key(&d.test.covers);
        Todo {
            assignee: assignee.cloned(),
            set: set.map(|x| x.key.clone()),
            versions: versions_of(&d),
            no_version: missing.then(|| match unread.as_str() {
                "" => format!("{} was not found in Jira", d.test.covers),
                e => e.to_string(),
            }),
            d,
        }
    });
    let todo: Vec<Todo> = todo.collect();
    // the tests are created one after the other, so that their keys follow the drafts' order;
    // what comes after (links, preconditions, files) of the last few runs beside the next ones
    let mut running = futures::stream::FuturesOrdered::new();
    let mut done: Vec<Result<Finished>> = vec![];
    for t in todo {
        let mut create = run.create(t);
        let tried = loop {
            tokio::select! {
                tried = &mut create => break tried,
                Some(one) = running.next() => done.push(one),
            }
        };
        running.push_back(run.finish(tried));
        while running.len() >= FINISHED_TOGETHER {
            done.extend(running.next().await);
        }
    }
    while let Some(one) = running.next().await {
        done.push(one);
    }
    drop(running);
    for one in done {
        match one? {
            Finished::Created(set, note, c) => {
                if let Some(set) = set {
                    joins.entry(set).or_default().push(res.created.len());
                }
                notes.push((c.draft, note));
                res.created.push(c);
            }
            Finished::Failed(f) => res.failed.push(f),
        }
    }
    count_in_report(&res.created, &notes, project, s, store);
    // the new tests join their sets, one change per set
    for (set, at) in joins {
        let keys: Vec<String> = at
            .iter()
            .filter_map(|i| res.created[*i].jira_key.clone())
            .collect();
        let r = jira.change_test_set(&set, &keys, &[]).await;
        if let Err(e) = &r {
            tracing::warn!("adding {} to test set {set} failed: {e:#}", keys.join(", "));
        }
        for i in at {
            let c = &mut res.created[i];
            let note = notes
                .iter_mut()
                .find(|(id, _)| *id == c.draft)
                .map(|(_, n)| n);
            match &r {
                Ok(()) => {
                    c.test_set = set.clone();
                    if let Some(n) = note {
                        n.push(format!("in test set {set}"));
                    }
                }
                Err(e) => {
                    let why = crate::trouble::text(e);
                    let w = format!("not added to test set {set}: {why}");
                    if let Some(n) = note {
                        n.push(w.clone());
                    }
                    c.warnings.push(w);
                }
            }
        }
    }
    for (id, note) in notes {
        if !note.is_empty() {
            store.set_status(id, "published", None, Some(&note.join(" · ")))?;
        }
    }
    Ok(res)
}

/// The stories of the new tests have a test now: the report says so without a new analysis.
fn count_in_report(
    created: &[Created],
    notes: &[(i64, Vec<String>)],
    project: &str,
    s: &Settings,
    store: &Store,
) {
    let mut made: Vec<(String, Draft)> = vec![];
    for (c, (_, note)) in created.iter().zip(notes) {
        let ok = !note.iter().any(|p| is_link_failure(p));
        if let (true, Some(key), Ok(Some(d))) = (ok, &c.jira_key, store.get_draft(c.draft)) {
            made.push((key.clone(), d));
        }
    }
    let links: Vec<(&str, crate::since::Linked)> =
        made.iter().flat_map(|(key, d)| links_of(key, d)).collect();
    crate::since::linked(store, s, project, &links);
}

/// A test with each story it was created for.
fn links_of<'a>(
    key: &'a str,
    d: &'a Draft,
) -> impl Iterator<Item = (&'a str, crate::since::Linked<'a>)> {
    let all = std::iter::once(&d.test.covers).chain(&d.test.also_covers);
    all.filter(|k| !k.trim().is_empty()).map(move |k| {
        let t = crate::since::Linked {
            key,
            summary: &d.test.title,
            draft: Some(&d.test),
        };
        (k.as_str(), t)
    })
}

/// Whether this part of a published draft's note says that a link was not made.
fn is_link_failure(part: &str) -> bool {
    part.starts_with("link failed: ")
        || (part.starts_with("link to ") && part.contains(" failed: "))
}

/// Link a test that was created earlier with its stories, where Jira does not have the link yet.
/// Returns what is linked now, and what Jira still refuses.
pub async fn link_again(
    jira: &dyn JiraApi,
    s: &Settings,
    store: &Store,
    d: &Draft,
) -> Result<Value> {
    let key = d.jira_key.clone().unwrap_or_default();
    if d.status != "published" || key.is_empty() {
        bail!("this test is not in Jira yet");
    }
    let _writing = store.begin_write(&d.project, "linking a test")?;
    let mut to: Vec<&String> = vec![];
    for k in [&d.test.covers].into_iter().chain(&d.test.also_covers) {
        if !k.trim().is_empty() && !to.contains(&k) {
            to.push(k);
        }
    }
    let all = to.iter().map(|k| k.as_str());
    let jql = format!(
        "key in ({})",
        [key.as_str()]
            .into_iter()
            .chain(all)
            .collect::<Vec<_>>()
            .join(", ")
    );
    let found = jira.search(&jql, to.len() + 1).await?;
    let issue = |k: &str| found.iter().find(|i| i.key == k);
    if issue(&key).is_none() {
        bail!("{key} was not found in Jira");
    }
    // the link may be listed on either side
    let linked = |a: &str, b: &str| issue(a).is_some_and(|i| i.links.iter().any(|l| l.key == b));
    let mut res = json!({"key": key, "linked": [], "there": [], "failed": []});
    let mut notes: Vec<String> = vec![];
    for k in to {
        if linked(&key, k) || linked(k, &key) {
            res["there"].as_array_mut().expect("a list").push(json!(k));
            continue;
        }
        if s.dry_run {
            tracing::info!("[dry-run] would link {key} to {k}");
            res["dry_run"] = json!(true);
            continue;
        }
        let ty = issue(k).map(|i| i.issue_type.clone()).unwrap_or_default();
        let done = crate::linkrules::connect(
            jira,
            &s.link_rules,
            &["covers", "verifies", "other"],
            (&key, &s.test_issue_type),
            (k, &ty),
            &s.test_link_type,
        )
        .await;
        match done {
            Ok(()) => res["linked"].as_array_mut().expect("a list").push(json!(k)),
            Err(e) => {
                let why = crate::trouble::text(&e);
                tracing::warn!("linking {key} to {k} failed again: {e:#}");
                notes.push(format!("link to {k} failed: {why}"));
                let one = json!({"key": k, "why": why});
                res["failed"].as_array_mut().expect("a list").push(one);
            }
        }
    }
    if res["dry_run"] != true {
        let old = d.note.clone().unwrap_or_default();
        let mut parts: Vec<String> = old
            .split(" · ")
            .filter(|p| !p.is_empty() && !is_link_failure(p))
            .map(String::from)
            .collect();
        parts.extend(notes);
        store.set_status(d.id, "published", None, Some(&parts.join(" · ")))?;
        let done = |k: &str| {
            [&res["linked"], &res["there"]]
                .iter()
                .any(|l| l.as_array().is_some_and(|l| l.iter().any(|x| x == k)))
        };
        let links: Vec<_> = links_of(&key, d).filter(|(k, _)| done(k)).collect();
        crate::since::linked(store, s, &d.project, &links);
    }
    Ok(res)
}

/// New tests whose links, preconditions and files are written at the same time.
const FINISHED_TOGETHER: usize = 3;

/// A test to create.
struct Todo {
    d: Draft,
    assignee: Option<JiraUser>,
    set: Option<String>,
    versions: Vec<String>,
    /// Why the versions of its story are not known.
    no_version: Option<String>,
}

/// A created test (with the description it has, preconditions in it or not), or why Jira refused.
type Tried = (Todo, Result<(Made, bool)>);

enum Finished {
    /// The test set it joins, the draft's note, and the result.
    Created(Option<String>, Vec<String>, Created),
    Failed(Failed),
}

/// One run that creates tests.
struct Run<'a> {
    project: &'a str,
    s: &'a Settings,
    jira: &'a dyn JiraApi,
    store: &'a Store,
    /// The issue types of what the tests are linked to.
    kinds: HashMap<String, String>,
    pre: tokio::sync::Mutex<crate::preconditions::Preconditions<'a>>,
}

impl Run<'_> {
    fn gherkin(&self) -> bool {
        self.s.test_format == "gherkin"
    }

    /// Create the test, with everything that Jira takes with that request.
    fn create(&self, todo: Todo) -> BoxFuture<'_, Tried> {
        async move { self.create_now(todo).await }.boxed()
    }
    async fn create_now(&self, mut todo: Todo) -> Tried {
        // others may have been created first, which takes a while: what was decided since counts
        match self.store.get_draft(todo.d.id) {
            Ok(Some(d)) if d.status == "approved" => todo.d = d,
            Ok(_) => return (todo, Err(Withdrawn.into())),
            Err(e) => return (todo, Err(e)),
        }
        let t = &todo.d.test;
        let gherkin = self.gherkin();
        // where they have a place of their own, the description is without the preconditions
        let elsewhere = !gherkin
            && !t.preconditions.trim().is_empty()
            && self.pre.lock().await.has_place().await;
        let mut new = NewIssue {
            project: self.project.into(),
            issue_type: self.s.test_issue_type.clone(),
            summary: t.title.clone(),
            labels: labels_for(&self.s.test_labels, &t.labels),
            priority: Some(t.priority.clone()),
            fix_versions: todo.versions.clone(),
            assignee: todo.assignee.clone(),
            ..Default::default()
        };
        if !t.components.is_empty() {
            let components = FieldChange::Components(t.components.clone());
            new.fields.push(components);
        }
        if gherkin {
            new.description = gherkin_description(t);
        } else {
            new.description = description_with(t, true, !elsewhere);
            new.without_steps = description_with(t, false, !elsewhere);
            new.steps = t.steps.clone();
        }
        let made = self.jira.create(&new).await.and_then(|made| {
            // the issue exists from here on: later steps only add warnings
            self.store.mark_published(todo.d.id, &made.key)?;
            Ok((made, elsewhere))
        });
        (todo, made)
    }

    async fn link(&self, test: &str, to: &str) -> Result<()> {
        let ty = self.kinds.get(to).map(String::as_str).unwrap_or_default();
        crate::linkrules::connect(
            self.jira,
            &self.s.link_rules,
            &["covers", "verifies", "other"],
            (test, &self.s.test_issue_type),
            (to, ty),
            &self.s.test_link_type,
        )
        .await
        .map(|_| ())
    }

    /// The scenario of a Cucumber test in its own field: where it is now.
    async fn scenario(&self, key: &str, t: &SuggestedTest, warnings: &mut Vec<String>) -> String {
        match self.jira.set_cucumber(key, &crate::gherkin::body(t)).await {
            Ok(true) => {
                // a Cucumber test now: the scenario is in its own field
                if let Err(e) = self.jira.set_description(key, &description(t, false)).await {
                    tracing::warn!(
                        "{key}: removing the scenario from the description failed: {e:#}"
                    );
                }
                "cucumber".into()
            }
            Ok(false) => "description".into(),
            Err(e) => {
                tracing::warn!("{key}: making it a Cucumber test failed: {e:#}");
                let why = crate::trouble::text(&e);
                warnings.push(format!("scenario kept in the description: {why}"));
                "description".into()
            }
        }
    }

    /// The steps of a new test, where they did not come with it: the tool that has them now.
    async fn steps(&self, made: &Made, t: &SuggestedTest, warnings: &mut Vec<String>) -> String {
        let key = &made.key;
        if let Some(api) = made.steps {
            return api.into();
        }
        // Jira's answer was lost: the test may have its steps
        if made.found && !t.steps.is_empty() {
            let there = self.jira.test_steps(key).await.unwrap_or_default();
            if there.len() == t.steps.len() {
                return "xray".into();
            }
        }
        match self.jira.add_test_steps(key, &t.steps).await {
            Ok(Some(api)) => api.into(),
            Ok(None) => "description".into(),
            Err(e) => {
                tracing::warn!("{key}: adding test steps failed: {e:#}");
                let why = crate::trouble::text(&e);
                warnings.push(format!("steps kept in the description: {why}"));
                "description".into()
            }
        }
    }

    /// What a new test still needs after it was created: links, preconditions, files.
    fn finish(&self, tried: Tried) -> BoxFuture<'_, Result<Finished>> {
        async move { self.finish_now(tried).await }.boxed()
    }
    async fn finish_now(&self, (todo, made): Tried) -> Result<Finished> {
        let Todo {
            d,
            assignee,
            set,
            mut versions,
            no_version,
        } = todo;
        let (jira, t) = (self.jira, &d.test);
        let (made, elsewhere) = match made {
            Ok(m) => m,
            Err(e) => {
                tracing::error!("publishing draft {} failed: {e:#}", d.id);
                let msg: String = format!("{e:#}").chars().take(500).collect();
                if !e.is::<Withdrawn>() {
                    self.store.set_status(d.id, "failed", None, Some(&msg))?;
                }
                return Ok(Finished::Failed(Failed {
                    draft: d.id,
                    error: msg,
                }));
            }
        };
        let key = made.key.clone();
        if made.lacks("fixVersions") {
            versions.clear();
        }
        let mut warnings = made.warnings();
        if let Some(why) = no_version {
            warnings.push(format!("no fix version set: {why}"));
        }
        let mut placed: Option<crate::preconditions::Placed> = None;
        let steps = if self.gherkin() {
            self.scenario(&key, t, &mut warnings).await
        } else {
            let steps = self.steps(&made, t, &mut warnings).await;
            // the preconditions in their own field or Xray Pre-Condition
            if !t.preconditions.trim().is_empty() {
                match self.pre.lock().await.place(&key, &t.preconditions).await {
                    Ok(p) => placed = p,
                    Err(e) => {
                        tracing::warn!("{key}: writing the preconditions failed: {e:#}");
                        let why = crate::trouble::text(&e);
                        warnings.push(format!("preconditions kept in the description: {why}"));
                    }
                }
            }
            // the description has what is kept nowhere else, and only that
            let table = steps == "description";
            let has = (made.steps.is_none(), !elsewhere);
            let wanted = (table, placed.is_none());
            let none = t.preconditions.trim().is_empty();
            if made.found || has.0 != wanted.0 || (has.1 != wanted.1 && !none) {
                let text = description_with(t, wanted.0, wanted.1);
                if let Err(e) = jira.set_description(&key, &text).await {
                    tracing::warn!("{key}: changing the description failed: {e:#}");
                }
            }
            steps
        };
        if !t.covers.is_empty() {
            if let Err(e) = self.link(&key, &t.covers).await {
                tracing::warn!("created {key} but linking to {} failed: {e:#}", t.covers);
                let why = crate::trouble::text(&e);
                warnings.push(format!("link failed: {why}"));
            }
        }
        if t.cases.is_some() || t.source.is_some() {
            let (files, wrong) = files_of(self.store, t);
            warnings.extend(wrong);
            for f in &files {
                if let Err(e) = jira.attach(&key, f).await {
                    tracing::warn!("{key}: attaching {} failed: {e:#}", f.name);
                    let why = crate::trouble::text(&e);
                    warnings.push(format!("{} not attached: {why}", f.name));
                }
            }
        }
        for k in &t.also_covers {
            if let Err(e) = self.link(&key, k).await {
                tracing::warn!("created {key} but linking to {k} failed: {e:#}");
                let why = crate::trouble::text(&e);
                warnings.push(format!("link to {k} failed: {why}"));
            }
        }
        let mut assigned = String::new();
        if let Some(u) = &assignee {
            let who = if u.name.is_empty() { &u.id } else { &u.name };
            let done = match made.assigned {
                true => Ok(()),
                false => jira.assign(&key, &u.id, &u.name).await,
            };
            match done {
                Ok(()) => assigned = who.clone(),
                Err(e) => {
                    tracing::warn!("{key}: assigning to {who} failed: {e:#}");
                    let why = crate::trouble::text(&e);
                    warnings.push(format!("not assigned to {who}: {why}"));
                }
            }
        }
        let mut note: Vec<String> = vec![];
        if !assigned.is_empty() {
            note.push(format!("assigned to {assigned}"));
        }
        if !versions.is_empty() {
            note.push(format!("fix version {}", versions.join(", ")));
        }
        match steps.as_str() {
            "description" => {}
            "cucumber" => note.push("Xray Cucumber scenario".into()),
            "xray" => note.push("Xray steps".into()),
            _ => note.push("Zephyr steps".into()),
        }
        if let Some(p) = &placed {
            note.push(p.note());
        }
        note.extend(warnings.iter().cloned());
        let created = Created {
            draft: d.id,
            jira_key: Some(key),
            fix_versions: versions,
            steps,
            assignee: assigned,
            test_set: String::new(),
            preconditions: placed.map(|p| p.short()).unwrap_or_default(),
            warnings,
        };
        Ok(Finished::Created(set, note, created))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(name: &str, released: bool, date: &str) -> Version {
        Version {
            name: name.into(),
            released,
            release_date: date.into(),
            ..Default::default()
        }
    }

    #[test]
    fn story_next_skips_released_versions() {
        let versions = [
            v("2.3", true, "2026-09-30"),
            v("2.5", false, "2027-02-01"),
            v("2.4", false, "2026-12-24"),
        ];
        let of_story: HashMap<String, Vec<String>> = [
            ("S-1".to_string(), vec!["2.3".to_string()]),
            (
                "S-2".to_string(),
                vec!["2.3".to_string(), "2.5".to_string()],
            ),
            ("S-3".to_string(), vec![]),
        ]
        .into();
        let next = |k: &str| versions_for("story-next", k, &of_story, &versions);
        // all released: the next one by date
        assert_eq!(next("S-1"), ["2.4"]);
        // the unreleased ones are kept
        assert_eq!(next("S-2"), ["2.5"]);
        // a story without a version gives none
        assert!(next("S-3").is_empty());
        // "story" keeps them as they are
        assert_eq!(versions_for("story", "S-1", &of_story, &versions), ["2.3"]);
        // without dates: the first unreleased one in Jira's order
        let undated = [v("1.0", true, ""), v("1.1", false, ""), v("1.2", false, "")];
        assert_eq!(
            next_unreleased(&undated).map(|v| v.name.as_str()),
            Some("1.1")
        );
        assert!(next_unreleased(&[v("1.0", true, "")]).is_none());
        // in the order that was chosen, whatever the dates say
        let mut placed = [v("1.10", false, "2026-01-01"), v("1.9", false, "")];
        placed[0].place = Some(1);
        placed[1].place = Some(0);
        let next = next_unreleased(&placed).map(|v| v.name.as_str());
        assert_eq!(next, Some("1.9"));
    }
}
