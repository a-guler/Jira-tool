//! Questions to the AI about many needs at once. An answer is kept for each need by itself, so
//! that it is found again whatever the request held besides, and what says the same is asked once.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::stream::{self, StreamExt};
use futures::FutureExt;
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::json;

use crate::ai::{Entries, Learned};
use crate::ai_work::Work;
use crate::analyzer::{language_rule, wait_cancelled, Analyzer};
use crate::diagnostics::{ENDED, LEFT_OUT};
use crate::progress::{count, Tracker};

use super::near::passages;

/// An answer about one entry of a request, by the entry's number.
pub(super) trait Numbered: Sized {
    /// The answer about all of them, as the AI writes it. Its name tells what the request was for.
    type All: DeserializeOwned + JsonSchema + Send;
    fn each(all: Self::All) -> Vec<Self>;
    fn number(&mut self) -> &mut u32;
    /// It has a result, but nothing of what the result has to be based on: it is asked again, and
    /// does not count if that does not help.
    fn is_bare(&self) -> bool {
        false
    }
}

/// A kind of question.
pub(super) struct Question<'a> {
    pub system: &'a str,
    /// Another one when the form of the entries changes, so that kept answers are not used again
    pub version: &'static str,
    /// What comes before the entries
    pub head: &'static str,
    /// What an entry is called: "Need"
    pub entry: &'static str,
    /// Entries in one request; fewer when they are long
    pub most: usize,
    /// The part of the work it is, for the numbers of the job ([`crate::progress::count`])
    pub part: &'static str,
}

/// One thing to ask about.
#[derive(Clone, Debug, Default)]
pub(super) struct Entry {
    /// The Jira project it belongs to, and what its answer is kept as there
    pub project: String,
    pub name: String,
    /// The key of the issue it is about, if it is about one
    pub key: String,
    /// What this one and others are asked with: it comes before them, once in a request
    pub about: Arc<str>,
    /// All it says, also when it is asked about by itself
    pub text: String,
    /// The part of the text before its capabilities, and these
    pub lead: String,
    pub caps: Vec<Cap>,
}

/// A capability that is shown with an entry. One that several entries of a request have is
/// described once.
#[derive(Clone, Debug, Default)]
pub(super) struct Cap {
    /// The same one has the same product and id
    pub of: String,
    pub id: String,
    pub key: String,
    /// Its title, with its product and part
    pub title: String,
    /// All it says, and how much of it is shown with one entry
    pub body: String,
    pub most: usize,
    pub linked: bool,
    /// How it is described with this entry alone
    pub line: String,
}

/// Characters of a capability that several entries have; each looks for something else in it.
const COMMON: usize = 1500;
/// The heading of what several entries have.
pub(crate) const SEVERAL: &str = "Capabilities of several needs:";
/// Stands with an entry in the place of the description.
pub(crate) const ABOVE: &str = "above";

/// The text of a request: the entries at `places`, each with its number.
fn written(q: &Question, entries: &[Entry], places: &[(usize, usize)]) -> String {
    let of = |c: &Cap| (c.of.clone(), c.id.clone());
    let mut users: HashMap<(String, String), Vec<usize>> = HashMap::new();
    let mut called: HashMap<&str, HashSet<(String, String)>> = HashMap::new();
    let caps = || places.iter().flat_map(|(_, i)| entries[*i].caps.iter());
    for (_, i) in places {
        for c in &entries[*i].caps {
            users.entry(of(c)).or_default().push(*i);
            called.entry(&c.key).or_default().insert(of(c));
        }
    }
    // a key that means two of them says nothing without the description
    let common =
        |c: &Cap| !c.key.is_empty() && called[c.key.as_str()].len() == 1 && users[&of(c)].len() > 1;
    let mut text = format!("{}{}", q.head, entries[places[0].1].about);
    let mut told = HashSet::new();
    for c in caps().filter(|c| common(c)) {
        if !told.insert(of(c)) {
            continue;
        }
        if told.len() == 1 {
            text.push_str(&format!("\n{SEVERAL}"));
        }
        let users = &users[&of(c)];
        let words: Vec<&str> = users.iter().map(|i| entries[*i].lead.as_str()).collect();
        let most = match c.most {
            usize::MAX => usize::MAX,
            n => (n * (users.len() + 1) / 2).min(COMMON),
        };
        let body = passages(&c.body, &words.join(" "), most);
        let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
        text.push_str(&format!("\n- {}: {} | {body}", c.key, c.title));
    }
    if !told.is_empty() {
        text.push('\n');
    }
    for (n, i) in places {
        let e = &entries[*i];
        let key = match e.key.as_str() {
            "" => String::new(),
            key => format!(" [{key}]"),
        };
        text.push_str(&format!("\n=== {} {n}{key}\n", q.entry));
        if !e.caps.iter().any(common) {
            text.push_str(&e.text);
            continue;
        }
        text.push_str(&e.lead);
        for c in &e.caps {
            let linked = if c.linked { " [linked]" } else { "" };
            match common(c) {
                true => text.push_str(&format!("\n- {}: {ABOVE}{linked}", c.key)),
                false => text.push_str(&format!("\n{}", c.line)),
            }
        }
    }
    text
}

