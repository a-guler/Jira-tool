//! One requirement step by step: which capabilities the AI was shown and why, what it answered,
//! and what the app made of the answer. No result is changed.
use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use serde_json::{json, Value};

use super::compare::{wanted, Fit};
use super::judge::{Asked, Finding, How, NeedVerdict, Target, With};
use super::proof::UNPROVEN;
use super::terms::Terms;
use super::{Followed, Item, Relation, CHECK};
use crate::analyzer::Analyzer;
use crate::progress::Tracker;

/// A question about the requirement, with the answer.
#[derive(Clone, Debug, Default, Serialize)]
struct Step {
    sent: String,
    /// The fields of the AI's answer; null: there is none
    answer: Value,
    /// Why there is none
    error: String,
    /// What the app understood: "ok", "contradiction" (it does the same, but nothing does it),
    /// "nameless" (provided, but by nothing that was shown) or "none"
    read: &'static str,
    /// The keys of the capabilities the app recognised in the answer
    by: Vec<String>,
    status: &'static str,
}

impl Analyzer {
    /// The steps of the comparison for the requirement `need` of an item. Answers of the last
    /// comparison are used as long as nothing has changed.
    pub async fn need_steps(
        &self,
        followed: &[Followed],
        id: &str,
        need: &str,
        tracker: &Tracker,
    ) -> Result<Value> {
        let map = self.portfolio_map(followed)?;
        let item = map.item(id).ok_or_else(|| anyhow!("no item {id}"))?;
        let uses = |r: &&Relation| r.from == id && How::of(r) == How::Uses;
        let relations: Vec<&Relation> = map.relations.iter().filter(uses).collect();
        let Some(first) = relations.first() else {
            bail!("This project uses no product.");
        };
        let used: Vec<(&Relation, &Item)> = (relations.iter())
            .filter_map(|r| Some((*r, map.item(&r.to)?)))
            .collect();
        let all: Vec<&Item> = used.iter().map(|u| u.1).chain([item]).collect();
        let sides = self.sides_with_texts(&all).await?;
        let mine = sides
            .get(id)
            .ok_or_else(|| anyhow!("no data of {id} yet"))?;
        let with = used.iter().filter_map(|(relation, item)| {
            Some(With {
                relation,
                item,
                offers: sides.get(&item.id)?.offers(item),
                old: Fit::default(),
            })
        });
        // with all the others, as they tell which words are common
        let mut targets = [Target {
            how: How::Uses,
            from: item,
            needs: wanted(first, item, mine),
            with: with.collect(),
            offers: vec![],
            bodies: vec![],
            asked: vec![],
            terms: Terms::of(&self.store, &map, id)?,
            unsure: false,
        }];
        self.look_for_candidates(&mut targets, true, tracker)
            .await?;
        targets[0].asked.retain(|a| a.need.id == need);
        if targets[0].asked.is_empty() {
            bail!("no requirement {need}");
        }
        let listed = self.glance(&mut targets, tracker).await;
        let t = &targets[0];
        let a = &t.asked[0];
        let mut steps = Vec::new();
        let mut end = t.same(a);
        let same = end.is_some();
        if !same && !a.near.is_empty() {
            let (step, f) = self.step(t, a, None, tracker).await;
            steps.push(step);
            end = f;
            if let Some(f) = end.take() {
                end = match t.is_doubtful(a, &f) {
                    false => Some(f),
                    true => {
                        let (step, again) = self.step(t, a, Some(&f), tracker).await;
                        steps.push(step);
                        again.map(|f| t.proven(f))
                    }
                };
            }
        }
        let end = end.unwrap_or_else(|| t.by_text(a));
        let status = match end.how {
            "similarity" | UNPROVEN => CHECK,
            _ => end.status,
        };
        let shown = a.near.iter().map(|x| {
            let (w, c) = t.offers[x.at];
            json!({
                "key": c.key, "text": c.text, "area": c.area, "of": t.with[w].item.name,
                "similar": x.like, "linked": x.linked, "characters": c.body.trim().chars().count(),
                "matched": end.by.iter().any(|b| b.0 == x.at),
            })
        });
        Ok(json!({
            "id": need, "key": a.need.key, "text": a.need.text,
            "characters": a.need.body.trim().chars().count(),
            "products": t.with.iter().map(|w| &w.item.name).collect::<Vec<_>>(),
            "capabilities": t.offers.len(),
            "named": a.named,
            "list_error": listed.why.map(|e| format!("{e:#}")),
            "shown": shown.collect::<Vec<_>>(),
            "same": same,
            "steps": steps,
            "status": status, "how": end.how,
        }))
    }

    /// The question about it, or the second one about what the first answer (`doubt`) named.
    async fn step(
        &self,
        t: &Target<'_>,
        a: &Asked<'_>,
        doubt: Option<&Finding>,
        tracker: &Tracker,
    ) -> (Step, Option<Finding>) {
        let named: Option<Vec<usize>> = doubt.map(|f| f.by.iter().map(|b| b.0).collect());
        let entry = t.entry(a, named.as_deref());
        let question = match doubt {
            None => How::Uses.question(),
            Some(_) => How::Uses.doubt(),
        };
        let sent = entry.text.clone();
        let mut said = self
            .ask_about::<NeedVerdict>(&question, &[entry], tracker)
            .await;
        let v = said.about.remove(&0);
        let f = v.as_ref().and_then(|v| t.read(a, v));
        let read = match (&v, &f) {
            (None, _) => "none",
            (_, Some(_)) => "ok",
            (Some(v), None) if v.contradicts() => "contradiction",
            _ => "nameless",
        };
        let by = f.iter().flat_map(|f| &f.by);
        let step = Step {
            sent,
            answer: json!(v),
            error: said.why.map(|e| format!("{e:#}")).unwrap_or_default(),
            read,
            by: by.map(|b| t.offers[b.0].1.key.clone()).collect(),
            status: f.as_ref().map_or("", |f| f.status),
        };
        (step, f)
    }
}
