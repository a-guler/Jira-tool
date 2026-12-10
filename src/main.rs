use std::sync::Arc;

use anyhow::Result;
use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let s = Settings::from_env()?;
    if s.demo_mode {
        tracing::warn!("DEMO_MODE: using a fake Jira project and a fake AI");
    }
    let store = Arc::new(Store::open(&s.db_path)?);
    let bind = s.bind.clone();
    let admin_token = std::env::var("ADMIN_TOKEN").ok().filter(|t| !t.is_empty());
    let app = router(Arc::new(App::new(s, store, admin_token)?));
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("Jira Test Assistant on http://{bind}");
    axum::serve(listener, app).await?;
    Ok(())
}
