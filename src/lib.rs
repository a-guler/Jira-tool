//! Jira Test Assistant: learn a Jira project, report missing test coverage,
//! draft new test cases with the company AI gateway, and add approved ones to Jira.
pub mod access;
pub mod addressed;
pub mod ai;
pub mod ai_compare;
pub mod ai_edit;
pub mod ai_trouble;
pub mod ai_work;
pub mod analyzer;
pub mod answer;
pub mod audit;
pub mod backup;
pub mod bug_answer;
pub mod bugs;
pub mod catalog;
pub mod chain;
pub mod changes;
pub mod choices;
pub mod config;
pub mod confluence;
pub mod criteria;
pub mod dates;
pub mod demo;
pub mod demo_products;
pub mod diagnostics;
pub mod embed;
pub mod epics;
pub mod export;
pub mod feedback;
pub mod fit;
pub mod gateway;
pub mod gathered;
pub mod gherkin;
pub mod http;
pub mod hygiene;
pub mod in_work;
pub mod jira;
pub mod jira_cache;
pub mod jira_check;
pub mod junit;
pub mod kept;
pub mod knowledge;
pub mod last_results;
pub mod lead;
pub mod learnt;
pub mod limits;
pub mod linkrules;
pub mod loose_json;
pub mod models;
pub mod my_work;
pub mod ncr;
pub mod new_issue;
pub mod news;
pub mod notices;
pub mod one_page;
pub mod pictures;
pub mod polite;
pub mod portfolio;
pub mod preconditions;
pub mod privacy;
pub mod progress;
pub mod publish_fields;
pub mod publisher;
pub mod reading;
pub mod release;
pub mod release_docs;
pub mod repository;
pub mod review;
pub mod run_plan;
pub mod run_status;
pub mod runs;
pub mod runs_for;
pub mod schedule;
pub mod secrets;
pub mod server;
pub mod settings;
pub mod setup;
pub mod sharing;
pub mod signoff;
pub mod since;
pub mod specdoc;
pub mod specplan;
pub mod specread;
pub mod specs;
pub mod sprints;
pub mod stale;
pub mod standards;
pub mod status_change;
pub mod steps;
pub mod store;
pub mod stories;
pub mod story_comments;
pub mod story_state;
pub mod sync;
pub mod test_update;
pub mod testsets;
pub mod traceability;
pub mod tracking;
pub mod trouble;
pub mod types;
pub mod updates;
pub mod usage;
pub mod verify;
pub mod xray_cloud;

use std::sync::Arc;

/// Build the app state and serve it on `listener` until the process ends.
pub async fn serve(
    s: config::Settings,
    listener: tokio::net::TcpListener,
    updater: Option<Arc<dyn updates::Updater>>,
    secrets: Option<Arc<dyn secrets::SecretStore>>,
) -> anyhow::Result<()> {
    if s.demo_mode {
        tracing::warn!("DEMO_MODE: using a fake Jira project and a fake AI");
    }
    let store = Arc::new(store::Store::open(&s.db_path)?);
    if s.db_path != ":memory:" {
        let file = diagnostics::log::file_of(std::path::Path::new(&s.db_path));
        if let Err(e) = diagnostics::log::keep_in(&file) {
            tracing::warn!("the log is not kept in a file: {e}");
        }
    }
    diagnostics::log::set_detailed(diagnostics::wants_details(&store));
    tracing::info!("Jira Test Assistant {} started", env!("CARGO_PKG_VERSION"));
    let admin_token = std::env::var("ADMIN_TOKEN").ok().filter(|t| !t.is_empty());
    let loopback = listener.local_addr()?.ip().is_loopback();
    let mut app = server::App::new(s, store, admin_token)?.with_loopback_only(loopback);
    if let Some(u) = updater {
        app = app.with_updater(u);
    }
    let password = std::env::var("ACCESS_PASSWORD").unwrap_or_default();
    app = app.with_password(&password, loopback)?;
    if let Some(sec) = secrets {
        app = app.with_secrets(sec)?;
    }
    let app = Arc::new(app);
    server::spawn_scheduler(app.clone());
    server::spawn_update_checks(app.clone());
    server::spawn_ncr_watch(app.clone());
    axum::serve(listener, server::router(app)).await?;
    Ok(())
}
