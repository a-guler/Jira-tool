//! Creates approved drafts as Jira test issues and links them to their requirement.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use serde::Serialize;

use crate::config::Settings;
use crate::jira::JiraApi;
use crate::models::{SuggestedTest, Version};
use crate::store::Store;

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

/// The project's next version: the unreleased one with the earliest release date, else the
/// first unreleased one in Jira's order.
pub fn next_unreleased(versions: &[Version]) -> Option<&Version> {
    let open = versions.iter().filter(|v| !v.released);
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
pub(crate) async fn publish_now(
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
    let mut pre =
        crate::preconditions::Preconditions::new(&s.test_preconditions, project, jira, store);
    let mut res = PublishResult {
        dry_run: s.dry_run,
        ..Default::default()
    };
    // draft id -> its note, written once the tests have joined their sets
    let mut notes: Vec<(i64, Vec<String>)> = vec![];
    // test set -> the new tests (index in res.created) that join it
    let mut joins: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let link = async |test: &str, to: &str| {
        let ty = kinds.get(to).map(String::as_str).unwrap_or_default();
        crate::linkrules::connect(
            jira,
            &s.link_rules,
            &["covers", "verifies", "other"],
            (test, &s.test_issue_type),
            (to, ty),
            &s.test_link_type,
        )
        .await
    };
    for d in candidates {
        let t = &d.test;
        let assignee = crate::publish_fields::assignee_of(&t.assignee, &defaults.assignee);
        let set = crate::publish_fields::test_set_of(&t.test_set, &defaults.test_set);
        if s.dry_run {
            tracing::info!(
                "[dry-run] would create {project} test '{}' linked to {}",
                t.title,
                t.covers
            );
            res.created.push(Created {
                draft: d.id,
                jira_key: None,
                fix_versions: versions_for(&choice, &t.covers, &of_story, &project_versions),
                steps: String::new(),
                assignee: assignee.map(|u| u.name.clone()).unwrap_or_default(),
                test_set: set.map(|x| x.key.clone()).unwrap_or_default(),
                preconditions: String::new(),
                warnings: vec![],
            });
            continue;
        }
        let mut versions = versions_for(&choice, &t.covers, &of_story, &project_versions);
        let gherkin = s.test_format == "gherkin";
        let text = if gherkin {
            gherkin_description(t)
        } else {
            render_description(t)
        };
        match jira
            .create_test(
                project,
                &s.test_issue_type,
                &t.title,
                &text,
                &labels_for(&s.test_labels, &t.labels),
                Some(&t.priority),
                &versions,
            )
            .await
        {
            Ok((key, dropped)) => {
                store.mark_published(d.id, &key)?;
                if dropped.iter().any(|f| f.starts_with("fix version")) {
                    versions.clear();
                }
                let mut warnings = dropped;
                if by_story && !t.covers.is_empty() && !of_story.contains_key(&t.covers) {
                    let why = match unread.as_str() {
                        "" => format!("{} was not found in Jira", t.covers),
                        e => e.to_string(),
                    };
                    warnings.push(format!("no fix version set: {why}"));
                }
                // The issue exists even if a later step fails: keep the key, record the problem.
                let mut placed: Option<crate::preconditions::Placed> = None;
                let steps = if gherkin {
                    let body = crate::gherkin::body(t);
                    match jira.set_cucumber(&key, &body).await {
                        Ok(true) => {
                            // a Cucumber test now: the scenario is in its own field
                            if let Err(e) = jira.set_description(&key, &description(t, false)).await
                            {
                                tracing::warn!("{key}: removing the scenario from the description failed: {e:#}");
                            }
                            "cucumber".to_string()
                        }
                        Ok(false) => "description".to_string(),
                        Err(e) => {
                            tracing::warn!("{key}: making it a Cucumber test failed: {e:#}");
                            let why = crate::trouble::text(&e);
                            warnings.push(format!("scenario kept in the description: {why}"));
                            "description".to_string()
                        }
                    }
                } else {
                    let steps = match jira.add_test_steps(&key, &t.steps).await {
                        Ok(Some(api)) => api.to_string(),
                        Ok(None) => "description".to_string(),
                        Err(e) => {
                            tracing::warn!("{key}: adding test steps failed: {e:#}");
                            let why = crate::trouble::text(&e);
                            warnings.push(format!("steps kept in the description: {why}"));
                            "description".to_string()
                        }
                    };
                    // the preconditions in their own field or Xray Pre-Condition
                    match pre.place(&key, &t.preconditions).await {
                        Ok(p) => placed = p,
                        Err(e) => {
                            tracing::warn!("{key}: writing the preconditions failed: {e:#}");
                            let why = crate::trouble::text(&e);
                            warnings.push(format!("preconditions kept in the description: {why}"));
                        }
                    }
                    // what is kept elsewhere now comes out of the description
                    let table = steps == "description";
                    if !table || placed.is_some() {
                        let d = description_with(t, table, placed.is_none());
                        if let Err(e) = jira.set_description(&key, &d).await {
                            tracing::warn!("{key}: shortening the description failed: {e:#}");
                        }
                    }
                    steps
                };
                if !t.components.is_empty() {
                    let change = crate::jira::FieldChange::Components(t.components.clone());
                    if let Err(e) = jira.set_field(&key, &change).await {
                        tracing::warn!("{key}: setting components failed: {e:#}");
                        let why = crate::trouble::text(&e);
                        warnings.push(format!("components not set: {why}"));
                    }
                }
                if !t.covers.is_empty() {
                    if let Err(e) = link(&key, &t.covers).await {
                        tracing::warn!("created {key} but linking to {} failed: {e:#}", t.covers);
                        let why = crate::trouble::text(&e);
                        warnings.push(format!("link failed: {why}"));
                    }
                }
                if t.cases.is_some() || t.source.is_some() {
                    let (files, wrong) = files_of(store, t);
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
                    if let Err(e) = link(&key, k).await {
                        tracing::warn!("created {key} but linking to {k} failed: {e:#}");
                        let why = crate::trouble::text(&e);
                        warnings.push(format!("link to {k} failed: {why}"));
                    }
                }
                let mut assigned = String::new();
                if let Some(u) = assignee {
                    let who = if u.name.is_empty() { &u.id } else { &u.name };
                    match jira.assign(&key, &u.id, &u.name).await {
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
                    api => note.push(format!(
                        "{} steps",
                        if api == "xray" { "Xray" } else { "Zephyr" }
                    )),
                }
                if let Some(p) = &placed {
                    note.push(p.note());
                }
                note.extend(warnings.iter().cloned());
                if let Some(x) = set {
                    joins
                        .entry(x.key.clone())
                        .or_default()
                        .push(res.created.len());
                }
                notes.push((d.id, note));
                res.created.push(Created {
                    draft: d.id,
                    jira_key: Some(key),
                    fix_versions: versions,
                    steps,
                    assignee: assigned,
                    test_set: String::new(),
                    preconditions: placed.map(|p| p.short()).unwrap_or_default(),
                    warnings,
                });
            }
            Err(e) => {
                tracing::error!("publishing draft {} failed: {e:#}", d.id);
                let msg: String = format!("{e:#}").chars().take(500).collect();
                store.set_status(d.id, "failed", None, Some(&msg))?;
                res.failed.push(Failed {
                    draft: d.id,
                    error: msg,
                });
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn v(name: &str, released: bool, date: &str) -> Version {
        Version {
            name: name.into(),
            released,
            release_date: date.into(),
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
    }
}