/// Entries with the same capabilities next to each other, so that they come into one request.
fn alike_together<'a>(
    mut left: Vec<(usize, &'a str)>,
    entries: &[Entry],
    most: usize,
) -> Vec<(usize, &'a str)> {
    let of = |i: usize| entries[i].caps.iter().map(|c| (&c.of, &c.id));
    if left.len() <= most || left.iter().all(|x| entries[x.0].caps.is_empty()) {
        return left;
    }
    let mut out: Vec<(usize, &str)> = Vec::with_capacity(left.len());
    let mut there = HashSet::new();
    while !left.is_empty() {
        if out.len().is_multiple_of(most) {
            there.clear();
        }
        // the first one of those that have the most in common with the request
        let common = |i: usize| of(i).filter(|c| there.contains(c)).count();
        let best = (0..left.len()).max_by_key(|k| (common(left[*k].0), left.len() - k));
        let x = left.remove(best.unwrap_or(0));
        there.extend(of(x.0));
        out.push(x);
    }
    out
}

/// What the AI said, by the place of the entry.
pub(super) struct Said<T> {
    pub about: HashMap<usize, T>,
    /// Why an entry has no answer
    pub why: Option<anyhow::Error>,
}

/// The answers with the numbers of their entries.
fn named<T: Numbered>(all: T::All) -> Vec<(String, T)> {
    let numbered = |mut v: T| (v.number().to_string(), v);
    let whole = T::each(all).into_iter().filter(|v| !v.is_bare());
    whole.map(numbered).collect()
}

