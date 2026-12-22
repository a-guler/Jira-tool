//! Epic grouping: stories (and missing-story gaps) that belong to no epic are put under an
//! existing epic, or under a new one for a cluster of them, as suggestions the user accepts.
use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{Entries, Learned, NoAnswers};
use crate::analyzer::{fingerprint, language_rule, Analyzer};
use crate::answer::jira_key;
use crate::models::Issue;
use crate::types::match_types;

pub const EPIC_GROUP_SYSTEM: &str = "You are a product owner organising a Jira backlog. Some stories \
belong to no epic. Put each one where a team would look for it.
You get the project's EPICS (key, name, description) and ITEMS without an epic: stories, and \
candidate stories found from tests (keys starting with gap:).
For each item answer:
- item: its key, exactly as given.
- epic: the key of an existing epic when the item clearly belongs to the feature area that epic \
  describes; else empty.
- new_epic: when no existing epic fits, the name of a new epic for it (2-5 words naming a feature \
  area a user recognises, e.g. \"Shopping cart\", \"Drawing panel\"). Give items of the same area \
  the same new epic name, exactly. A new epic needs at least 2 items; an item that fits nowhere and \
  has no partner gets both fields empty.
- reason: one short sentence why it belongs there.
new_epics: for each new epic name used, a one-sentence description of the feature area.
Do not group by release, status, team or test type: only by the feature area of the product. \
Prefer an existing epic over a new one when it fits.";

/// Items per AI request, and at most this many items per run.
const ITEMS_PER_CALL: usize = 50;
const MAX_ITEMS: usize = 300;

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct EpicAnswer {
    pub placements: Vec<Placement>,
    #[serde(default)]
    pub new_epics: Vec<NewEpic>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Placement {
    pub item: String,
    #[serde(default)]
    pub epic: String,
    #[serde(default)]
    pub new_epic: String,
    #[serde(default)]
    pub reason: String,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct NewEpic {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

fn setting_key(project: &str) -> String {
    format!("epicgroups:{project}")
}

fn clip(s: &str, n: usize) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n {
        t
    } else {
        format!("{}…", t.chars().take(n).collect::<String>())
    }
}

fn is_story(i: &Issue) -> bool {
    let t = i.issue_type.to_lowercase();
    !(t.contains("bug")
        || t.contains("defect")
        || t.contains("hata")
        || t.contains("epic")
        || t.contains("ncr")
        || t.contains("nonconform"))
}

/// An item to place: a story in Jira, or a gap from Missing stories.
struct Item {
    r: String,
    key: String,
    kind: &'static str,
    summary: String,
    text: String,
}

impl Analyzer {
    pub(crate) async fn epic_type(&self, project: &str) -> String {
        let types = self.jira.issue_types(project).await.unwrap_or_default();
        match_types(&["Epic".to_string()], &types)
            .into_iter()
            .next()
            .unwrap_or_else(|| "Epic".into())
    }

    /// The saved suggestions.
    pub fn epic_groups(&self, project: &str) -> Result<Value> {
        Ok(self
            .store
            .get_setting(&setting_key(project))?
            .unwrap_or_else(|| json!({"groups": [], "counts": {}})))
    }

    /// Ask the AI where the stories and gaps without an epic belong. Earlier suggestions that
    /// were applied or dismissed are kept.
    pub async fn suggest_epics(&self, project: &str) -> Result<Value> {
        let epic_type = self.epic_type(project).await;
        let epics: Vec<Issue> = self
            .jira
            .search(
                &format!("project = \"{project}\" AND issuetype = \"{epic_type}\" ORDER BY key"),
                300,
            )
            .await
            .unwrap_or_default();
        let (reqs, _) = self.fetch(project).await?;
        let mut items: Vec<Item> = Vec::new();
        // open stories first: they are the ones still planned
        let mut stories: Vec<&Issue> = reqs
            .iter()
            .filter(|i| is_story(i) && i.parent.is_empty())
            .collect();
        stories.sort_by_key(|i| i.done);
        for i in stories {
            items.push(Item {
                r: i.key.clone(),
                key: i.key.clone(),
                kind: "story",
                summary: i.summary.clone(),
                text: format!(
                    "{} {}{}",
                    i.summary,
                    clip(&i.description, 200),
                    if i.components.is_empty() {
                        String::new()
                    } else {
                        format!(" (components: {})", i.components.join(", "))
                    }
                ),
            });
        }
        if let Some(v) = self.missing_stories(project)? {
            for g in v["gaps"].as_array().into_iter().flatten() {
                let open = matches!(g["status"].as_str(), Some("open" | "drafted"));
                if open && g["epic"].as_str().unwrap_or("").is_empty() {
                    let id = g["id"].as_str().unwrap_or("");
                    let group = g["group"].as_str().unwrap_or("");
                    let title = g["title"].as_str().unwrap_or("");
                    // a drafted story is placed by what the draft says, not only by its title
                    let d = &g["draft"];
                    let summary = d["summary"]
                        .as_str()
                        .filter(|x| !x.trim().is_empty())
                        .unwrap_or(title);
                    let draft = if d.is_object() {
                        let criteria: Vec<&str> = d["criteria"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|c| c["text"].as_str())
                            .take(4)
                            .collect();
                        format!(
                            " Draft: {} {}{}",
                            clip(d["user_story"].as_str().unwrap_or(""), 200),
                            clip(d["description"].as_str().unwrap_or(""), 300),
                            if criteria.is_empty() {
                                String::new()
                            } else {
                                format!(" Acceptance criteria: {}", clip(&criteria.join("; "), 300))
                            }
                        )
                    } else {
                        String::new()
                    };
                    items.push(Item {
                        r: format!("gap:{id}"),
                        key: String::new(),
                        kind: "gap",
                        summary: summary.to_string(),
                        text: format!(
                            "{summary} {}{}{draft}",
                            g["behaviour"].as_str().unwrap_or(""),
                            if group.is_empty() {
                                String::new()
                            } else {
                                format!(" (group: {group})")
                            }
                        ),
                    });
                }
            }
        }
        items.truncate(MAX_ITEMS);
        let old = self.epic_groups(project)?;
        let mut kept: Vec<Value> = old["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| g["status"] != "open")
            .cloned()
            .collect();
        if items.is_empty() {
            let v = json!({"at": crate::dates::stamp_exact(), "groups": kept, "counts": {"items": 0, "epics": epics.len()}});
            self.store.put_setting(&setting_key(project), &v)?;
            return Ok(v);
        }
        let epic_list: String = epics
            .iter()
            .map(|e| format!("- {} {}: {}\n", e.key, e.summary, clip(&e.description, 240)))
            .collect();
        let told = self.knowledge(project).system_text();
        let system = format!(
            "{EPIC_GROUP_SYSTEM}{told}{}",
            language_rule(&self.s.output_language)
        );
        let mut placements: Vec<Placement> = Vec::new();
        let mut new_epics: Vec<NewEpic> = Vec::new();
        let learned = Learned::default();
        let (mut failed, mut why) = (0, None);
        for chunk in items.chunks(ITEMS_PER_CALL) {
            let mut user = format!(
                "Project {project}.\nEPICS\n{}\n",
                if epic_list.is_empty() {
                    "(none)\n"
                } else {
                    &epic_list
                }
            );
            if !new_epics.is_empty() {
                user.push_str(&format!(
                    "NEW EPICS PROPOSED SO FAR (reuse these names when they fit): {}\n",
                    new_epics
                        .iter()
                        .map(|n| n.name.as_str())
                        .collect::<Vec<_>>()
                        .join(" · ")
                ));
            }
            user.push_str("ITEMS");
            let entry = |it: &Item| (it.r.clone(), format!("- {} {}", it.r, clip(&it.text, 300)));
            let question = Entries {
                ai: self.ai.as_ref(),
                system: &system,
                head: &user,
                entries: chunk.iter().map(entry).collect(),
                redact_pii: self.s.redact_pii,
                learned: &learned,
                stop: &|| false,
            };
            // an item left out fits nowhere; the new epics' descriptions come with their items
            type Placed = (Placement, Vec<NewEpic>);
            let r = question
                .each(true, |a: EpicAnswer| -> Vec<(String, Placed)> {
                    let new = a.new_epics;
                    let about = |p: &Placement| -> Vec<NewEpic> {
                        let same = |n: &&NewEpic| n.name.trim() == p.new_epic.trim();
                        new.iter().filter(same).cloned().collect()
                    };
                    a.placements
                        .into_iter()
                        .map(|p| (p.item.clone(), (Placement { ..p.clone() }, about(&p))))
                        .collect()
                })
                .await;
            failed += chunk.len() - r.found.len() - r.silent.len();
            why = why.or(r.error);
            for (i, (p, new)) in r.found {
                for n in new {
                    let known = |x: &NewEpic| x.name.eq_ignore_ascii_case(n.name.trim());
                    if !n.name.trim().is_empty() && !new_epics.iter().any(known) {
                        new_epics.push(n);
                    }
                }
                let item = chunk[i].r.clone();
                placements.push(Placement { item, ..p });
            }
        }
        let why = why.map_or_else(String::new, |e| format!("{e:#}"));
        if failed > 0 && failed == items.len() {
            return Err(NoAnswers {
                what: "items",
                of: failed,
                why,
            }
            .into());
        }
        // group the placements by their target; unknown items and epics are dropped
        let by_ref: HashMap<&str, &Item> = items.iter().map(|i| (i.r.as_str(), i)).collect();
        let epic_keys: HashMap<String, &Issue> =
            epics.iter().map(|e| (e.key.to_uppercase(), e)).collect();
        let mut targets: Vec<(String, Vec<Value>)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for p in placements {
            let Some(it) = by_ref.get(p.item.trim()) else {
                continue;
            };
            if !seen.insert(it.r.clone()) {
                continue;
            }
            let target = if let Some(e) = epic_keys.get(&jira_key(&p.epic)) {
                format!("epic:{}", e.key)
            } else if !p.new_epic.trim().is_empty() {
                format!("new:{}", clip(p.new_epic.trim(), 80))
            } else {
                continue;
            };
            let entry = json!({"ref": it.r, "key": it.key, "kind": it.kind, "summary": it.summary, "reason": clip(&p.reason, 240)});
            match targets
                .iter_mut()
                .find(|(t, _)| t.eq_ignore_ascii_case(&target))
            {
                Some((_, list)) => list.push(entry),
                None => targets.push((target, vec![entry])),
            }
        }
        let mut groups: Vec<Value> = Vec::new();
        for (target, list) in targets {
            let refs: Vec<&str> = list.iter().filter_map(|x| x["ref"].as_str()).collect();
            let id = format!("e{}", &fingerprint(&[&target, &refs.join(",")])[..12]);
            if kept.iter().any(|g| g["id"] == id.as_str()) {
                continue;
            }
            let g = if let Some(key) = target.strip_prefix("epic:") {
                let e = epic_keys[&key.to_uppercase()];
                json!({"id": id, "epic": e.key, "name": e.summary, "description": "", "new": false, "items": list, "status": "open"})
            } else {
                let name = target.trim_start_matches("new:").to_string();
                if list.len() < 2 {
                    continue;
                }
                let description = new_epics
                    .iter()
                    .find(|n| n.name.trim().eq_ignore_ascii_case(&name))
                    .map(|n| clip(&n.description, 300))
                    .unwrap_or_default();
                json!({"id": id, "epic": "", "name": name, "description": description, "new": true, "items": list, "status": "open"})
            };
            groups.push(g);
        }
        // new epics first: they gather the most stories that had no home
        groups.sort_by_key(|g| {
            (
                !g["new"].as_bool().unwrap_or(false),
                std::cmp::Reverse(g["items"].as_array().map_or(0, |a| a.len())),
            )
        });
        let placed: usize = groups
            .iter()
            .map(|g| g["items"].as_array().map_or(0, |a| a.len()))
            .sum();
        groups.append(&mut kept);
        let v = json!({
            "at": crate::dates::stamp_exact(),
            "groups": groups,
            "counts": {"items": items.len(), "placed": placed, "epics": epics.len(), "failed": failed},
            "why": why,
        });
        self.store.put_setting(&setting_key(project), &v)?;
        Ok(v)
    }

    /// Accept a suggestion: create the new epic (if it is one), and put the chosen items under
    /// it. Stories are changed in Jira; gaps get the epic they will be created under.
    pub async fn apply_epic_group(&self, project: &str, id: &str, body: &Value) -> Result<Value> {
        let _writing = self
            .store
            .begin_write(project, "putting stories under an epic")?;
        let key = setting_key(project);
        let mut v = self.epic_groups(project)?;
        let g = v["groups"]
            .as_array()
            .and_then(|gs| gs.iter().find(|g| g["id"] == id))
            .cloned()
            .ok_or_else(|| anyhow!("no epic suggestion {id}"))?;
        if g["status"] != "open" {
            bail!("this suggestion is already applied or dismissed");
        }
        let chosen: Vec<String> = match body["items"].as_array() {
            Some(a) => a
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
            None => g["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x["ref"].as_str().map(String::from))
                .collect(),
        };
        let items: Vec<Value> = g["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|x| chosen.iter().any(|c| x["ref"] == c.as_str()))
            .cloned()
            .collect();
        if items.is_empty() {
            bail!("choose at least one story to put under the epic");
        }
        let new = g["new"].as_bool().unwrap_or(false);
        let name = body["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(g["name"].as_str().unwrap_or(""))
            .to_string();
        if new && name.is_empty() {
            bail!("the new epic needs a name");
        }
        if self.s.dry_run {
            return Ok(json!({
                "dry_run": true,
                "epic": if new { format!("new epic \"{name}\"") } else { g["epic"].as_str().unwrap_or("").to_string() },
                "items": items.iter().map(|x| if x["key"].as_str().unwrap_or("").is_empty() { x["summary"].clone() } else { x["key"].clone() }).collect::<Vec<_>>(),
            }));
        }
        let epic = if new {
            let t = self.epic_type(project).await;
            self.jira
                .create_epic(project, &t, &name, g["description"].as_str().unwrap_or(""))
                .await?
        } else {
            g["epic"].as_str().unwrap_or("").to_string()
        };
        let mut warnings: Vec<String> = Vec::new();
        let mut done: Vec<String> = Vec::new();
        let mut gap_ids: Vec<String> = Vec::new();
        for it in &items {
            let r = it["ref"].as_str().unwrap_or("");
            if let Some(gid) = r.strip_prefix("gap:") {
                gap_ids.push(gid.to_string());
                done.push(r.to_string());
                continue;
            }
            match self.jira.set_epic(r, &epic).await {
                Ok(()) => done.push(r.to_string()),
                Err(e) => warnings.push(format!("{r}: {e:#}")),
            }
        }
        if !gap_ids.is_empty() {
            self.set_gap_epics(project, &gap_ids, &epic)?;
        }
        if let Some(gr) = v["groups"]
            .as_array_mut()
            .and_then(|gs| gs.iter_mut().find(|g| g["id"] == id))
        {
            gr["status"] = json!("applied");
            gr["epic"] = json!(epic);
            gr["name"] = json!(name);
            gr["applied"] = json!(done);
            gr["warnings"] = json!(warnings);
        }
        self.store.put_setting(&key, &v)?;
        Ok(v)
    }

    /// Dismiss a suggestion, or bring a dismissed one back.
    pub fn set_epic_group_status(&self, project: &str, id: &str, dismiss: bool) -> Result<Value> {
        let mut v = self.epic_groups(project)?;
        let g = v["groups"]
            .as_array_mut()
            .and_then(|gs| gs.iter_mut().find(|g| g["id"] == id))
            .ok_or_else(|| anyhow!("no epic suggestion {id}"))?;
        if g["status"] == "applied" {
            bail!("this suggestion is already applied");
        }
        g["status"] = json!(if dismiss { "dismissed" } else { "open" });
        self.store.put_setting(&setting_key(project), &v)?;
        Ok(v)
    }
}
