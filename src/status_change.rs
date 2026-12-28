//! Changing the status of an issue in Jira ("Close Issue"), as the user approved it.
//!
//! Jira names the fields it requires for a change, but not those that a rule of the workflow asks
//! for: it only refuses the change. The fields it named then are asked for ("needs"), and from
//! the start the next time.
use std::collections::BTreeMap;

use anyhow::{anyhow, Error, Result};
use serde_json::{json, Map, Value};

use crate::analyzer::Analyzer;
use crate::config::JiraDeployment;
use crate::jira::{CreateField, Transition};
use crate::new_issue::{field_form, jira_value};

/// Fields kept for one change at most.
const MAX_ASKED: usize = 30;

/// change of status -> ids of the fields Jira asked for
type Asked = BTreeMap<String, Vec<String>>;

fn setting(key: &str) -> String {
    let project = key.rsplit_once('-').map_or(key, |(p, _)| p);
    format!("status-fields:{project}")
}

fn name_of(t: &Transition) -> String {
    format!("{} → {}", t.name, t.to)
}

/// Those of `known` that Jira names in its refusal, by id or in words.
fn named<'a>(e: &Error, known: &'a [CreateField]) -> Vec<&'a CreateField> {
    let Some(r) = crate::trouble::of(e) else {
        return vec![];
    };
    let (ids, words) = r.about_fields();
    let words = words.to_lowercase();
    let has = |f: &&CreateField| {
        let name = f.name.trim().to_lowercase();
        ids.contains(&f.id) || (name.chars().count() > 3 && words.contains(&name))
    };
    known.iter().filter(has).collect()
}

impl Analyzer {
    fn asked_before(&self, key: &str) -> Asked {
        let v = self.store.get_setting(&setting(key)).ok().flatten();
        v.and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    fn keep_asked(&self, key: &str, way: &Transition, ids: &[String]) {
        let kept = self.store.change_setting(&setting(key), |old| {
            let mut all: Asked = old
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let of = all.entry(name_of(way)).or_default();
            for id in ids {
                if !of.contains(id) && of.len() < MAX_ASKED {
                    of.push(id.clone());
                }
            }
            Ok(json!(all))
        });
        if let Err(e) = kept {
            tracing::warn!("fields of a change of status not kept: {e:#}");
        }
    }

    /// The status of an issue and the changes Jira offers now. "fields": those it requires
    /// ("must") or asked for before; "more": the others on the screen of the change.
    pub async fn status_changes(&self, key: &str) -> Result<Value> {
        let (issue, ways) = tokio::join!(self.issue(key), self.jira.transitions(key));
        let (issue, ways) = (issue?, ways?);
        let asked = self.asked_before(key);
        let of = |t: &Transition| asked.get(&name_of(t)).cloned().unwrap_or_default();
        // not on the screen of the change: entered on the issue itself
        let elsewhere = |t: &Transition| {
            let here = |id: &String| t.required.iter().chain(&t.optional).any(|f| &f.id == id);
            of(t).iter().any(|id| !here(id))
        };
        let on_issue = match ways.iter().any(elsewhere) {
            true => self.jira.edit_fields(key).await.unwrap_or_default(),
            false => vec![],
        };
        let form = |f: &CreateField, must: bool| {
            let mut v = field_form(f, None);
            v["must"] = json!(must);
            v
        };
        let ways = ways.iter().map(|t| {
            let ids = of(t);
            let (known, more): (Vec<_>, Vec<_>) =
                t.optional.iter().partition(|f| ids.contains(&f.id));
            let all = || t.required.iter().chain(&t.optional);
            let others = on_issue
                .iter()
                .filter(|f| ids.contains(&f.id) && !all().any(|h| h.id == f.id));
            let fields = t.required.iter().map(|f| form(f, true));
            let fields = fields.chain(known.into_iter().chain(others).map(|f| form(f, false)));
            json!({"id": t.id, "name": t.name, "to": t.to, "done": t.done,
                   "fields": fields.collect::<Vec<_>>(),
                   "more": more.into_iter().map(|f| form(f, false)).collect::<Vec<_>>()})
        });
        Ok(
            json!({"key": issue.key, "status": issue.status, "done": issue.done,
                  "changes": ways.collect::<Vec<_>>()}),
        )
    }

    /// Make the change `id` of [`Self::status_changes`]. `entered`: the values of its fields, by
    /// id. When Jira refuses it for the lack of others, nothing is changed and they are "needs".
    pub async fn change_status_of(
        &self,
        key: &str,
        id: &str,
        entered: &Map<String, Value>,
    ) -> Result<Value> {
        let ways = self.jira.transitions(key).await?;
        let way = ways.iter().find(|t| t.id == id).ok_or_else(|| {
            anyhow!("Jira does not offer this change of status for {key} any more. Open the dialog again")
        })?;
        let cloud = self.s.jira_deployment == JiraDeployment::Cloud;
        let value = |f: &CreateField| match entered.get(&f.id) {
            Some(input) => jira_value(f, input, cloud),
            None => Ok(None),
        };
        let mut fields = Map::new();
        for f in &way.required {
            let v = value(f)?.ok_or_else(|| anyhow!("Jira requires {} for this change", f.name))?;
            fields.insert(f.id.clone(), v);
        }
        for f in &way.optional {
            if let Some(v) = value(f)? {
                fields.insert(f.id.clone(), v);
            }
        }
        let mut here: Vec<CreateField> = way.required.clone();
        here.extend(way.optional.iter().cloned());
        // what is not on the screen of the change is entered on the issue before it
        let mut before = Map::new();
        let elsewhere = |id: &String| !here.iter().any(|f| &f.id == id);
        if entered.keys().any(elsewhere) {
            for f in self.jira.edit_fields(key).await? {
                if elsewhere(&f.id) {
                    if let Some(v) = value(&f)? {
                        before.insert(f.id.clone(), v);
                    }
                }
            }
        }
        if self.s.dry_run {
            tracing::info!("[dry-run] would change the status of {key} to {}", way.to);
            return Ok(json!({"dry_run": true, "status": way.to}));
        }
        if !before.is_empty() {
            self.jira.enter_fields(key, &before).await?;
        }
        let Err(e) = self.jira.change_status(key, way, &fields).await else {
            return Ok(json!({"dry_run": false, "status": way.to}));
        };
        let mut found: Vec<CreateField> = named(&e, &here).into_iter().cloned().collect();
        let (ids, words) =
            crate::trouble::of(&e).map_or_else(Default::default, |r| r.about_fields());
        let unknown = ids.iter().any(|id| !here.iter().any(|f| &f.id == id));
        if unknown || (found.is_empty() && !words.is_empty()) {
            let on_issue = self.jira.edit_fields(key).await.unwrap_or_default();
            let more = named(&e, &on_issue).into_iter();
            found.extend(more.filter(|f| !here.iter().any(|h| h.id == f.id)).cloned());
        }
        if found.is_empty() {
            return Err(e);
        }
        let ids: Vec<String> = found.iter().map(|f| f.id.clone()).collect();
        self.keep_asked(key, way, &ids);
        let forms = found
            .iter()
            .map(|f| field_form(f, entered.get(&f.id).cloned()));
        let said = crate::trouble::of(&e).map(|r| r.said.clone());
        Ok(json!({"needs": forms.collect::<Vec<_>>(), "said": said, "status": way.to}))
    }
}
