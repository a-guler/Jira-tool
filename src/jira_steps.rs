//! The steps of many tests at once, for texts that tell what the tests check. Xray keeps them
//! outside the description: in a field of its own that a search can read, in its export of tests,
//! or one test at a time. What works here is found out with the first tests and kept.
use std::collections::HashMap;

use anyhow::{Context, Result};
use futures::stream::{self, StreamExt};
use reqwest::Method;
use serde_json::Value;

use super::{parse_steps, step_text, str_at, JiraClient};
use crate::config::JiraDeployment;
use crate::models::TestStep;
use crate::polite::MAX_PARALLEL;
use crate::sync::Locked;

pub(super) const MANUAL_STEPS: &str = "Manual Test Steps";
const SCENARIO: &str = "Cucumber Scenario";
/// Tests in one request.
const AT_ONCE: usize = 50;
/// Tests read one by one at most.
const MOST_ONE_BY_ONE: usize = 1000;

type Steps = HashMap<String, Vec<TestStep>>;

/// Where the steps of many tests are read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum From {
    /// Xray's field, with a search of Jira
    Field,
    /// Xray's export of tests
    Export,
    /// Each test on its own
    Each,
}

/// A Gherkin scenario, as one step that says it all.
fn scenario(text: &str) -> Vec<TestStep> {
    let action = text.trim().to_string();
    if action.is_empty() {
        return vec![];
    }
    vec![TestStep {
        action,
        data: String::new(),
        expected: String::new(),
    }]
}

/// The steps of a field or a definition: a list, or a text (JSON or a scenario).
fn steps_in(v: &Value) -> Vec<TestStep> {
    let Some(text) = v.as_str() else {
        return parse_steps(v);
    };
    match serde_json::from_str::<Value>(text) {
        Ok(inner) if !inner.is_string() => parse_steps(&inner),
        _ => scenario(text),
    }
}

impl JiraClient {
    pub(super) async fn read_many_steps(&self, keys: &[String]) -> Result<Steps> {
        let mode = self.s.test_steps_mode.as_str();
        let Some(first) = keys.first().filter(|_| mode != "description") else {
            return Ok(Steps::new());
        };
        if let Some(x) = &self.xray {
            return x.steps_of(keys).await;
        }
        if self.s.jira_deployment != JiraDeployment::Server {
            return Ok(Steps::new());
        }
        // an Xray that does not tell its statuses still has steps
        let api = match mode {
            "zephyr" => Some("zephyr"),
            _ if self.xray_here().await? => Some("xray"),
            _ => self.find_steps_api(first).await?,
        };
        match api {
            Some("zephyr") => return self.steps_from(From::Each, keys).await,
            Some(_) => {}
            None => return Ok(Steps::new()),
        }
        let known = *self.steps_read.locked();
        if let Some(way) = known {
            return self.steps_from(way, keys).await;
        }
        // a few tests may have no steps at all: that says nothing about the way
        let some = &keys[..keys.len().min(AT_ONCE)];
        for way in [From::Field, From::Export, From::Each] {
            let few = match way {
                From::Each => &some[..some.len().min(8)],
                _ => some,
            };
            match self.steps_from(way, few).await {
                Ok(s) if s.values().any(|s| !s.is_empty()) => {
                    tracing::info!("steps of many tests: {way:?}");
                    *self.steps_read.locked() = Some(way);
                    if few.len() == keys.len() {
                        return Ok(s);
                    }
                    return self.steps_from(way, keys).await;
                }
                Ok(_) => {}
                Err(e) if way == From::Each => return Err(e),
                Err(e) => tracing::warn!("steps of many tests not read with {way:?}: {e:#}"),
            }
        }
        Ok(Steps::new())
    }

    async fn steps_from(&self, way: From, keys: &[String]) -> Result<Steps> {
        let mut ids: Vec<String> = vec![];
        if way == From::Field {
            for name in [MANUAL_STEPS, SCENARIO] {
                ids.extend(self.field_ids(name).await?);
            }
            if ids.is_empty() {
                return Ok(Steps::new());
            }
        }
        let ids = &ids;
        let read = |some: Vec<String>| async move {
            match way {
                From::Field => self.steps_by_field(ids, &some).await,
                From::Export => self.steps_exported(&some).await,
                From::Each => {
                    let steps = crate::jira::JiraApi::test_steps(self, &some[0]).await?;
                    Ok(Steps::from([(some[0].clone(), steps)]))
                }
            }
        };
        let (size, keys) = match way {
            From::Each => (1, &keys[..keys.len().min(MOST_ONE_BY_ONE)]),
            _ => (AT_ONCE, keys),
        };
        let chunks: Vec<Vec<String>> = keys.chunks(size).map(<[String]>::to_vec).collect();
        let pages: Vec<Result<Steps>> = stream::iter(chunks)
            .map(read)
            .buffered(MAX_PARALLEL)
            .collect()
            .await;
        let mut out = Steps::new();
        for p in pages {
            out.extend(p.context("reading test steps")?);
        }
        Ok(out)
    }

    async fn steps_by_field(&self, ids: &[String], keys: &[String]) -> Result<Steps> {
        let q = [
            ("jql", format!("key in ({})", keys.join(", "))),
            ("fields", ids.join(",")),
            ("maxResults", keys.len().to_string()),
        ];
        let ask = self.req(Method::GET, "/rest/api/2/search").query(&q);
        let v = self.send(ask).await?;
        let of = |i: &Value| {
            let steps = ids.iter().map(|id| steps_in(&i["fields"][id.as_str()]));
            let steps = steps.into_iter().find(|s| !s.is_empty());
            (str_at(i, &["key"]).to_string(), steps.unwrap_or_default())
        };
        let list = v["issues"].as_array().into_iter().flatten();
        Ok(list.map(of).collect())
    }

    async fn steps_exported(&self, keys: &[String]) -> Result<Steps> {
        let ask = self
            .req(Method::GET, "/rest/raven/1.0/api/test")
            .query(&[("keys", keys.join(";"))]);
        let v = self.send(ask).await?;
        let of = |t: &Value| {
            let d = &t["definition"];
            let steps = match step_text(d).is_empty() || d.is_array() {
                true => steps_in(d),
                false => steps_in(&Value::String(step_text(d))),
            };
            (str_at(t, &["key"]).to_string(), steps)
        };
        Ok(v.as_array().into_iter().flatten().map(of).collect())
    }
}
