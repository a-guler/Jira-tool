//! In-app updates. The desktop build plugs in an [`Updater`] backed by the Tauri updater
//! (signed releases on GitHub); the plain web server has none and the UI hides the feature.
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
}

/// Shared status, updated by the updater and read by the API.
#[derive(Default)]
pub struct StatusCell(Mutex<UpdateStatus>);

impl StatusCell {
    pub fn get(&self) -> UpdateStatus {
        self.0.lock().unwrap().clone()
    }
    pub fn update(&self, f: impl FnOnce(&mut UpdateStatus)) {
        f(&mut self.0.lock().unwrap())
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
    fn current_version(&self) -> String;
    fn status(&self) -> &StatusCell;
    /// Ask the update server whether a newer version exists.
    async fn check(&self) -> Result<Option<UpdateInfo>>;
    /// Download, verify the signature, install and restart. Reports progress through `status()`.
    async fn install(&self) -> Result<()>;
}

/// Check for an update and record the result in the status (used by the API and at startup).
pub async fn check_and_record(u: &dyn Updater) {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    u.status().update(|s| {
        s.phase = Phase::Checking;
        s.error = None;
    });
    match u.check().await {
        Ok(info) => u.status().update(|s| {
            s.phase = if info.is_some() {
                Phase::Available
            } else {
                Phase::UpToDate
            };
            s.available = info;
            s.last_checked = Some(now);
        }),
        Err(e) => {
            tracing::warn!("update check failed: {e:#}");
            u.status().fail(&e);
        }
    }
}
