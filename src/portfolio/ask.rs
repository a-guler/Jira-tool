//! Questions to the AI about many needs at once. An answer is kept for each need by itself, so
//! that it is found again whatever the request held besides, and what says the same is asked once.
use std::collections::HashMap;
use std::sync::Arc;

use futures::stream::{self, StreamExt};
use futures::FutureExt;
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::json;

use crate::ai::{Entries, Learned};
use crate::ai_work::Work;
use crate::analyzer::{language_rule, wait_cancelled, Analyzer};
use crate::progress::{count, Tracker};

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
    pub text: String,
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
        let print = |e: &Entry| {
            let asked = format!("{}{system}{}{}", q.version, q.head, e.about);
            self.fingerprint(Work::Analysis, &asked, &e.text)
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
        let calls: Vec<_> = open.into_iter().flat_map(|o| calls(o.1)).collect();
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
                let numbered = places.iter().enumerate().map(|(k, i)| {
                    let (n, e) = (k + 1, &entries[*i]);
                    let key = match e.key.as_str() {
                        "" => String::new(),
                        key => format!(" [{key}]"),
                    };
                    (
                        n.to_string(),
                        format!("=== {} {n}{key}\n{}", q.entry, e.text),
                    )
                });
                let head = format!("{}{}", q.head, entries[places[0]].about);
                let question = Entries {
                    ai: self.ai.as_ref(),
                    system,
                    head: &head,
                    entries: numbered.collect(),
                    learned,
                    stop: &stop,
                };
                let call = question.each_whole(named::<T>);
                let found = tokio::select! {
                    r = call => r,
                    _ = wait_cancelled(tracker) => return (vec![], None),
                };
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
