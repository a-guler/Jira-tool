//! What the app learnt about an AI server by asking it: which parts of a request a model refuses,
//! how much it can hold, how its tokens count. It is kept across restarts, so the server is not
//! asked in ways again that it refused before.
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::OwnedMutexGuard;

use crate::config::{JsonMode, Settings};
use crate::store::Store;
use crate::sync::Locked;

/// How a model on this server wants its requests.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Way {
    /// Only the newer "responses" address knows the model
    pub responses: bool,
    /// The address needs "/v1" added
    pub v1: bool,
    pub format: JsonMode,
    pub role: Role,
    /// The name of the limit for the answer's length
    pub limit: String,
    /// Room for the answer when what is set (or the server's own limit) was too little
    pub room: Option<u32>,
    /// The longest answer the model can give
    pub most: Option<u32>,
    /// Tokens the model can read and write in one request
    pub context: Option<u32>,
    pub stream: bool,
    /// Its answers in pieces never say that they are finished
    pub endless: bool,
    /// Parts of the request the server refused
    pub without: BTreeSet<String>,
    /// Thinking levels the server refused, while it may know others
    #[serde(default)]
    pub not_levels: BTreeSet<String>,
    /// The gateway (LiteLLM) passes the thinking level on only when the request says so
    #[serde(default)]
    pub pass_level: bool,
    /// The gateway takes the thinking level as "reasoning": {"effort": …}
    #[serde(default)]
    pub other_level: bool,
}

/// The part of a request with the thinking level.
pub(crate) const LEVEL: &str = "reasoning_effort";

impl Way {
    /// The usual way, before the server refused anything.
    pub fn usual(format: JsonMode) -> Self {
        Way {
            responses: false,
            v1: false,
            format,
            role: Role::System,
            limit: "max_tokens".into(),
            room: None,
            most: None,
            context: None,
            stream: false,
            endless: false,
            without: BTreeSet::new(),
            not_levels: BTreeSet::new(),
            pass_level: false,
            other_level: false,
        }
    }

    /// The level to send where `set` is set: it, or the nearest one that was not refused.
    pub fn level(&self, set: &'static str) -> Option<&'static str> {
        let next: &[&'static str] = match set {
            "high" => &["high", "medium", "low"],
            "medium" => &["medium", "low", "high"],
            _ => &["low", "medium"],
        };
        let known = |l: &&&'static str| !self.not_levels.contains(**l);
        next.iter().find(known).copied()
    }
}

/// Who gives the instructions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Role {
    System,
    Developer,
    /// No such role: they are at the start of the user's text
    User,
}

/// What is written down about a model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    way: Option<Way>,
    /// The formats it answered in
    formats: BTreeSet<String>,
    /// Tokens the server counted for each one estimated, in tenths
    count: Option<u32>,
    /// Thinking levels it answered with. None: written down by an earlier version, which gave up
    /// on the level for good after a single refusal
    #[serde(default)]
    levels: Option<BTreeSet<String>>,
}

/// What is known about the models of one server.
#[derive(Default)]
pub struct Learnt {
    pub(crate) ways: Mutex<HashMap<String, Way>>,
    /// Models that have answered, with the format they were asked in
    pub(crate) proven: Mutex<BTreeSet<(String, String)>>,
    /// Models for which leaving parts out did not help
    pub(crate) hopeless: Mutex<BTreeSet<String>>,
    /// Tokens a model's server counted for each one estimated
    pub(crate) counts: Mutex<HashMap<String, f64>>,
    /// Thinking levels a model has answered with
    pub(crate) levels: Mutex<BTreeSet<(String, String)>>,
    /// Refusals in a row of a level it has answered with
    pub(crate) doubts: AtomicU32,
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// As it was last written down
    kept: Mutex<HashMap<String, Kept>>,
    place: Option<(Arc<Store>, String)>,
}

/// Where it is written down: server -> model -> { "at", "known" }.
const KEY: &str = "ai_learnt";
/// Servers are changed: after this many days the app finds out again.
const DAYS: i64 = 14;
/// Servers (with their settings) that are remembered.
const SERVERS: usize = 8;

