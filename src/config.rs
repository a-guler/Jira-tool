//! Settings read from environment variables (and an optional `.env` file).
use std::collections::HashMap;
use std::env;

use crate::ai::Tier;
use crate::ai_work::Work;

fn s(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_string())
}
fn b(name: &str, default: bool) -> bool {
    env::var(name)
        .map(|v| {
            matches!(
                v.trim().to_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(default)
}
fn n<T: std::str::FromStr>(name: &str, default: T) -> T {
    env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}
fn list(name: &str, default: &str) -> Vec<String> {
    s(name, default)
        .split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JiraDeployment {
    Cloud,
    Server,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiStyle {
    /// `POST {base}/chat/completions` (LiteLLM, Azure APIM, Portkey, Kong, most in-house gateways)
    OpenAi,
    /// `POST {base}/v1/messages` (Anthropic Messages API, directly or through a gateway)
    Anthropic,
}

/// How the OpenAI-style adapter asks for JSON (`response_format`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum JsonMode {
    /// `{"type":"json_schema", ...}`: the server constrains output to our schema
    /// (Ollama, LM Studio, vLLM, llama.cpp, OpenAI). Best for small local models.
    Schema,
    /// `{"type":"json_object"}`: any valid JSON object.
    Object,
    /// No `response_format`; rely on the prompt.
    Off,
}

impl JsonMode {
    pub fn parse(v: &str) -> Self {
        match v.trim().to_lowercase().as_str() {
            "json_object" | "object" | "true" | "1" | "yes" | "on" => JsonMode::Object,
            "off" | "none" | "false" | "0" | "no" => JsonMode::Off,
            _ => JsonMode::Schema,
        }
    }

    /// The next, less strict mode to try when a server rejects this one.
    pub fn weaker(self) -> Option<Self> {
        match self {
            JsonMode::Schema => Some(JsonMode::Object),
            JsonMode::Object => Some(JsonMode::Off),
            JsonMode::Off => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub demo_mode: bool,
    pub bind: String,

    pub jira_base_url: String,
    pub jira_deployment: JiraDeployment,
    pub jira_email: String,
    pub jira_api_token: String,
    pub requirement_types: Vec<String>,
    pub test_issue_type: String,
    pub test_link_type: String,
    /// Which issue types are linked how; empty = every link counts
    pub link_rules: Vec<crate::linkrules::LinkRule>,
    /// How statuses and versions are read; empty = as Jira says
    pub reading: crate::reading::Reading,
    pub acceptance_criteria_field: String,
    pub extra_jql: String,
    /// The comments on a story count in the analysis.
    pub story_comments: bool,
    /// The day the access token ends, for a Jira that does not say it (YYYY-MM-DD).
    pub jira_token_expires: String,
    pub test_labels: Vec<String>,
    /// Issue types reviewed as NCRs (non-conformance reports) in the field review.
    pub ncr_types: Vec<String>,
    /// Use NCRs as knowledge: project brief, related NCRs per story, NCR insights.
    pub use_ncrs: bool,
    /// Extra NCR fields to read (names or ids), e.g. Root cause, Corrective action.
    pub ncr_fields: Vec<String>,
    /// NCR fields that record the verification of a fix (e.g. Verified by, Verification date);
    /// a resolved NCR with any of them empty is flagged.
    pub ncr_verification_fields: Vec<String>,
    /// Issue type of test sets (Xray: "Test Set").
    pub test_set_type: String,
    /// How test set members are kept: auto | xray (Server/DC REST API) | links (issue links).
    pub test_set_mode: String,
    /// Xray Cloud API key (client id and secret, from Xray's global settings → API Keys).
    /// With them, Jira Cloud gets Xray's test steps, test set members, run results and adding
    /// tests to a test execution.
    /// Confluence, to read specifications from; empty = none (on Cloud: next to Jira).
    pub confluence_base_url: String,
    /// A personal access token, or an API token on Cloud (empty there = Jira's).
    pub confluence_api_token: String,
    pub xray_client_id: String,
    pub xray_client_secret: String,
    /// Xray Cloud address (another region e.g. https://eu.xray.cloud.getxray.app).
    pub xray_cloud_url: String,
    /// Issue types of test plans (lead view); a type named like a test plan is also found.
    pub test_plan_types: Vec<String>,
    /// Issue types of test executions / runs / cycles (lead view).
    pub test_execution_types: Vec<String>,
    /// Lead view: releases due within this many days are shown.
    pub lead_release_days: u32,
    /// Where the steps of new tests go: auto | xray | zephyr | description.
    pub test_steps_mode: String,
    /// Where the preconditions of new tests go: auto (a precondition field, else Xray
    /// Pre-Conditions, else the description) | field | xray | description.
    pub test_preconditions: String,
    /// The text field for preconditions (name or id); empty: one named like "Pre-Condition".
    pub test_precondition_field: String,
    /// How new tests are written: "steps" (action / expected result) or "gherkin" (Given / When /
    /// Then; Xray Cucumber tests where the fields exist).
    pub test_format: String,
    /// Fix version of new tests: "story-next" (the story's fix versions, the next unreleased one
    /// instead of released ones), "story" (the story's, as they are), "" (none) or a version name.
    pub test_fix_version: String,
    /// House style for test drafts: free-text rules the AI follows.
    pub style_guide: String,
    /// House style: keys of good existing tests the AI copies the style of (at most 3 are used).
    pub style_example_tests: Vec<String>,
    /// Custom field that holds severity (id like customfield_10070, or its name); empty = none.
    pub severity_field: String,
    /// Allowed severity values (empty = the values seen in the project).
    pub severity_values: Vec<String>,
    /// Language for everything the AI writes (test drafts, reasons); empty = English.
    pub output_language: String,

    pub ai_api_style: ApiStyle,
    pub ai_base_url: String,
    pub ai_api_key: String,
    pub ai_auth_header: String,
    pub ai_auth_prefix: String,
    pub ai_extra_headers: HashMap<String, String>,
    pub ai_model: String,
    pub ai_json_mode: JsonMode,
    /// Optional cap on answer length (`max_tokens`); unset = server default.
    pub ai_max_tokens: Option<u32>,
    /// Extra fields merged into every OpenAI-style request body, e.g. {"temperature":0.2}.
    pub ai_extra_body: serde_json::Map<String, serde_json::Value>,
    /// The model for a kind of work ([`crate::ai_work`]) that has one of its own
    pub ai_models: std::collections::BTreeMap<String, String>,
    /// Answers while another model is not available; empty: none does
    pub ai_backup_model: String,
    /// "low", "medium" or "high" for a kind of work ([`crate::ai_work`]); without: the usual one
    pub ai_thinking: std::collections::BTreeMap<String, String>,
    pub ai_anthropic_fallbacks: bool,
    /// Ask the server to cache the shared start of prompts: `prompt_cache_key` (OpenAI style),
    /// `cache_control` (Anthropic style).
    pub ai_prompt_cache: bool,
    /// Optional header carrying the same key, so a gateway sends requests with the same prompt
    /// start to the same server (sticky sessions), e.g. `x-session-id`. Empty = none.
    pub ai_session_header: String,
    pub ai_timeout_s: u64,
    pub ai_batch_size: usize,
    /// AI requests sent at the same time during analysis.
    pub ai_concurrency: usize,
    /// Re-analyse pinned projects when their last analysis is older than this; 0 = off.
    pub auto_analyze_hours: u32,
    /// Automatic analysis only between these local times ("22:00" / "06:00"); empty = any time.
    pub auto_analyze_from: String,
    pub auto_analyze_to: String,
    /// What is done with the Portfolio every night: "off", "read" (Jira only) or "compare" (also
    /// what is new or changed, with the AI).
    pub portfolio_refresh: String,
    /// Tell when an analysis or another long job ended.
    pub notify_jobs: bool,
    /// Jobs shorter than this end without a notice (seconds).
    pub notify_after_s: u64,
    /// Look for new critical NCRs of the pinned projects every N minutes; 0 = off.
    pub ncr_watch_minutes: u32,
    /// Severities that count as critical; empty = the most severe one.
    pub critical_severities: Vec<String>,
    /// Smaller, faster model on the same server for simple jobs; empty = off.
    pub ai_light_model: String,
    /// Stories whose prompt is under this many tokens go to the light model; 0 = none.
    pub ai_light_story_tokens: u64,
    /// Model context window in tokens; 0 = unknown.
    pub ai_context_tokens: u64,
    /// Most tokens one analysis may use; 0 = no limit.
    pub ai_token_budget: u64,
    pub ai_requests_per_minute: u32,
    pub ai_tokens_per_minute: u64,
    /// How long to keep retrying when the gateway is busy (429 / overloaded); 0 = don't.
    pub ai_busy_wait_minutes: u32,
    /// Hide what `mask_kinds` and `mask_words` name before anything is sent to the AI
    pub redact_pii: bool,
    /// Of [`crate::privacy::MASK_KINDS`]
    pub mask_kinds: Vec<String>,
    pub mask_words: Vec<crate::privacy::MaskWord>,
    /// What may be sent of a standard that is imported: "all", "chapters" (released ones) or
    /// "none". It can be changed for each standard.
    pub standards_sending: String,
    /// Whether the model reads pictures: "auto" (tried out), "yes" or "no"
    pub ai_pictures: String,
    /// Another model for requests with pictures; empty = the main model
    pub ai_picture_model: String,

    /// Embedding model (OpenAI-compatible /embeddings). Empty model = feature off.
    pub emb_model: String,
    /// Empty = use the chat model's server and key.
    pub emb_base_url: String,
    pub emb_api_key: String,
    /// Cosine similarity from which an unlinked test is suggested for a story.
    pub emb_match_threshold: f32,
    /// Cosine similarity from which a suggested test counts as a duplicate of an existing one.
    pub emb_dup_threshold: f32,

    /// Coverage score below this = "not covered well".
    pub coverage_weak_below: u8,
    /// Coverage score at or above this = "well covered" (between: "tests could be added").
    pub coverage_good_from: u8,

    pub auto_publish: bool,
    pub dry_run: bool,
    /// Desktop app updates: "stable" (released versions) or "dev" (also test builds).
    pub update_channel: String,
    /// Desktop app: download updates by itself and install them when the app closes.
    pub auto_update: bool,
    pub max_publish_per_run: usize,
    pub db_path: String,
}

impl Settings {
    /// The model for a question: the light one where it is asked for and set, otherwise the one of
    /// the kind of work.
    pub fn model_for(&self, tier: Tier, work: Work) -> &str {
        match tier {
            Tier::Backup => &self.ai_backup_model,
            Tier::Light if !self.ai_light_model.is_empty() => &self.ai_light_model,
            _ => self.ai_models.get(work.name()).unwrap_or(&self.ai_model),
        }
    }

    /// Every model that answers questions, with what it is there for: the main one first, each
    /// once.
    pub fn models_in_use(&self) -> Vec<(&'static str, String)> {
        let of = |w: Work| self.ai_models.get(w.name()).cloned().unwrap_or_default();
        let all = [
            ("Model", self.ai_model.clone()),
            ("Model for analysis", of(Work::Analysis)),
            ("Model for drafts", of(Work::Drafts)),
            ("Model for short checks", of(Work::Checks)),
            ("Light model", self.ai_light_model.clone()),
            ("Backup model", self.ai_backup_model.clone()),
        ];
        let mut out: Vec<(&'static str, String)> = vec![];
        for (what, model) in all {
            if (out.is_empty() || !model.is_empty()) && !out.iter().any(|o| o.1 == model) {
                out.push((what, model));
            }
        }
        out
    }

    /// The same server with one model for everything.
    pub fn only_model(&self, model: &str) -> Settings {
        Settings {
            ai_model: model.into(),
            ai_models: Default::default(),
            ai_light_model: String::new(),
            ai_backup_model: String::new(),
            ..self.clone()
        }
    }

    pub fn from_env() -> anyhow::Result<Self> {
        match dotenvy::dotenv() {
            Err(e) if !e.not_found() => {
                tracing::warn!("the .env file is read only up to a line that is not valid (a value with spaces needs quotes): {e}");
            }
            _ => {}
        }
        let style = s("AI_API_STYLE", "openai").to_lowercase();
        let headers_json = s("AI_EXTRA_HEADERS", "{}");
        Ok(Self {
            demo_mode: b("DEMO_MODE", false),
            bind: s("BIND", "127.0.0.1:8787"),
            jira_base_url: s("JIRA_BASE_URL", "").trim_end_matches('/').to_string(),
            jira_deployment: if s("JIRA_DEPLOYMENT", "cloud").eq_ignore_ascii_case("server") {
                JiraDeployment::Server
            } else {
                JiraDeployment::Cloud
            },
            jira_email: s("JIRA_EMAIL", ""),
            jira_api_token: s("JIRA_API_TOKEN", ""),
            requirement_types: list("JIRA_REQUIREMENT_TYPES", "Story,Bug"),
            test_issue_type: s("JIRA_TEST_ISSUE_TYPE", "Test"),
            test_link_type: s("JIRA_TEST_LINK_TYPE", "Relates"),
            link_rules: vec![],
            reading: Default::default(),
            acceptance_criteria_field: s("JIRA_AC_FIELD", ""),
            extra_jql: s("JIRA_EXTRA_JQL", "statusCategory != Done"),
            story_comments: b("JIRA_STORY_COMMENTS", true),
            jira_token_expires: s("JIRA_TOKEN_EXPIRES", ""),
            test_labels: list("JIRA_TEST_LABELS", "ai-generated"),
            ncr_types: list("JIRA_NCR_TYPES", "NCR"),
            use_ncrs: b("USE_NCRS", true),
            ncr_fields: list(
                "JIRA_NCR_FIELDS",
                "Root cause,Corrective action,Containment action",
            ),
            ncr_verification_fields: list("JIRA_NCR_VERIFICATION_FIELDS", ""),
            style_guide: s("TEST_STYLE_GUIDE", ""),
            test_set_type: s("JIRA_TEST_SET_TYPE", "Test Set"),
            test_set_mode: s("JIRA_TEST_SET_MODE", "auto"),
            confluence_base_url: s("CONFLUENCE_BASE_URL", "")
                .trim_end_matches('/')
                .to_string(),
            confluence_api_token: s("CONFLUENCE_API_TOKEN", ""),
            xray_client_id: s("XRAY_CLIENT_ID", ""),
            xray_client_secret: s("XRAY_CLIENT_SECRET", ""),
            xray_cloud_url: s("XRAY_CLOUD_URL", "https://xray.cloud.getxray.app"),
            test_steps_mode: s("JIRA_TEST_STEPS", "auto").to_lowercase(),
            test_preconditions: s("JIRA_TEST_PRECONDITIONS", "auto").to_lowercase(),
            test_precondition_field: s("JIRA_TEST_PRECONDITION_FIELD", ""),
            test_format: s("JIRA_TEST_FORMAT", "steps").to_lowercase(),
            test_plan_types: list("JIRA_TEST_PLAN_TYPES", "Test Plan"),
            test_execution_types: list("JIRA_TEST_EXECUTION_TYPES", "Test Execution"),
            lead_release_days: s("LEAD_RELEASE_DAYS", "60").parse().unwrap_or(60),
            test_fix_version: s("TEST_FIX_VERSION", "story-next"),
            style_example_tests: list("TEST_STYLE_EXAMPLES", ""),
            severity_field: s("JIRA_SEVERITY_FIELD", ""),
            severity_values: list("JIRA_SEVERITY_VALUES", ""),
            output_language: s("OUTPUT_LANGUAGE", ""),
            ai_api_style: if style == "anthropic" {
                ApiStyle::Anthropic
            } else {
                ApiStyle::OpenAi
            },
            ai_base_url: s("AI_BASE_URL", "").trim_end_matches('/').to_string(),
            ai_api_key: s("AI_API_KEY", ""),
            ai_auth_header: s("AI_AUTH_HEADER", "Authorization"),
            ai_auth_prefix: s("AI_AUTH_PREFIX", "Bearer "),
            ai_extra_headers: serde_json::from_str(if headers_json.trim().is_empty() {
                "{}"
            } else {
                &headers_json
            })
            .map_err(|e| {
                anyhow::anyhow!("AI_EXTRA_HEADERS must be a JSON object of strings: {e}")
            })?,
            ai_model: s("AI_MODEL", "claude-opus-5-5"),
            ai_json_mode: JsonMode::parse(&s("AI_JSON_MODE", "json_schema")),
            ai_max_tokens: env::var("AI_MAX_TOKENS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            ai_models: crate::ai_work::Work::ALL
                .iter()
                .map(|w| w.name())
                .filter_map(|n| {
                    let m = s(&format!("AI_MODEL_{}", n.to_uppercase()), "");
                    (!m.trim().is_empty()).then(|| (n.to_string(), m.trim().to_string()))
                })
                .collect(),
            ai_backup_model: s("AI_BACKUP_MODEL", "").trim().to_string(),
            ai_thinking: crate::ai_work::Work::ALL
                .iter()
                .map(|w| {
                    let set = s(&format!("AI_THINKING_{}", w.name().to_uppercase()), "");
                    (w.name().to_string(), set)
                })
                .filter_map(|(w, l)| Some((w, crate::ai_work::level(&l)?.to_string())))
                .collect(),
            ai_extra_body: {
                let raw = s("AI_EXTRA_BODY", "{}");
                serde_json::from_str(if raw.trim().is_empty() { "{}" } else { &raw })
                    .map_err(|e| anyhow::anyhow!("AI_EXTRA_BODY must be a JSON object: {e}"))?
            },
            ai_anthropic_fallbacks: b("AI_ANTHROPIC_FALLBACKS", true),
            ai_prompt_cache: b("AI_PROMPT_CACHE", true),
            ai_session_header: s("AI_SESSION_HEADER", ""),
            ai_timeout_s: n("AI_TIMEOUT_S", 600),
            ai_batch_size: n("AI_BATCH_SIZE", 8usize).max(1),
            ai_concurrency: n("AI_CONCURRENCY", 3usize).clamp(1, 16),
            auto_analyze_hours: n("AUTO_ANALYZE_HOURS", 0u32),
            auto_analyze_from: s("AUTO_ANALYZE_FROM", ""),
            auto_analyze_to: s("AUTO_ANALYZE_TO", ""),
            portfolio_refresh: s("PORTFOLIO_REFRESH", "read"),
            notify_jobs: b("NOTIFY_JOBS", true),
            notify_after_s: n("NOTIFY_AFTER_S", 20u64),
            ncr_watch_minutes: n("NCR_WATCH_MINUTES", 15u32),
            critical_severities: list("CRITICAL_SEVERITIES", ""),
            ai_light_model: s("AI_LIGHT_MODEL", ""),
            ai_light_story_tokens: n("AI_LIGHT_STORY_TOKENS", 0u64),
            ai_context_tokens: n("AI_CONTEXT_TOKENS", 0u64),
            ai_token_budget: n("AI_TOKEN_BUDGET", 0u64),
            ai_requests_per_minute: n("AI_REQUESTS_PER_MINUTE", 0u32),
            ai_tokens_per_minute: n("AI_TOKENS_PER_MINUTE", 0u64),
            ai_busy_wait_minutes: n("AI_BUSY_WAIT_MINUTES", 30u32),
            redact_pii: b("REDACT_PII", true),
            mask_kinds: list("MASK_KINDS", &crate::privacy::MASK_KINDS.join(",")),
            mask_words: crate::privacy::words_of(&s("MASK_WORDS", "")),
            standards_sending: match s("STANDARDS_SENDING", "all").to_lowercase().as_str() {
                m @ ("chapters" | "none") => m.to_string(),
                _ => "all".to_string(),
            },
            ai_pictures: match s("AI_PICTURES", "auto").to_lowercase().as_str() {
                m @ ("yes" | "no") => m.to_string(),
                _ => "auto".to_string(),
            },
            ai_picture_model: s("AI_PICTURE_MODEL", ""),
            emb_model: s("EMBEDDING_MODEL", ""),
            emb_base_url: s("EMBEDDING_BASE_URL", "")
                .trim_end_matches('/')
                .to_string(),
            emb_api_key: s("EMBEDDING_API_KEY", ""),
            emb_match_threshold: n("EMBEDDING_MATCH_THRESHOLD", 0.70f32).clamp(0.0, 1.0),
            emb_dup_threshold: n("EMBEDDING_DUPLICATE_THRESHOLD", 0.90f32).clamp(0.0, 1.0),
            coverage_weak_below: n("COVERAGE_WEAK_BELOW", 60u8).min(100),
            coverage_good_from: n("COVERAGE_GOOD_FROM", 85u8).min(100),
            auto_publish: b("AUTO_PUBLISH", false),
            update_channel: match s("UPDATE_CHANNEL", "stable").to_lowercase().as_str() {
                "dev" => "dev".to_string(),
                _ => "stable".to_string(),
            },
            auto_update: b("AUTO_UPDATE", true),
            dry_run: b("DRY_RUN", false),
            max_publish_per_run: n("MAX_PUBLISH_PER_RUN", 25),
            db_path: s("DB_PATH", "data/assistant.db"),
        })
    }

    /// Settings for demo mode and tests: no network, in-memory database.
    pub fn demo() -> Self {
        let mut s = Self::from_env().unwrap_or_else(|_| panic!("invalid env"));
        s.demo_mode = true;
        s.db_path = ":memory:".into();
        s.auto_publish = false;
        s.dry_run = false;
        s.ai_batch_size = 8;
        s.max_publish_per_run = 25;
        s
    }
}

#[cfg(test)]
mod env_example_tests {
    #[test]
    fn every_line_of_the_example_is_read() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/.env.example");
        let vars: Vec<(String, String)> = dotenvy::from_path_iter(path)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let of = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(of("JIRA_EXTRA_JQL"), Some("statusCategory != Done"));
        // a line after it
        assert_eq!(of("JIRA_TEST_LABELS"), Some("ai-generated"));
    }
}
