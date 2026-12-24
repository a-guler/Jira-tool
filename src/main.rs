use anyhow::Result;
use jira_test_assistant::config::Settings;

#[tokio::main]
async fn main() -> Result<()> {
    jira_test_assistant::diagnostics::log::start();
    let s = Settings::from_env()?;
    let listener = tokio::net::TcpListener::bind(&s.bind).await?;
    tracing::info!("Jira Test Assistant on http://{}", listener.local_addr()?);
    jira_test_assistant::serve(s, listener, None, None).await
}