impl Analyzer {
    /// Ask about all `entries`. After the job was cancelled, what was answered until then is
    /// returned.
    pub(super) async fn ask_about<T>(
        &self,
        q: &Question<'_>,
        entries: &[Entry],
        tracker: &Tracker,
    ) -> Said<T>
    where
        T: Numbered + Clone + Serialize + DeserializeOwned + Send,
    {
        let mut said = Said {
            about: HashMap::new(),
            why: None,
        };
        let system = &format!("{}{}", q.system, language_rule(&self.s.output_language));
        let work = Work::of(&T::All::schema_name());
        let print = |e: &Entry| {
            let asked = format!("{}{system}{}{}", q.version, q.head, e.about);
            self.fingerprint(work, &asked, &e.text)
        };
        // the first one that says so is asked, for all of them
        let mut first: HashMap<(&str, &str), usize> = HashMap::new();
        let mut open: Vec<(&str, Vec<(usize, &str)>)> = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            if *first.entry((&e.about, &e.text)).or_insert(i) != i {
                continue;
            }
            let kept = self.store.cached_result(&e.project, &e.name, &print(e));
            let kept = kept.ok().flatten();
            match kept.and_then(|v| serde_json::from_value(v).ok()) {
                Some(v) => drop(said.about.insert(i, v)),
                None => match open.iter_mut().find(|o| *o.0 == *e.about) {
                    Some(o) => o.1.push((i, &e.text)),
                    None => open.push((&e.about, vec![(i, &e.text)])),
                },
            }
        }
        let kept = said.about.len();
        let to_ask: usize = open.iter().map(|o| o.1.len()).sum();
        let calls = |of| crate::fit::batches(of, q.most, |x: &(usize, &str)| x.1);
        let calls: Vec<_> = (open.into_iter())
            .flat_map(|o| calls(alike_together(o.1, entries, q.most)))
            .collect();
        tracker.set_total(tracker.snapshot().total + calls.len());
        let learned = &Learned::default();
        let mut work = Vec::new();
        for call in calls {
            let places: Vec<usize> = call.into_iter().map(|x| x.0).collect();
            let one = async move {
                let stop = || tracker.cancelled() || tracker.over_budget();
                if stop() {
                    return (vec![], None);
                }
                let numbers = (1..=places.len()).map(|n| (n.to_string(), String::new()));
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head: q.head,
                    entries: numbers.collect(),
                    learned,
                    stop: &stop,
                };
                let write = |of: &[usize]| {
                    let of: Vec<_> = of.iter().map(|k| (k + 1, places[*k])).collect();
                    written(q, entries, &of)
                };
                let call = question.each_whole(&write, named::<T>);
                let found = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return (vec![], None),
                };
                if found.again > 0 {
                    count(q.part, LEFT_OUT, found.again);
                }
                if found.ended > 0 {
                    count(q.part, ENDED, found.ended);
                }
                let none = usize::from(found.found.is_empty());
                tracker.batch_done(1 - none, none);
                let about = found.found.into_iter().map(|(k, v)| (places[k], v));
                (about.collect::<Vec<(usize, T)>>(), found.error)
            };
            work.push(one.boxed());
        }
        let mut answers = stream::iter(work).buffer_unordered(self.s.ai_concurrency.max(1));
        while let Some((found, why)) = answers.next().await {
            for (i, v) in &found {
                let e = &entries[*i];
                let kept = json!(v);
                let kept = (self.store).put_cached_result(&e.project, &e.name, &print(e), &kept);
                if let Err(e) = kept {
                    tracing::warn!("could not keep an answer: {e:#}");
                }
            }
            said.about.extend(found);
            said.why = said.why.or(why);
        }
        drop(answers);
        count(q.part, "Questions", to_ask + kept);
        count(q.part, "Answers kept from earlier", kept);
        if !tracker.cancelled() {
            let open = (to_ask + kept).saturating_sub(said.about.len());
            count(q.part, "Without an answer", open);
        }
        for (i, e) in entries.iter().enumerate() {
            let asked = first[&(&*e.about, e.text.as_str())];
            if asked != i {
                if let Some(v) = said.about.get(&asked).cloned() {
                    said.about.insert(i, v);
                }
            }
        }
        said
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(key: &str, id: &str, linked: bool) -> Cap {
        Cap {
            of: "MAP".into(),
            id: id.into(),
            key: key.into(),
            title: format!("Title of {id} (of Map)"),
            body: format!("All about {id}."),
            most: 600,
            linked,
            line: format!("- {key}: Title of {id} | All about {id}."),
        }
    }

    fn entry(key: &str, caps: Vec<Cap>) -> Entry {
        let lead = format!("What {key} needs\nCapabilities:");
        let lines: Vec<&str> = caps.iter().map(|c| c.line.as_str()).collect();
        Entry {
            key: key.into(),
            text: format!("{lead}\n{}", lines.join("\n")),
            lead,
            caps,
            ..Entry::default()
        }
    }

    fn question() -> Question<'static> {
        Question {
            system: "",
            version: "1",
            head: "Needs.\n",
            entry: "Need",
            most: 2,
            part: "",
        }
    }

    #[test]
    fn what_several_needs_have_is_described_once() {
        let entries = [
            entry("K-1", vec![cap("M-1", "a", false), cap("M-2", "b", false)]),
            entry("K-2", vec![cap("M-1", "a", true)]),
            entry("K-3", vec![cap("M-3", "c", false)]),
            // another one with the key of the last one
            entry("K-4", vec![cap("M-3", "d", false), cap("M-3", "c", false)]),
        ];
        let q = question();
        assert_eq!(
            written(&q, &entries, &[(1, 0), (2, 1), (3, 2)]),
            "Needs.\n\n\
             Capabilities of several needs:\n\
             - M-1: Title of a (of Map) | All about a.\n\n\
             === Need 1 [K-1]\nWhat K-1 needs\nCapabilities:\n\
             - M-1: above\n- M-2: Title of b | All about b.\n\
             === Need 2 [K-2]\nWhat K-2 needs\nCapabilities:\n- M-1: above [linked]\n\
             === Need 3 [K-3]\nWhat K-3 needs\nCapabilities:\n- M-3: Title of c | All about c."
        );
        let two = written(&q, &entries, &[(1, 2), (2, 3)]);
        assert!(!two.contains("above"), "{two}");
        // asked by itself it is what it was
        let one = written(&q, &entries, &[(7, 1)]);
        assert_eq!(
            one,
            format!("Needs.\n\n=== Need 7 [K-2]\n{}", entries[1].text)
        );
    }

    #[test]
    fn needs_with_the_same_capabilities_come_together() {
        let with = |ids: &[&str]| entry("K", ids.iter().map(|i| cap(i, i, false)).collect());
        let entries = [
            with(&["a", "b"]),
            with(&["c"]),
            with(&["b"]),
            with(&["c", "d"]),
            with(&[]),
        ];
        let order = |most| {
            let all = (0..5).map(|i| (i, "")).collect();
            let of = alike_together(all, &entries, most).into_iter();
            of.map(|x| x.0).collect::<Vec<_>>()
        };
        assert_eq!(order(2), [0, 2, 1, 3, 4]);
        assert_eq!(order(5), [0, 1, 2, 3, 4], "all in one request");
    }
}
