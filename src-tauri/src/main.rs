//! Desktop app: runs the Jira Test Assistant server on a random local port and shows it in a
//! native window. Updates come from signed GitHub releases (Tauri updater).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod keychain;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use jira_test_assistant::config::Settings;
use jira_test_assistant::updates::{check_and_record, Phase, StatusCell, UpdateInfo, Updater};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_updater::{Update, UpdaterExt};

struct TauriUpdater {
    app: AppHandle,
    status: StatusCell,
    pending: tokio::sync::Mutex<Option<Update>>,
}

#[async_trait]
impl Updater for TauriUpdater {
    fn current_version(&self) -> String {
        self.app.package_info().version.to_string()
    }

    fn status(&self) -> &StatusCell {
        &self.status
    }

    async fn check(&self) -> Result<Option<UpdateInfo>> {
        // UPDATE_ENDPOINT points the app at another update server (e.g. an internal mirror).
        // Release builds accept https only.
        let updater = match std::env::var("UPDATE_ENDPOINT")
            .ok()
            .filter(|e| !e.is_empty())
        {
            Some(e) => self
                .app
                .updater_builder()
                .endpoints(vec![e.parse()?])?
                .build()?,
            None => self.app.updater()?,
        };
        let update = match updater.check().await {
            Ok(u) => u,
            // Every endpoint failed: usually no release is published yet, or the update server
            // cannot be reached from this network.
            Err(tauri_plugin_updater::Error::ReleaseNotFound) => {
                return Err(anyhow!(
                    "No published release was found on the update server. Updates start working once a \
                     release is published (see README: Publishing a new version). If releases exist, this \
                     computer may not be able to reach github.com (proxy or firewall)."
                ))
            }
            Err(e) => return Err(e.into()),
        };
        let info = update.as_ref().map(|u| UpdateInfo {
            version: u.version.clone(),
            current_version: u.current_version.clone(),
            notes: u.body.clone(),
            date: u.date.map(|d| d.date().to_string()),
        });
        *self.pending.lock().await = update;
        Ok(info)
    }

    async fn install(&self) -> Result<()> {
        let update = self
            .pending
            .lock()
            .await
            .take()
            .ok_or_else(|| anyhow!("no update pending: check for updates first"))?;
        let st = &self.status;
        update
            .download_and_install(
                |chunk, total| {
                    st.update(|s| {
                        s.downloaded += chunk as u64;
                        s.total = total;
                    })
                },
                || st.update(|s| s.phase = Phase::Installing),
            )
            .await?;
        st.update(|s| s.phase = Phase::Restarting);
        // Let the window show "Restarting…" before the app goes away.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        self.app.restart()
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let handle = app.handle().clone();

            // Settings and drafts live in the per-user app data folder.
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let mut s = Settings::from_env()?;
            s.db_path = data_dir.join("assistant.db").to_string_lossy().into_owned();
            tracing::info!("data folder: {}", data_dir.display());

            // A random free port on 127.0.0.1, so it never clashes with other local servers.
            let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            std_listener.set_nonblocking(true)?;
            let port = std_listener.local_addr()?.port();
            tracing::info!(
                "Jira Test Assistant {} on http://127.0.0.1:{port}",
                handle.package_info().version
            );

            let updater = Arc::new(TauriUpdater {
                app: handle.clone(),
                status: StatusCell::default(),
                pending: tokio::sync::Mutex::new(None),
            });
            let for_server: Arc<dyn Updater> = updater.clone();
            // Tokens go to the OS credential manager when it works here.
            let secrets = keychain::Keychain::open()
                .map(|k| Arc::new(k) as Arc<dyn jira_test_assistant::secrets::SecretStore>);
            tauri::async_runtime::spawn(async move {
                let result = match tokio::net::TcpListener::from_std(std_listener) {
                    Ok(l) => jira_test_assistant::serve(s, l, Some(for_server), secrets).await,
                    Err(e) => Err(e.into()),
                };
                if let Err(e) = result {
                    tracing::error!("server stopped: {e:#}");
                }
            });
            // Look for an update in the background; the UI shows a banner if one is found.
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                check_and_record(updater.as_ref()).await;
            });

            let url = format!("http://127.0.0.1:{port}/").parse()?;
            let opener = app.handle().clone();
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                // links that open a new tab (Jira issues, help pages) go to the system browser
                .on_new_window(move |url, _| {
                    use tauri_plugin_opener::OpenerExt;
                    if matches!(url.scheme(), "http" | "https") {
                        if let Err(e) = opener.opener().open_url(url.as_str(), None::<&str>) {
                            tracing::warn!("could not open {url}: {e}");
                        }
                    }
                    tauri::webview::NewWindowResponse::Deny
                })
                .title("Jira Test Assistant")
                .inner_size(1360.0, 900.0)
                .min_inner_size(900.0, 600.0)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Jira Test Assistant");
}
