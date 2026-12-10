use std::sync::Arc;

use anyhow::Result;
use jira_test_assistant::ai::{Ai, Gateway};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{JiraApi, JiraClient};
use jira_test_assistant::server::router;
use jira_test_assistant::store::Store;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let mut s = Settings::from_env()?;
    let (jira, ai): (Arc<dyn JiraApi>, Arc<dyn Ai>) = if s.demo_mode {
        s.db_path = ":memory:".into();
        tracing::warn!("DEMO_MODE: using a fake Jira project and a fake AI");
        (Arc::new(DemoJira::default()), Arc::new(DemoAi))
    } else {
        anyhow::ensure!(
            !s.jira_base_url.is_empty(),
            "JIRA_BASE_URL is not set (or set DEMO_MODE=true)"
        );
        anyhow::ensure!(
            !s.ai_base_url.is_empty(),
            "AI_BASE_URL is not set (or set DEMO_MODE=true)"
        );
        (Arc::new(JiraClient::new(&s)?), Arc::new(Gateway::new(&s)?))
    };
    let store = Arc::new(Store::open(&s.db_path)?);
    let bind = s.bind.clone();
    let app = router(Arc::new(Analyzer { s, jira, ai, store }));
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("Jira Test Assistant on http://{bind}");
    axum::serve(listener, app).await?;
    Ok(())
}