impl Learnt {
    pub(crate) fn answered(&self, model: &str) -> bool {
        self.proven.locked().iter().any(|(m, _)| m == model)
    }

    /// Until a model has answered, its requests go one by one, so that not every one of them runs
    /// into the same refusals. A refusal comes quickly: after `wait` the others go too.
    pub(crate) async fn turn(&self, model: &str, wait: Duration) -> Option<OwnedMutexGuard<()>> {
        if self.answered(model) {
            return None;
        }
        let turn = self.turns.locked().entry(model.into()).or_default().clone();
        let mine = tokio::time::timeout(wait, turn.lock_owned()).await.ok()?;
        (!self.answered(model)).then_some(mine)
    }

    /// Write down what is known about a model that has just answered, when it is new.
    pub(crate) fn keep(&self, model: &str) {
        let Some((store, server)) = &self.place else {
            return;
        };
        let now = Kept {
            way: self.ways.locked().get(model).cloned(),
            formats: {
                let all = self.proven.locked();
                let of = all.iter().filter(|(m, _)| m == model);
                of.map(|(_, f)| f.clone()).collect()
            },
            count: self
                .counts
                .locked()
                .get(model)
                .map(|c| (c * 10.0).ceil() as u32),
            levels: {
                let all = self.levels.locked();
                let of = all.iter().filter(|(m, _)| m == model);
                Some(of.map(|(_, l)| l.clone()).collect())
            },
        };
        let before = self.kept.locked().insert(model.into(), now.clone());
        if before.as_ref() == Some(&now) {
            return;
        }
        let written = store.change_setting(KEY, |old| {
            let mut all = match old {
                Some(Value::Object(m)) => m,
                _ => Default::default(),
            };
            let at = crate::store::now();
            // the server that was not used for longest makes room
            if !all.contains_key(server) && all.len() >= SERVERS {
                let last = |v: &Value| v["used"].as_str().unwrap_or_default().to_string();
                let oldest = all.iter().min_by_key(|(_, v)| last(v)).map(|x| x.0.clone());
                oldest.map(|o| all.remove(&o));
            }
            let of = all.entry(server.clone()).or_insert_with(|| json!({}));
            let since = match before.is_some() {
                true => of["models"][model]["at"].clone(),
                false => json!(at),
            };
            of["used"] = json!(at);
            of["models"][model] = json!({"at": since, "known": now});
            Ok(Value::Object(all))
        });
        if let Err(e) = written {
            tracing::warn!("what was learnt about {model} was not saved: {e:#}");
        }
    }

    fn load(store: Arc<Store>, server: String) -> Self {
        let all = store.get_setting(KEY).ok().flatten().unwrap_or_default();
        let out = Learnt {
            place: Some((store, server.clone())),
            ..Default::default()
        };
        let now = jiff::Timestamp::now();
        for (model, v) in all[&server]["models"].as_object().into_iter().flatten() {
            let at = v["at"].as_str().and_then(crate::dates::time);
            let fresh = at.is_some_and(|t| now.duration_since(t).as_hours() < DAYS * 24);
            let known = serde_json::from_value::<Kept>(v["known"].clone());
            let (true, Ok(mut k)) = (fresh, known) else {
                continue;
            };
            if let (None, Some(w)) = (&k.levels, &mut k.way) {
                // left out together with others: the server did not name it
                if !w.without.contains("cache_control") {
                    w.without.remove(LEVEL);
                }
            }
            let levels = k.levels.iter().flatten();
            let levels = levels.map(|l| (model.clone(), l.clone()));
            out.levels.locked().extend(levels);
            if let Some(w) = &k.way {
                out.ways.locked().insert(model.clone(), w.clone());
            }
            let formats = k.formats.iter().map(|f| (model.clone(), f.clone()));
            out.proven.locked().extend(formats);
            if let Some(c) = k.count {
                let c = f64::from(c) / 10.0;
                out.counts.locked().insert(model.clone(), c);
            }
            out.kept.locked().insert(model.clone(), k);
        }
        out
    }

