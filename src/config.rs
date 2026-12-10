//! Settings read from environment variables (and an optional `.env` file).
use std::collections::HashMap;
use std::env;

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
    pub acceptance_criteria_field: String,
    pub extra_jql: String,
    pub test_labels: Vec<String>,

    pub ai_api_style: ApiStyle,
    pub ai_base_url: String,
    pub ai_api_key: String,
    pub ai_auth_header: String,
    pub ai_auth_prefix: String,
    pub ai_extra_headers: HashMap<String, String>,
    pub ai_model: String,
    pub ai_json_mode: bool,
    pub ai_anthropic_fallbacks: bool,
    pub ai_timeout_s: u64,
    pub ai_batch_size: usize,
    pub redact_pii: bool,

    pub auto_publish: bool,
    pub dry_run: bool,
    pub max_publish_per_run: usize,
    pub db_path: String,
}

impl Settings {
    pub fn from_env() -> anyhow::Result<Self> {
        let _ = dotenvy::dotenv();
        let style = s("AI_API_STYLE", "openai").to_lowercase();
        let headers_json = s("AI_EXTRA_HEADERS", "{}");
        Ok(Self {
            demo_mode: b("DEMO_MODE", false),
            bind: s("BIND", "127.0.0.1:8000"),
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
            acceptance_criteria_field: s("JIRA_AC_FIELD", ""),
            extra_jql: s("JIRA_EXTRA_JQL", "statusCategory != Done"),
            test_labels: list("JIRA_TEST_LABELS", "ai-generated"),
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
            ai_json_mode: b("AI_JSON_MODE", true),
            ai_anthropic_fallbacks: b("AI_ANTHROPIC_FALLBACKS", true),
            ai_timeout_s: n("AI_TIMEOUT_S", 600),
            ai_batch_size: n("AI_BATCH_SIZE", 8usize).max(1),
            redact_pii: b("REDACT_PII", true),
            auto_publish: b("AUTO_PUBLISH", false),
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
