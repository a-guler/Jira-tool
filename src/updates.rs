//! In-app updates. The desktop build plugs in an [`Updater`] backed by the Tauri updater
//! (signed releases on GitHub); the plain web server has none and the UI hides the feature.
use crate::sync::Locked;
use std::sync::Mutex;

use anyhow::Result;
use async_trait::async_trait;
use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
    pub date: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    /// Downloaded by automatic updates; installs when the app closes (or on "Restart now").
    Ready,
    Installing,
    /// Installed; the app restarts (or asks to be restarted).
    Restarting,
    Failed,
}

/// What the UI polls while an update is checked, downloaded and installed.
#[derive(Clone, Debug, Default, Serialize)]
pub struct UpdateStatus {
    pub phase: Phase,
    pub available: Option<UpdateInfo>,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub error: Option<String>,
    pub last_checked: Option<String>,
    /// The channel of the last check: "stable" or "dev".
    pub channel: String,
}

/// Shared status, updated by the updater and read by the API.
#[derive(Default)]
pub struct StatusCell(Mutex<UpdateStatus>);

impl StatusCell {
    pub fn get(&self) -> UpdateStatus {
        self.0.locked().clone()
    }
    pub fn update(&self, f: impl FnOnce(&mut UpdateStatus)) {
        f(&mut self.0.locked())
    }
    pub fn fail(&self, e: &anyhow::Error) {
        self.update(|s| {
            s.phase = Phase::Failed;
            s.error = Some(format!("{e:#}"));
        })
    }
}

#[async_trait]
pub trait Updater: Send + Sync {
    /// Show a notification of the computer.
    fn notify(&self, _title: &str, _text: &str) -> Result<()> {
        anyhow::bail!("this app cannot show notifications")
    }
    fn current_version(&self) -> String;
    fn status(&self) -> &StatusCell;
    /// Ask the update server of `channel` ("stable" or "dev") whether a newer version exists.
    async fn check(&self, channel: &str) -> Result<Option<UpdateInfo>>;
    /// Download and verify the update found by `check`, without installing it (automatic updates):
    /// it is installed when the app closes, or by `install`. Reports progress through `status()`.
    async fn download(&self) -> Result<()>;
    /// Install (downloading first unless `download` did) and restart.
    async fn install(&self) -> Result<()>;
}

/// The update channels: stable gets released versions, dev also gets test builds.
pub const CHANNELS: [&str; 2] = ["stable", "dev"];

/// How often automatic updates look for a new version.
pub const AUTO_CHECK_HOURS: u64 = 4;

/// Check for an update and record the result in the status (used by the API and at startup).
pub async fn check_and_record(u: &dyn Updater, channel: &str) {
    let now = crate::dates::stamp();
    let before = u.status().get();
    // never interrupt a download or an install
    if matches!(
        before.phase,
        Phase::Checking | Phase::Downloading | Phase::Installing | Phase::Restarting
    ) {
        return;
    }
    u.status().update(|s| {
        s.phase = Phase::Checking;
        s.error = None;
    });
    match u.check(channel).await {
        Ok(info) => u.status().update(|s| {
            // an update already downloaded stays ready while it is still the one offered
            let same = before.phase == Phase::Ready
                && info.as_ref().map(|i| &i.version)
                    == before.available.as_ref().map(|i| &i.version);
            s.phase = match (&info, same) {
                (Some(_), true) => Phase::Ready,
                (Some(_), false) => Phase::Available,
                (None, _) => Phase::UpToDate,
            };
            s.available = info;
            s.last_checked = Some(now);
            s.channel = channel.to_string();
        }),
        Err(e) => {
            tracing::warn!("update check failed: {e:#}");
            u.status().fail(&e);
        }
    }
}

/// Automatic updates: check, and download an update found so it installs when the app closes.
pub async fn auto_update(u: &dyn Updater, channel: &str) {
    check_and_record(u, channel).await;
    download_and_record(u).await;
}

/// Download the update a check found (if any), recording progress; it is then `Ready`.
pub async fn download_and_record(u: &dyn Updater) {
    if u.status().get().phase != Phase::Available {
        return;
    }
    u.status().update(|s| {
        s.phase = Phase::Downloading;
        s.downloaded = 0;
        s.total = None;
    });
    match u.download().await {
        Ok(()) => u.status().update(|s| s.phase = Phase::Ready),
        Err(e) => {
            tracing::warn!("automatic update download failed: {e:#}");
            u.status().fail(&e);
        }
    }
}
