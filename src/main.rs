use anyhow::Result;
use jira_test_assistant::config::Settings;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let s = Settings::from_env()?;
    let listener = tokio::net::TcpListener::bind(&s.bind).await?;
    tracing::info!("Jira Test Assistant on http://{}", listener.local_addr()?);
    jira_test_assistant::serve(s, listener, None, None).await
}
