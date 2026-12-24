//! Settings edited from the web UI.
//!
//! `.env` / environment variables give the defaults; values saved in the UI are stored in the
//! SQLite database and override them. Secrets (Jira token, AI key) are never sent back to the
//! browser: the UI only learns whether they are set.
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{bail, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::ai::{Ai, Gateway};
use crate::config::{ApiStyle, JiraDeployment, JsonMode, Settings};
use crate::demo::{DemoAi, DemoJira};
use crate::jira::{JiraApi, JiraClient};
use crate::limits::{Meter, Metered};
use crate::models::{Issue, Project};
use crate::privacy::{Private, SentLog};

/// A partial update of the editable settings. `None` = leave unchanged.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    pub demo_mode: Option<bool>,

    pub jira_base_url: Option<String>,
    /// "cloud" | "server"
    pub jira_deployment: Option<String>,
    pub jira_email: Option<String>,
    /// Secret. Empty string = keep the current value (use `clear` to remove it).
    pub jira_api_token: Option<String>,
    pub requirement_types: Option<Vec<String>>,
    pub test_issue_type: Option<String>,
    pub test_link_type: Option<String>,
    pub link_rules: Option<Vec<crate::linkrules::LinkRule>>,
    pub reading: Option<crate::reading::Reading>,
    pub acceptance_criteria_field: Option<String>,
    pub extra_jql: Option<String>,
    pub story_comments: Option<bool>,
    /// YYYY-MM-DD; empty = not known
    pub jira_token_expires: Option<String>,
    pub test_labels: Option<Vec<String>>,
    pub ncr_types: Option<Vec<String>>,
    pub use_ncrs: Option<bool>,
    pub ncr_fields: Option<Vec<String>>,
    pub ncr_verification_fields: Option<Vec<String>>,
    pub style_guide: Option<String>,
    pub test_set_type: Option<String>,
    pub test_set_mode: Option<String>,
    pub confluence_base_url: Option<String>,
    /// Secret. Empty string = keep the current value (use `clear` to remove it).
    pub confluence_api_token: Option<String>,
    pub xray_client_id: Option<String>,
    /// Secret. Empty string = keep the current value (use `clear` to remove it).
    pub xray_client_secret: Option<String>,
    pub xray_cloud_url: Option<String>,
    pub test_steps_mode: Option<String>,
    pub test_preconditions: Option<String>,
    pub test_precondition_field: Option<String>,
    pub test_format: Option<String>,
    pub test_plan_types: Option<Vec<String>>,
    pub test_execution_types: Option<Vec<String>>,
    pub lead_release_days: Option<u32>,
    pub test_fix_version: Option<String>,
    pub style_example_tests: Option<Vec<String>>,
    pub severity_field: Option<String>,
    pub severity_values: Option<Vec<String>>,
    /// Language the AI writes in; empty = English.
    pub output_language: Option<String>,

    /// "openai" | "anthropic"
    pub ai_api_style: Option<String>,
    pub ai_base_url: Option<String>,
    /// Secret. Empty string = keep the current value (use `clear` to remove it).
    pub ai_api_key: Option<String>,
    pub ai_auth_header: Option<String>,
    pub ai_auth_prefix: Option<String>,
    pub ai_extra_headers: Option<HashMap<String, String>>,
    pub ai_model: Option<String>,
    /// "json_schema" | "json_object" | "off"
    pub ai_json_mode: Option<String>,
    /// 0 = server default
    pub ai_max_tokens: Option<u32>,
    pub ai_extra_body: Option<Map<String, Value>>,
    /// "analysis", "drafts", "checks" -> a model of its own; "" = the main model
    pub ai_models: Option<BTreeMap<String, String>>,
    pub ai_backup_model: Option<String>,
    /// "analysis", "drafts", "checks" -> "low", "medium", "high"; "" = the usual one
    pub ai_thinking: Option<BTreeMap<String, String>>,
    pub ai_anthropic_fallbacks: Option<bool>,
    pub ai_prompt_cache: Option<bool>,
    pub ai_session_header: Option<String>,
    pub ai_timeout_s: Option<u64>,
    pub ai_batch_size: Option<usize>,
    pub ai_concurrency: Option<usize>,
    /// Re-analyse pinned projects every N hours; 0 = off.
    pub auto_analyze_hours: Option<u32>,
    /// "HH:MM" local time; empty = any time.
    pub auto_analyze_from: Option<String>,
    pub auto_analyze_to: Option<String>,
    /// "off", "read" or "compare"
    pub portfolio_refresh: Option<String>,
    pub notify_jobs: Option<bool>,
    /// 0 = off
    pub ncr_watch_minutes: Option<u32>,
    pub critical_severities: Option<Vec<String>>,
    /// Light model for simple jobs; empty = off.
    pub ai_light_model: Option<String>,
    /// Stories under this many tokens use the light model; 0 = none.
    pub ai_light_story_tokens: Option<u64>,
    /// Model context window in tokens; 0 = unknown (batches are not size-checked).
    pub ai_context_tokens: Option<u64>,
    /// Most tokens (input + output) one analysis may use; 0 = no limit.
    pub ai_token_budget: Option<u64>,
    /// 0 = no limit
    pub ai_requests_per_minute: Option<u32>,
    /// 0 = no limit
    pub ai_tokens_per_minute: Option<u64>,
    /// Minutes to keep retrying when the gateway is busy; 0 = don't wait.
    pub ai_busy_wait_minutes: Option<u32>,
    pub redact_pii: Option<bool>,
    /// Of "secrets", "emails", "ips", "numbers"
    pub mask_kinds: Option<Vec<String>>,
    pub mask_words: Option<Vec<crate::privacy::MaskWord>>,
    /// "all" | "chapters" | "none"
    pub standards_sending: Option<String>,
    /// "auto" | "yes" | "no"
    pub ai_pictures: Option<String>,
    /// Model for requests with pictures; empty = the main model.
    pub ai_picture_model: Option<String>,

    /// Embedding model name; empty = embeddings off.
    pub emb_model: Option<String>,
    /// Empty = same server and key as the chat model.
    pub emb_base_url: Option<String>,
    /// Secret. Empty string = keep the current value (use `clear` to remove it).
    pub emb_api_key: Option<String>,
    pub emb_match_threshold: Option<f32>,
    pub emb_dup_threshold: Option<f32>,

    pub coverage_weak_below: Option<u8>,
    pub coverage_good_from: Option<u8>,

    pub auto_publish: Option<bool>,
    pub dry_run: Option<bool>,
    /// "stable" | "dev"
    pub update_channel: Option<String>,
    pub auto_update: Option<bool>,
    pub max_publish_per_run: Option<usize>,

    /// Secrets to remove: "jira_api_token" and/or "ai_api_key". Not stored.
    #[serde(default, skip_serializing)]
    pub clear: Vec<String>,
}

