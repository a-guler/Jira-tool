//! How much the AI is used: requests, tokens, time and failures for each day, project, feature
//! and model. Only numbers are kept.
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::store::Store;

/// Days that are kept.
const KEEP_DAYS: i64 = 400;

/// One request to the AI, or what came of an earlier one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Used {
    pub feature: String,
    pub model: String,
    pub requests: u64,
    /// The request got no answer
    pub failed: u64,
    /// The server was busy and the request was sent again
    pub busy: u64,
    /// Answers that could not be used as they were
    pub unread: u64,
    /// Answers of the backup model
    pub backup: u64,
    pub input: u64,
    pub output: u64,
    /// Of `input`, tokens the server read from its cache
    pub cached: u64,
    /// Requests whose tokens the app estimated
    pub estimated: u64,
    /// Milliseconds until the answers were there
    pub ms: u64,
}

impl Used {
    /// By the kind of question that is being asked.
    pub fn now(model: &str) -> Self {
        Self::of(&crate::ai_work::answer(), model)
    }

    pub fn of(answer: &str, model: &str) -> Self {
        Self {
            feature: crate::privacy::feature(answer),
            model: match model.is_empty() {
                true => "demo".into(),
                false => model.into(),
            },
            ..Default::default()
        }
    }

    pub fn answered(
        self,
        input: u64,
        output: u64,
        cached: u64,
        took: Duration,
        estimated: bool,
    ) -> Self {
        Self {
            requests: 1,
            input,
            output,
            cached,
            estimated: estimated.into(),
            ms: took.as_millis() as u64,
            ..self
        }
    }

    pub fn failed(self, took: Duration) -> Self {
        Self {
            requests: 1,
            failed: 1,
            ms: took.as_millis() as u64,
            ..self
        }
    }
}

/// Adds up what is used in the database.
#[derive(Default)]
pub struct UsageLog(Option<Arc<Store>>);

impl UsageLog {
    pub fn new(store: Arc<Store>) -> Self {
        let first = crate::dates::plus_days(crate::dates::today(), -KEEP_DAYS);
        if let Err(e) = store.drop_usage_before(&first.to_string()) {
            tracing::warn!("old usage numbers were not removed: {e:#}");
        }
        Self(Some(store))
    }

    pub fn note(&self, u: Used) {
        let Some(store) = &self.0 else { return };
        let project = crate::privacy::now_about().project;
        let day = crate::dates::today().to_string();
        if let Err(e) = store.add_usage(&day, &project, &u) {
            tracing::warn!("the usage of the AI was not written down: {e:#}");
        }
    }
}

/// The numbers of the last `days` days, today included, for the page.
pub fn view(store: &Store, days: i64) -> anyhow::Result<Value> {
    let today = crate::dates::today();
    let from = crate::dates::plus_days(today, 1 - days.clamp(1, KEEP_DAYS));
    Ok(serde_json::json!({
        "from": from.to_string(),
        "to": today.to_string(),
        "rows": store.usage_since(&from.to_string())?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn adds_up_by_day_project_feature_and_model() {
        let store = Arc::new(Store::open(":memory:").unwrap());
        let log = UsageLog::new(store.clone());
        let s = Duration::from_secs(2);
        let about = crate::privacy::About {
            project: "SHOP".into(),
            ..Default::default()
        };
        crate::privacy::about(about, async {
            log.note(Used::of("GapAnalysis", "m").answered(100, 20, 40, s, false));
            log.note(Used::of("GapAnalysis", "m").answered(50, 10, 0, s, true));
            log.note(Used::of("GapAnalysis", "m").failed(s));
        })
        .await;
        log.note(Used::of("BugAnswer", "").answered(7, 3, 0, s, true));
        let v = view(&store, 7).unwrap();
        let rows = v["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let shop = rows.iter().find(|r| r["project"] == "SHOP").unwrap();
        assert_eq!(shop["feature"], "Story analysis");
        let n = |k: &str| shop[k].as_u64().unwrap();
        assert_eq!((n("requests"), n("failed"), n("estimated")), (3, 1, 1));
        assert_eq!((n("input"), n("output"), n("cached")), (150, 30, 40));
        assert_eq!(n("ms"), 6000);
        let bug = rows.iter().find(|r| r["project"] == "").unwrap();
        assert_eq!(bug["model"], "demo");

        store
            .add_usage("2020-01-01", "", &Used::of("X", "m").failed(s))
            .unwrap();
        assert_eq!(store.usage_since("2000-01-01").unwrap().len(), 3);
        UsageLog::new(store.clone());
        assert_eq!(store.usage_since("2000-01-01").unwrap().len(), 2);
    }
}
