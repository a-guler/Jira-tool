//! Desktop app: runs the Jira Test Assistant server on a random local port and shows it in a
//! native window. Updates come from signed GitHub releases (Tauri updater), on the stable or the
//! dev channel chosen in Settings.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod keychain;
mod small;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use jira_test_assistant::config::Settings;
use jira_test_assistant::updates::{Phase, StatusCell, UpdateInfo, Updater};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_updater::{Update, UpdaterExt};

/// Where each channel looks, in order (the next is tried only if one cannot be read).
/// Stable: the newest release that is not a pre-release. Dev: the newest release of any kind,
/// kept in the releases repository by the release workflow. The last stable address is the old
/// repository, for when the releases repository cannot be reached.
const STABLE: &[&str] = &[
    "https://github.com/a-guler/JIRA-Test-Assistant-Releases/releases/latest/download/latest.json",
    "https://github.com/a-guler/Jira-tool/releases/latest/download/latest.json",
];
const DEV: &[&str] = &[
    "https://raw.githubusercontent.com/a-guler/JIRA-Test-Assistant-Releases/main/channels/dev.json",
    "https://github.com/a-guler/JIRA-Test-Assistant-Releases/releases/latest/download/latest.json",
];

struct TauriUpdater {
    app: AppHandle,
    status: StatusCell,
    pending: std::sync::Mutex<Option<Update>>,
    /// Downloaded and verified by automatic updates; installed when the app closes.
    downloaded: std::sync::Mutex<Option<(String, Vec<u8>)>>,
}

impl TauriUpdater {
    fn pending(&self) -> Result<Update> {
        self.pending
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("no update pending: check for updates first"))
    }

    /// On exit: install an update downloaded by automatic updates (the next start runs it).
    fn install_downloaded(&self) {
        let Some((version, bytes)) = self.downloaded.lock().unwrap().take() else {
            return;
        };
        let Some(update) = self.pending.lock().unwrap().clone() else {
            return;
        };
        if update.version != version {
            return;
        }
        tracing::info!("installing update {version} on exit");
        if let Err(e) = update.install(bytes) {
            tracing::error!("could not install update {version}: {e:#}");
        }
    }
}

#[async_trait]
impl Updater for TauriUpdater {
    fn notify(&self, title: &str, text: &str) -> Result<()> {
        use tauri_plugin_notification::NotificationExt;
        // the taskbar button asks for attention too: a notification is easily missed
        if let Some(w) = self.app.get_webview_window("main") {
            let _ = w.request_user_attention(Some(tauri::UserAttentionType::Informational));
        }
        let n = self.app.notification().builder().title(title).body(text);
        Ok(n.show()?)
    }

    fn current_version(&self) -> String {
        self.app.package_info().version.to_string()
    }

    fn status(&self) -> &StatusCell {
        &self.status
    }

    async fn check(&self, channel: &str) -> Result<Option<UpdateInfo>> {
        // UPDATE_ENDPOINT points the app at another update server (e.g. an internal mirror) and
        // replaces both channels. Release builds accept https only.
        let endpoints = match std::env::var("UPDATE_ENDPOINT")
            .ok()
            .filter(|e| !e.is_empty())
        {
            Some(e) => vec![e.parse()?],
            None => (if channel == "dev" { DEV } else { STABLE })
                .iter()
                .map(|u| u.parse())
                .collect::<Result<Vec<_>, _>>()?,
        };
        let updater = self.app.updater_builder().endpoints(endpoints)?.build()?;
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
        // a download for another version (e.g. before the channel changed) is dropped
        let mut downloaded = self.downloaded.lock().unwrap();
        if downloaded.as_ref().map(|d| &d.0) != info.as_ref().map(|i| &i.version) {
            *downloaded = None;
        }
        *self.pending.lock().unwrap() = update;
        Ok(info)
    }

    async fn download(&self) -> Result<()> {
        let update = self.pending()?;
        let st = &self.status;
        let bytes = update
            .download(
                |chunk, total| {
                    st.update(|s| {
                        s.downloaded += chunk as u64;
                        s.total = total;
                    })
                },
                || {},
            )
            .await?;
        *self.downloaded.lock().unwrap() = Some((update.version.clone(), bytes));
        Ok(())
    }

    async fn install(&self) -> Result<()> {
        let update = self.pending()?;
        let st = &self.status;
        let ready = self
            .downloaded
            .lock()
            .unwrap()
            .take()
            .filter(|d| d.0 == update.version);
        if let Some((_, bytes)) = ready {
            st.update(|s| s.phase = Phase::Installing);
            update.install(bytes)?;
        } else {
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
        }
        st.update(|s| s.phase = Phase::Restarting);
        // Let the window show "Restarting…" before the app goes away.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        self.app.restart()
    }
}