fn url_ok(u: &str) -> bool {
    u.is_empty() || u.starts_with("http://") || u.starts_with("https://")
}

/// An address typed without a scheme gets one: https://, or http:// for this computer
/// (local AI servers such as Ollama answer on plain http). Trailing slashes are dropped.
pub fn with_scheme(u: &str) -> String {
    let u = u.trim().trim_end_matches('/');
    if u.is_empty() || u.contains("://") {
        return u.to_string();
    }
    let host = u
        .split(['/', ':'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let local =
        host == "localhost" || host.starts_with("127.") || host == "0.0.0.0" || u.starts_with('[');
    format!("{}://{u}", if local { "http" } else { "https" })
}

/// The start address of a Jira from the address of one of its pages, as copied from the browser:
/// `https://jira.example.com/browse/ABC-1` or `…/secure/Dashboard.jspa`. A path of Jira's own
/// (`https://example.com/jira`) stays.
pub fn jira_start(u: &str) -> String {
    static PAGE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?x) /(?: (?:browse|secure|rest|plugins/servlet|servicedesk) (?:[/?\#]|$)
                      | projects/[A-Z][A-Z0-9_]+ (?:[/?\#]|$)
                      | issues/?\?
                      | login\.jsp )",
        )
        .unwrap()
    });
    let u = with_scheme(u);
    let Some(host) = u.find("://").map(|i| i + 3) else {
        return u;
    };
    let path = u[host..].find(['/', '?', '#']).map(|i| i + host);
    let Some(path) = path else { return u };
    // Jira Cloud has no path of its own
    let end = if u[host..path].ends_with(".atlassian.net") {
        path
    } else {
        let page = PAGE.find(&u[path..]).map(|m| path + m.start());
        let query = u[path..].find(['?', '#']).map(|i| path + i);
        page.or(query).unwrap_or(u.len())
    };
    u[..end].trim_end_matches('/').to_string()
}

impl SettingsPatch {
    /// Drop empty secrets (= "keep current") and apply `clear`.
    fn normalise(mut self) -> Self {
        if self.jira_api_token.as_deref() == Some("") {
            self.jira_api_token = None;
        }
        if self.ai_api_key.as_deref() == Some("") {
            self.ai_api_key = None;
        }
        if self.emb_api_key.as_deref() == Some("") {
            self.emb_api_key = None;
        }
        if self.xray_client_secret.as_deref() == Some("") {
            self.xray_client_secret = None;
        }
        if self.confluence_api_token.as_deref() == Some("") {
            self.confluence_api_token = None;
        }
        for c in std::mem::take(&mut self.clear) {
            match c.as_str() {
                "jira_api_token" => self.jira_api_token = Some(String::new()),
                "ai_api_key" => self.ai_api_key = Some(String::new()),
                "emb_api_key" => self.emb_api_key = Some(String::new()),
                "xray_client_secret" => self.xray_client_secret = Some(String::new()),
                "confluence_api_token" => self.confluence_api_token = Some(String::new()),
                _ => {}
            }
        }
        self
    }

    /// The secret field called `key` (one of [`crate::secrets::SECRET_KEYS`]).
    pub fn secret_mut(&mut self, key: &str) -> Option<&mut Option<String>> {
        match key {
            "jira_api_token" => Some(&mut self.jira_api_token),
            "ai_api_key" => Some(&mut self.ai_api_key),
            "emb_api_key" => Some(&mut self.emb_api_key),
            "xray_client_secret" => Some(&mut self.xray_client_secret),
            "confluence_api_token" => Some(&mut self.confluence_api_token),
            _ => None,
        }
    }

    /// Merge `newer` on top of `self` (field by field).
    pub fn merge(self, newer: SettingsPatch) -> SettingsPatch {
        let mut newer = newer.normalise();
        // the day of the token before it says nothing about a new one
        let new_token = newer
            .jira_api_token
            .as_deref()
            .is_some_and(|t| !t.is_empty());
        if new_token && newer.jira_token_expires == self.jira_token_expires {
            newer.jira_token_expires = Some(String::new());
        }
        let mut a = serde_json::to_value(self).unwrap_or_default();
        if let (Some(a), Value::Object(b)) = (
            a.as_object_mut(),
            serde_json::to_value(newer).unwrap_or_default(),
        ) {
            for (k, v) in b {
                if !v.is_null() {
                    a.insert(k, v);
                }
            }
        }
        serde_json::from_value(a).unwrap_or_default()
    }

    /// Apply to `s`, validating every value.
    pub fn apply(&self, s: &mut Settings) -> Result<()> {
        let p = self.clone().normalise();
        macro_rules! set {
            ($($f:ident),*) => { $( if let Some(v) = &p.$f { s.$f = v.clone(); } )* };
        }
        set!(
            demo_mode,
            jira_email,
            jira_api_token,
            requirement_types,
            test_issue_type,
            test_link_type,
            acceptance_criteria_field,
            extra_jql,
            story_comments,
            test_labels,
            ncr_types,
            use_ncrs,
            ncr_fields,
            critical_severities,
            ncr_verification_fields,
            style_guide,
            style_example_tests,
            test_set_type,
            test_plan_types,
            test_execution_types,
            severity_field,
            severity_values,
            output_language,
            ai_api_key,
            ai_auth_header,
            ai_auth_prefix,
            ai_extra_headers,
            ai_model,
            ai_extra_body,
            ai_anthropic_fallbacks,
            ai_prompt_cache,
            ai_session_header,
            redact_pii,
            auto_publish,
            dry_run,
            auto_update,
            emb_api_key,
            xray_client_secret,
            confluence_api_token
        );
        if let Some(u) = &p.confluence_base_url {
            let u = with_scheme(u);
            if !url_ok(&u) {
                bail!("Confluence address must start with http:// or https://");
            }
            s.confluence_base_url = u;
        }
        if let Some(v) = &p.xray_client_id {
            s.xray_client_id = v.trim().to_string();
        }
        if let Some(u) = &p.xray_cloud_url {
            let u = with_scheme(u);
            let u = u.as_str();
            if !url_ok(u) {
                bail!("Xray Cloud address must start with http:// or https://");
            }
            s.xray_cloud_url = if u.is_empty() {
                "https://xray.cloud.getxray.app".into()
            } else {
                u.trim_end_matches('/').to_string()
            };
        }
        if let Some(c) = &p.update_channel {
            let c = c.trim().to_lowercase();
            if !crate::updates::CHANNELS.contains(&c.as_str()) {
                bail!("Update channel must be 'stable' or 'dev'");
            }
            s.update_channel = c;
        }
        if let Some(u) = &p.jira_base_url {
            let u = jira_start(u);
            if !url_ok(&u) {
                bail!("Jira address must start with http:// or https://");
            }
            s.jira_base_url = u;
        }
        if let Some(u) = &p.ai_base_url {
            let u = with_scheme(u);
            if !url_ok(&u) {
                bail!("AI server address must start with http:// or https://");
            }
            s.ai_base_url = u;
        }
        if let Some(d) = &p.jira_deployment {
            s.jira_deployment = match d.as_str() {
                "cloud" => JiraDeployment::Cloud,
                "server" => JiraDeployment::Server,
                _ => bail!("Jira deployment must be 'cloud' or 'server'"),
            };
        }
        if let Some(st) = &p.ai_api_style {
            s.ai_api_style = match st.as_str() {
                "openai" => ApiStyle::OpenAi,
                "anthropic" => ApiStyle::Anthropic,
                _ => bail!("AI API style must be 'openai' or 'anthropic'"),
            };
        }
        if let Some(m) = &p.test_set_mode {
            let m = m.trim().to_lowercase();
            if !["auto", "xray", "links"].contains(&m.as_str()) {
                bail!("Test set members must be 'auto', 'xray' or 'links'");
            }
            s.test_set_mode = m;
        }
        if let Some(m) = &p.test_steps_mode {
            let m = m.trim().to_lowercase();
            if !["auto", "xray", "zephyr", "description"].contains(&m.as_str()) {
                bail!("Test steps must be 'auto', 'xray', 'zephyr' or 'description'");
            }
            s.test_steps_mode = m;
        }
        if let Some(m) = &p.test_preconditions {
            let m = m.trim().to_lowercase();
            if !["auto", "field", "xray", "description"].contains(&m.as_str()) {
                bail!("Preconditions must be 'auto', 'field', 'xray' or 'description'");
            }
            s.test_preconditions = m;
        }
        if let Some(f) = &p.test_precondition_field {
            s.test_precondition_field = f.trim().to_string();
        }
        if let Some(m) = &p.test_format {
            let m = m.trim().to_lowercase();
            if !["steps", "gherkin"].contains(&m.as_str()) {
                bail!("Test format must be 'steps' or 'gherkin'");
            }
            s.test_format = m;
        }
        if let Some(d) = p.lead_release_days {
            if !(7..=365).contains(&d) {
                bail!("Releases ahead must be between 7 and 365 days");
            }
            s.lead_release_days = d;
        }
        if let Some(v) = &p.test_fix_version {
            s.test_fix_version = v.trim().to_string();
        }
        if let Some(m) = &p.ai_json_mode {
            s.ai_json_mode = JsonMode::parse(m);
        }
        if let Some(m) = p.ai_max_tokens {
            s.ai_max_tokens = (m > 0).then_some(m);
        }
        if let Some(t) = p.ai_timeout_s {
            if !(5..=7200).contains(&t) {
                bail!("AI timeout must be between 5 and 7200 seconds");
            }
            s.ai_timeout_s = t;
        }
        if let Some(b) = p.ai_batch_size {
            if !(1..=50).contains(&b) {
                bail!("Stories per AI request must be between 1 and 50");
            }
            s.ai_batch_size = b;
        }
        if let Some(c) = p.ai_concurrency {
            if !(1..=16).contains(&c) {
                bail!("Parallel AI requests must be between 1 and 16");
            }
            s.ai_concurrency = c;
        }
        let known = |work: &str| {
            if !crate::ai_work::Work::ALL.iter().any(|w| w.name() == work) {
                bail!("Unknown kind of work: {work}");
            }
            Ok(())
        };
        for (work, model) in p.ai_models.iter().flatten() {
            known(work)?;
            match model.trim() {
                "" => s.ai_models.remove(work),
                m => s.ai_models.insert(work.clone(), m.into()),
            };
        }
        if let Some(m) = &p.ai_backup_model {
            s.ai_backup_model = m.trim().to_string();
        }
        if let Some(all) = &p.ai_thinking {
            for (work, level) in all {
                known(work)?;
                match crate::ai_work::level(level) {
                    Some(l) => drop(s.ai_thinking.insert(work.clone(), l.into())),
                    None if level.trim().is_empty() => drop(s.ai_thinking.remove(work)),
                    None => bail!("The thinking level is low, medium or high, not \"{level}\""),
                }
            }
        }
        if let Some(m) = &p.ai_light_model {
            s.ai_light_model = m.trim().to_string();
        }
        if let Some(n) = p.ai_light_story_tokens {
            s.ai_light_story_tokens = n;
        }
        if let Some(h) = p.auto_analyze_hours {
            if h > 24 * 90 {
                bail!("Automatic analysis interval must be at most 2160 hours (90 days)");
            }
            s.auto_analyze_hours = h;
        }
        if let Some(m) = p.ncr_watch_minutes {
            if m != 0 && !(5..=1440).contains(&m) {
                bail!("Looking for new critical NCRs: 5 to 1440 minutes, or 0 = off");
            }
            s.ncr_watch_minutes = m;
        }
        if let Some(v) = p.jira_token_expires.as_deref().map(str::trim) {
            if !v.is_empty() && crate::dates::day(v).is_none() {
                bail!("The day the access token expires must be a date, e.g. 2027-01-31");
            }
            s.jira_token_expires = v.chars().take(10).collect();
        }
        if let Some(v) = &p.auto_analyze_from {
            crate::schedule::parse_time(v)
                .map_err(|e| anyhow::anyhow!("Automatic analysis from: {e}"))?;
            s.auto_analyze_from = v.trim().to_string();
        }
        if let Some(v) = &p.auto_analyze_to {
            crate::schedule::parse_time(v)
                .map_err(|e| anyhow::anyhow!("Automatic analysis until: {e}"))?;
            s.auto_analyze_to = v.trim().to_string();
        }
        if let Some(v) = &p.portfolio_refresh {
            if !["off", "read", "compare"].contains(&v.as_str()) {
                bail!("The nightly update of the Portfolio must be off, read or compare");
            }
            s.portfolio_refresh = v.clone();
        }
        if s.auto_analyze_from.is_empty() != s.auto_analyze_to.is_empty() {
            bail!("Set both times of the automatic analysis window (e.g. 22:00 and 06:00), or neither");
        }
        if let Some(c) = p.ai_context_tokens {
            if c != 0 && c < 2048 {
                bail!("Context window must be 0 (unknown) or at least 2048 tokens");
            }
            s.ai_context_tokens = c;
        }
        if let Some(b) = p.ai_token_budget {
            s.ai_token_budget = b;
        }
        if let Some(r) = p.ai_requests_per_minute {
            s.ai_requests_per_minute = r;
        }
        if let Some(t) = p.ai_tokens_per_minute {
            if t != 0 && t < 1000 {
                bail!("Tokens per minute must be 0 (no limit) or at least 1000");
            }
            s.ai_tokens_per_minute = t;
        }
        if let Some(m) = p.ai_busy_wait_minutes {
            if m > 1440 {
                bail!("Keep retrying for at most 1440 minutes (a day)");
            }
            s.ai_busy_wait_minutes = m;
        }
        if let Some(n) = p.max_publish_per_run {
            if !(1..=500).contains(&n) {
                bail!("Max issues per publish must be between 1 and 500");
            }
            s.max_publish_per_run = n;
        }
        if let Some(k) = &p.mask_kinds {
            let known = |k: &&String| crate::privacy::MASK_KINDS.contains(&k.as_str());
            if let Some(k) = k.iter().find(|k| !known(k)) {
                bail!("Unknown kind of data to mask: {k}");
            }
            s.mask_kinds = k.clone();
        }
        if let Some(r) = &p.link_rules {
            s.link_rules = crate::linkrules::clean(r)?;
        }
        if let Some(r) = &p.reading {
            s.reading = r.clean()?;
        }
        if let Some(w) = &p.mask_words {
            let mut words: Vec<crate::privacy::MaskWord> = vec![];
            for w in w.iter().filter(|w| !w.text.trim().is_empty()) {
                let w = crate::privacy::MaskWord {
                    text: w.text.trim().to_string(),
                    kind: w.kind.trim().to_lowercase(),
                };
                if let Some(why) = w.wrong() {
                    bail!("\"{}\" in the list of words to mask {why}", w.text);
                }
                if !words.contains(&w) {
                    words.push(w);
                }
            }
            if words.len() > crate::privacy::MAX_WORDS {
                bail!("At most {} words can be masked", crate::privacy::MAX_WORDS);
            }
            s.mask_words = words;
        }
        if let Some(m) = &p.standards_sending {
            if crate::standards::Sending::parse(m).is_none() {
                bail!("What may be sent of standards must be 'all', 'chapters' or 'none'");
            }
            s.standards_sending = m.clone();
        }
        if let Some(m) = &p.ai_pictures {
            let m = m.trim().to_lowercase();
            if !["auto", "yes", "no"].contains(&m.as_str()) {
                bail!("Whether the model reads images must be 'auto', 'yes' or 'no'");
            }
            s.ai_pictures = m;
        }
        if let Some(m) = &p.ai_picture_model {
            s.ai_picture_model = m.trim().to_string();
        }
        if let Some(m) = &p.emb_model {
            s.emb_model = m.trim().to_string();
        }
        if let Some(u) = &p.emb_base_url {
            let u = with_scheme(u);
            if !url_ok(&u) {
                bail!("Embedding server address must start with http:// or https://");
            }
            s.emb_base_url = u;
        }
        for (v, target, name) in [
            (
                p.emb_match_threshold,
                &mut s.emb_match_threshold,
                "Match threshold",
            ),
            (
                p.emb_dup_threshold,
                &mut s.emb_dup_threshold,
                "Duplicate threshold",
            ),
        ] {
            if let Some(v) = v {
                if !(0.0..=1.0).contains(&v) {
                    bail!("{name} must be between 0 and 1");
                }
                *target = v;
            }
        }
        if let Some(w) = p.coverage_weak_below {
            s.coverage_weak_below = w.min(100);
        }
        if let Some(g) = p.coverage_good_from {
            s.coverage_good_from = g.min(100);
        }
        if s.coverage_weak_below > s.coverage_good_from {
            bail!("'Not covered well' limit must not be above the 'Well covered' limit");
        }
        if s.requirement_types.is_empty() {
            bail!("At least one story issue type is needed");
        }
        Ok(())
    }
}

/// The saved settings this version can use, and the names of those it cannot: a setting of
/// another version or an invalid value costs that one setting, not the Jira and AI connection.
pub fn usable(saved: Value, base: &Settings) -> (SettingsPatch, Vec<String>) {
    let Value::Object(all) = saved else {
        return (SettingsPatch::default(), vec!["all saved settings".into()]);
    };
    let read = |m: &Map<String, Value>| {
        serde_json::from_value::<SettingsPatch>(Value::Object(m.clone())).ok()
    };
    // when the environment itself is not valid, only what cannot be read is left out
    let strict = SettingsPatch::default().apply(&mut base.clone()).is_ok();
    let ok = |m: &Map<String, Value>| {
        read(m).is_some_and(|p| !strict || p.apply(&mut base.clone()).is_ok())
    };
    let all: Map<String, Value> = all.into_iter().filter(|(_, v)| !v.is_null()).collect();
    if ok(&all) {
        return (read(&all).unwrap_or_default(), vec![]);
    }
    let mut good = Map::new();
    let mut rest: Vec<(String, Value)> = all.into_iter().collect();
    rest.retain(|(k, v)| {
        good.insert(k.clone(), v.clone());
        let fits = ok(&good);
        if !fits {
            good.remove(k);
        }
        !fits
    });
    // settings that are valid only together, e.g. the two times of a window
    let mut i = 0;
    while i < rest.len() {
        let pair = (i + 1..rest.len()).find(|&j| {
            let mut both = good.clone();
            both.extend([rest[i].clone(), rest[j].clone()]);
            ok(&both)
        });
        match pair {
            Some(j) => {
                good.extend([rest.remove(j), rest.remove(i)]);
            }
            None => i += 1,
        }
    }
    (
        read(&good).unwrap_or_default(),
        rest.into_iter().map(|(k, _)| k).collect(),
    )
}

/// Settings as shown in the UI: everything except secret values.
pub fn public_view(s: &Settings) -> Value {
    let mut v = json!({
        "demo_mode": s.demo_mode,
        "jira_base_url": s.jira_base_url,
        "jira_deployment": if s.jira_deployment == JiraDeployment::Server { "server" } else { "cloud" },
        "jira_email": s.jira_email,
        "jira_api_token_set": !s.jira_api_token.is_empty(),
        "requirement_types": s.requirement_types,
        "test_issue_type": s.test_issue_type,
        "test_link_type": s.test_link_type,
        "acceptance_criteria_field": s.acceptance_criteria_field,
        "extra_jql": s.extra_jql,
        "test_labels": s.test_labels,
        "ai_api_style": if s.ai_api_style == ApiStyle::Anthropic { "anthropic" } else { "openai" },
        "ai_base_url": s.ai_base_url,
        "ai_api_key_set": !s.ai_api_key.is_empty(),
        "ai_auth_header": s.ai_auth_header,
        "ai_auth_prefix": s.ai_auth_prefix,
        "ai_extra_headers": s.ai_extra_headers,
        "ai_model": s.ai_model,
        "ai_json_mode": match s.ai_json_mode { JsonMode::Schema => "json_schema", JsonMode::Object => "json_object", JsonMode::Off => "off" },
        "ai_max_tokens": s.ai_max_tokens.unwrap_or(0),
        "ai_extra_body": s.ai_extra_body,
        "ai_anthropic_fallbacks": s.ai_anthropic_fallbacks,
        "ai_prompt_cache": s.ai_prompt_cache,
        "ai_session_header": s.ai_session_header,
        "ai_timeout_s": s.ai_timeout_s,
        "ai_batch_size": s.ai_batch_size,
        "ai_concurrency": s.ai_concurrency,
        "redact_pii": s.redact_pii,
        "emb_model": s.emb_model,
        "emb_base_url": s.emb_base_url,
        "emb_api_key_set": !s.emb_api_key.is_empty(),
        "emb_match_threshold": s.emb_match_threshold,
        "emb_dup_threshold": s.emb_dup_threshold,
        "coverage_weak_below": s.coverage_weak_below,
        "coverage_good_from": s.coverage_good_from,
        "auto_publish": s.auto_publish,
        "dry_run": s.dry_run,
        "max_publish_per_run": s.max_publish_per_run,
        "jira_configured": jira_configured(s),
        "ai_configured": ai_configured(s),
    });
    // (the json! macro has a size limit)
    v["ai_light_model"] = json!(s.ai_light_model);
    v["ai_models"] = json!(s.ai_models);
    v["ai_backup_model"] = json!(s.ai_backup_model);
    v["ai_thinking"] = json!(s.ai_thinking);
    v["ai_pictures"] = json!(s.ai_pictures);
    v["ai_picture_model"] = json!(s.ai_picture_model);
    v["mask_kinds"] = json!(s.mask_kinds);
    v["link_rules"] = json!(s.link_rules);
    v["reading"] = json!(s.reading);
    v["mask_words"] = json!(s.mask_words);
    v["standards_sending"] = json!(s.standards_sending);
    v["ai_light_story_tokens"] = json!(s.ai_light_story_tokens);
    v["auto_analyze_hours"] = json!(s.auto_analyze_hours);
    v["notify_jobs"] = json!(s.notify_jobs);
    v["story_comments"] = json!(s.story_comments);
    v["jira_token_expires"] = json!(s.jira_token_expires);
    v["ncr_watch_minutes"] = json!(s.ncr_watch_minutes);
    v["critical_severities"] = json!(s.critical_severities);
    v["ncr_types"] = json!(s.ncr_types);
    v["use_ncrs"] = json!(s.use_ncrs);
    v["ncr_fields"] = json!(s.ncr_fields);
    v["ncr_verification_fields"] = json!(s.ncr_verification_fields);
    v["style_guide"] = json!(s.style_guide);
    v["test_set_type"] = json!(s.test_set_type);
    v["test_set_mode"] = json!(s.test_set_mode);
    v["test_steps_mode"] = json!(s.test_steps_mode);
    v["test_preconditions"] = json!(s.test_preconditions);
    v["test_precondition_field"] = json!(s.test_precondition_field);
    v["test_format"] = json!(s.test_format);
    v["confluence_base_url"] = json!(s.confluence_base_url);
    v["confluence_api_token_set"] = json!(!s.confluence_api_token.is_empty());
    v["xray_client_id"] = json!(s.xray_client_id);
    v["xray_client_secret_set"] = json!(!s.xray_client_secret.is_empty());
    v["xray_cloud_url"] = json!(s.xray_cloud_url);
    v["test_fix_version"] = json!(s.test_fix_version);
    v["update_channel"] = json!(s.update_channel);
    v["test_plan_types"] = json!(s.test_plan_types);
    v["test_execution_types"] = json!(s.test_execution_types);
    v["lead_release_days"] = json!(s.lead_release_days);
    v["auto_update"] = json!(s.auto_update);
    v["style_example_tests"] = json!(s.style_example_tests);
    v["severity_field"] = json!(s.severity_field);
    v["severity_values"] = json!(s.severity_values);
    v["output_language"] = json!(s.output_language);
    v["auto_analyze_from"] = json!(s.auto_analyze_from);
    v["auto_analyze_to"] = json!(s.auto_analyze_to);
    v["portfolio_refresh"] = json!(s.portfolio_refresh);
    v["ai_context_tokens"] = json!(s.ai_context_tokens);
    v["ai_token_budget"] = json!(s.ai_token_budget);
    v["ai_requests_per_minute"] = json!(s.ai_requests_per_minute);
    v["ai_tokens_per_minute"] = json!(s.ai_tokens_per_minute);
    v["ai_busy_wait_minutes"] = json!(s.ai_busy_wait_minutes);
    v
}

pub fn jira_configured(s: &Settings) -> bool {
    s.demo_mode || (!s.jira_base_url.is_empty() && !s.jira_api_token.is_empty())
}

pub fn ai_configured(s: &Settings) -> bool {
    s.demo_mode || !s.ai_base_url.is_empty()
}

/// Stand-in used until Jira / the AI server are configured: every call explains what to do.
struct NotConfigured(&'static str);

#[async_trait]
impl JiraApi for NotConfigured {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        bail!("{}", self.0)
    }
    async fn search(&self, _: &str, _: usize) -> Result<Vec<Issue>> {
        bail!("{}", self.0)
    }
    async fn create_issue(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &[String],
        _: Option<&str>,
    ) -> Result<String> {
        bail!("{}", self.0)
    }
    async fn link(&self, _: &str, _: &str, _: &str) -> Result<()> {
        bail!("{}", self.0)
    }
}

#[async_trait]
impl Ai for NotConfigured {
    async fn complete(&self, _: &str, _: &str, _: Option<&Value>) -> Result<String> {
        bail!("{}", self.0)
    }
}

/// Build the Jira and AI clients for `s` (demo fakes, real clients, or "not configured").
/// Everything for the AI passes through [`crate::privacy`]; `sent` writes it down.
pub fn build_backends(
    s: &Settings,
    demo_jira: &Arc<DemoJira>,
    sent: &Arc<SentLog>,
) -> Result<(Arc<dyn JiraApi>, Arc<dyn Ai>)> {
    // Every backend is counted and rate-limited the same way.
    let metered = |ai: Arc<dyn Ai>| -> Arc<dyn Ai> {
        let metered = Arc::new(
            Metered::new(
                ai,
                Arc::new(Meter::with_log(sent.usage.clone())),
                s.ai_requests_per_minute,
                s.ai_tokens_per_minute,
            )
            .with_busy_wait(std::time::Duration::from_secs(
                u64::from(s.ai_busy_wait_minutes) * 60,
            )),
        );
        Arc::new(Private::new(metered, s, sent.clone()))
    };
    if s.demo_mode {
        // kept like real Jira's answers, so the demo behaves the same
        return Ok((
            crate::jira_cache::Cached::with_rules(demo_jira.clone(), s),
            metered(Arc::new(DemoAi)),
        ));
    }
    let jira: Arc<dyn JiraApi> = if jira_configured(s) {
        crate::jira_cache::Cached::with_rules(Arc::new(JiraClient::new(s)?), s)
    } else {
        Arc::new(NotConfigured(
            "Jira is not configured yet: open Settings and enter the Jira address and API token",
        ))
    };
    let ai: Arc<dyn Ai> = if ai_configured(s) {
        metered(Arc::new(Gateway::new(s)?.with_memory(&sent.servers)))
    } else {
        Arc::new(NotConfigured(
            "The AI server is not configured yet: open Settings and enter its address",
        ))
    };
    Ok((jira, ai))
}

#[cfg(test)]
mod tests {
    use super::with_scheme;

    #[test]
    fn addresses_get_a_scheme() {
        assert_eq!(with_scheme("jira.example.com"), "https://jira.example.com");
        assert_eq!(
            with_scheme(" jira.example.com/jira/ "),
            "https://jira.example.com/jira"
        );
        assert_eq!(
            with_scheme("http://jira.local:8080/"),
            "http://jira.local:8080"
        );
        assert_eq!(
            with_scheme("localhost:11434/v1"),
            "http://localhost:11434/v1"
        );
        assert_eq!(with_scheme("127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(with_scheme(""), "");
    }
}