    fn forget(&self) {
        self.ways.locked().clear();
        self.proven.locked().clear();
        self.hopeless.locked().clear();
        self.counts.locked().clear();
        self.levels.locked().clear();
        self.kept.locked().clear();
    }
}

/// What is known about every server; clients of the same server share it.
#[derive(Default)]
pub struct Memory {
    store: Option<Arc<Store>>,
    servers: Mutex<HashMap<String, Arc<Learnt>>>,
}

impl Memory {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store: Some(store),
            servers: Default::default(),
        }
    }

    /// What is known about the server of `s`. Settings that shape a request are part of its name.
    pub fn of(&self, s: &Settings) -> Arc<Learnt> {
        let server = crate::analyzer::fingerprint(&[
            "1",
            &s.ai_base_url,
            &format!("{:?} {:?}", s.ai_api_style, s.ai_json_mode),
            &format!("{:?}", s.ai_max_tokens),
            &Value::Object(s.ai_extra_body.clone()).to_string(),
        ]);
        let mut all = self.servers.locked();
        let known = all
            .entry(server.clone())
            .or_insert_with(|| match &self.store {
                Some(store) => Arc::new(Learnt::load(store.clone(), server)),
                None => Default::default(),
            });
        known.clone()
    }

    /// Find out again what the server of `s` supports.
    pub fn forget(&self, s: &Settings) {
        self.of(s).forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_after_a_restart() {
        let store = Arc::new(Store::open(":memory:").unwrap());
        let s = Settings::demo();
        let known = Memory::new(store.clone()).of(&s);
        let way = Way {
            stream: true,
            context: Some(8192),
            without: ["reasoning_effort".to_string()].into(),
            ..Way::usual(JsonMode::Object)
        };
        known.ways.locked().insert("a".into(), way.clone());
        // not written down before the model has answered
        let next = Memory::new(store.clone()).of(&s);
        assert!(!next.answered("a") && next.ways.locked().is_empty());
        known.proven.locked().insert(("a".into(), "-".into()));
        known.counts.locked().insert("a".into(), 1.31);
        known.keep("a");
        let next = Memory::new(store.clone()).of(&s);
        assert_eq!(next.ways.locked().get("a"), Some(&way));
        assert!(next.answered("a") && !next.answered("b"));
        assert_eq!(next.counts.locked().get("a"), Some(&1.4));
        // written down by an earlier version: the thinking level is tried again
        store
            .change_setting(KEY, |v| {
                let mut v = v.unwrap();
                for of in v.as_object_mut().unwrap().values_mut() {
                    let known = of["models"]["a"]["known"].as_object_mut().unwrap();
                    known.remove("levels");
                    known["way"].as_object_mut().unwrap().remove("not_levels");
                }
                Ok(v)
            })
            .unwrap();
        let next = Memory::new(store.clone()).of(&s);
        let without = next.ways.locked()["a"].without.clone();
        assert!(without.is_empty(), "{without:?}");
        assert!(next.ways.locked()["a"].stream);
        // another server, or other settings
        let mut other = s.clone();
        other.ai_max_tokens = Some(900);
        assert!(!Memory::new(store.clone()).of(&other).answered("a"));

        // too long ago
        store
            .change_setting(KEY, |v| {
                let mut v = v.unwrap();
                for of in v.as_object_mut().unwrap().values_mut() {
                    of["models"]["a"]["at"] = json!("2026-01-01T00:00:00Z");
                }
                Ok(v)
            })
            .unwrap();
        assert!(!Memory::new(store).of(&s).answered("a"));
    }

    #[test]
    fn clients_of_a_server_share_it() {
        let m = Memory::default();
        let s = Settings::demo();
        let (a, b) = (m.of(&s), m.of(&s));
        a.proven.locked().insert(("x".into(), "-".into()));
        assert!(b.answered("x"));
        m.forget(&s);
        assert!(!a.answered("x"));
    }
}