/// Files saved by downloads in this session, in order: "Show in folder" reveals only these.
#[derive(Default)]
struct Saved(std::sync::Mutex<Vec<std::path::PathBuf>>);

/// `dir/name`, or `dir/name (2).ext`, … when that file exists: a download never overwrites.
fn free_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = std::path::Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    (2..1000)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Downloads go to the Downloads folder; the page is told where each file went.
fn on_download(webview: tauri::Webview, event: tauri::webview::DownloadEvent<'_>) -> bool {
    use tauri::webview::DownloadEvent;
    match event {
        DownloadEvent::Requested { destination, .. } => {
            let name = destination
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("download")
                .to_string();
            if let Ok(dir) = webview.app_handle().path().download_dir() {
                *destination = free_path(&dir, &name);
            }
            true
        }
        DownloadEvent::Finished { path, success, .. } => {
            let mut n = None;
            if let (true, Some(p)) = (success, &path) {
                if let Some(saved) = webview.app_handle().try_state::<Saved>() {
                    let mut list = saved.0.lock().unwrap();
                    list.push(p.clone());
                    n = Some(list.len() - 1);
                }
            }
            let info = serde_json::json!({
                "ok": success,
                "path": path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "file": path.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().into_owned()),
                "n": n,
            });
            if let Err(e) = webview.eval(format!(
                "window.appDownloaded && window.appDownloaded({info})"
            )) {
                tracing::warn!("could not tell the page about a download: {e}");
            }
            true
        }
        _ => true,
    }
}

/// Open a link in the system browser.
fn open_outside(app: &AppHandle, url: &tauri::Url) {
    use tauri_plugin_opener::OpenerExt;
    if matches!(url.scheme(), "http" | "https") {
        if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
            tracing::warn!("could not open {url}: {e}");
        }
    }
}

fn main() {
    jira_test_assistant::diagnostics::log::start();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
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
                pending: std::sync::Mutex::new(None),
                downloaded: std::sync::Mutex::new(None),
            });
            app.manage(updater.clone());
            // the server checks for updates (channel and automatic updates are its settings)
            let for_server: Arc<dyn Updater> = updater;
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

            let url = format!("http://127.0.0.1:{port}/").parse()?;
            let opener = app.handle().clone();
            let revealer = app.handle().clone();
            app.manage(Saved::default());
            app.manage(small::Small::new(&data_dir));
            let main = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                .on_download(on_download)
                // "Show in folder" after a download: /__reveal?n=<its number>, never loaded
                .on_navigation(move |url| {
                    if small::asked(&revealer, url) {
                        return false;
                    }
                    if url.path() != "/__reveal" {
                        return true;
                    }
                    let n: Option<usize> = url
                        .query_pairs()
                        .find(|(k, _)| k == "n")
                        .and_then(|(_, v)| v.parse().ok());
                    let path = n.and_then(|n| {
                        revealer
                            .try_state::<Saved>()?
                            .0
                            .lock()
                            .unwrap()
                            .get(n)
                            .cloned()
                    });
                    if let Some(p) = path {
                        use tauri_plugin_opener::OpenerExt;
                        if let Err(e) = revealer.opener().reveal_item_in_dir(&p) {
                            tracing::warn!("could not show {}: {e}", p.display());
                        }
                    }
                    false
                })
                // links that open a new tab (Jira issues, help pages) go to the system browser
                .on_new_window(move |url, _| {
                    open_outside(&opener, &url);
                    tauri::webview::NewWindowResponse::Deny
                })
                .initialization_script(small::SAYS)
                .title("Jira Test Assistant")
                .inner_size(1360.0, 900.0)
                .min_inner_size(900.0, 600.0)
                .build()?;
            // the app ends with its big window
            let with = app.handle().clone();
            main.on_window_event(move |e| {
                if let (tauri::WindowEvent::Destroyed, Some(w)) =
                    (e, with.get_webview_window("small"))
                {
                    let _ = w.close();
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while starting Jira Test Assistant");
    app.run(|handle, event| {
        // an update downloaded by automatic updates is installed when the app closes
        if let RunEvent::Exit = event {
            if let Some(u) = handle.try_state::<Arc<TauriUpdater>>() {
                u.install_downloaded();
            }
        }
    });
}
