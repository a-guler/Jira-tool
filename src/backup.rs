//! Everything the app keeps in one file: to be safe, or to move to another computer. Tokens and
//! passwords are never in it.
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::secrets::SECRET_KEYS;
use crate::store::Store;

/// Tells what a backup file is: {app, version, at}.
pub const INFO_KEY: &str = "backup_info";
/// The largest backup taken.
pub const MOST: u64 = 4 << 30;
/// Copies from before a restore that are kept.
const KEEP_COPIES: usize = 3;
const COPY: &str = "before-restore-";
const TEMP: &str = "backup-";

/// A file that is gone when nobody uses it any more.
pub struct TempFile(pub PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Settings that belong to this server, not to the data: never in a backup, kept on a restore.
pub const OWN_KEYS: [&str; 2] = [crate::access::PASSWORD_KEY, crate::access::SESSIONS_KEY];
/// Settings that hold the tokens typed into the settings page.
const WITH_TOKENS: [&str; 2] = ["ui_settings", "ui_settings_unused"];

/// A setting as it goes into a backup.
fn for_backup(key: &str, mut v: Value) -> Option<Value> {
    if OWN_KEYS.contains(&key) || key == INFO_KEY {
        return None;
    }
    if let (true, Some(o)) = (WITH_TOKENS.contains(&key), v.as_object_mut()) {
        o.retain(|k, _| !SECRET_KEYS.contains(&k.as_str()));
    }
    Some(v)
}

/// The numbers of a version, to compare two.
fn number(version: &str) -> Vec<u32> {
    let main = version.split(['-', '+']).next().unwrap_or_default();
    main.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

impl Store {
    /// A file next to the database, named after it: another database may be in the same folder.
    pub(crate) fn beside(&self, name: &str) -> PathBuf {
        match self.path() {
            Some(db) => {
                let stem = db.file_stem().unwrap_or_default().to_string_lossy();
                db.with_file_name(format!("{stem}-{name}"))
            }
            None => std::env::temp_dir().join(format!("jta-{}-{name}", std::process::id())),
        }
    }

    /// The files next to the database whose name starts with `name`, by name.
    fn files_beside(&self, name: &str) -> Vec<PathBuf> {
        let first = self.beside(name);
        let start = first.file_name().unwrap_or_default().to_string_lossy();
        let folder = first.parent().filter(|p| !p.as_os_str().is_empty());
        let all = std::fs::read_dir(folder.unwrap_or(Path::new("."))).into_iter();
        let mut all: Vec<PathBuf> = all
            .flatten()
            .flatten()
            .map(|f| f.path())
            .filter(|p| {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                name.starts_with(&*start)
            })
            .collect();
        all.sort();
        all
    }

    /// A new file for a backup on its way in or out.
    pub fn temp_file(&self) -> TempFile {
        let n = jiff::Timestamp::now().as_nanosecond();
        TempFile(self.beside(&format!("{TEMP}{n}.tmp")))
    }

    /// Remove what an app that was stopped in the middle left behind.
    pub fn remove_temp_files(&self) {
        if self.path().is_none() {
            return;
        }
        for p in self.files_beside(TEMP) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Write everything into a new file, except tokens and the search vectors, which are worked
    /// out again when needed.
    pub fn back_up(&self, to: &Path) -> Result<()> {
        // left by a backup that was interrupted
        let _ = std::fs::remove_file(to);
        let path = to.to_string_lossy().into_owned();
        // the same tables
        drop(Store::open(&path).context("the backup file could not be written")?);
        let info = json!({
            "app": "jira-test-assistant",
            "version": env!("CARGO_PKG_VERSION"),
            "at": crate::dates::stamp(),
        });
        let done = self
            .copy_all(&path, true, for_backup)
            .and_then(|()| Store::open(&path)?.put_setting(INFO_KEY, &info));
        if done.is_err() {
            let _ = std::fs::remove_file(to);
        }
        done
    }

    /// Replace everything with what is in a checked backup file. `setting`: what to keep of a
    /// setting of the backup.
    pub fn restore(
        &self,
        from: &Path,
        setting: impl Fn(&str, Value) -> Option<Value>,
    ) -> Result<()> {
        self.copy_all(&from.to_string_lossy(), false, setting)
    }

    /// Keep a copy of everything as it is now, before a restore. None: nothing is on disk.
    pub fn copy_before_restore(&self) -> Result<Option<PathBuf>> {
        if self.path().is_none() {
            return Ok(None);
        }
        let time = jiff::ZonedDateTime::now().strftime("%Y-%m-%d-%H%M%S");
        let to = self.beside(&format!("{COPY}{time}.db"));
        self.back_up(&to)?;
        let old = self.files_beside(COPY);
        for p in &old[..old.len().saturating_sub(KEEP_COPIES)] {
            let _ = std::fs::remove_file(p);
        }
        Ok(Some(to))
    }
}

/// What is in a file somebody chose to restore; an error when it is not a sound backup of this
/// app, or one of a newer version.
pub fn look_into(file: &Path) -> Result<Value> {
    const NOT: &str = "This is not a backup of Jira Test Assistant";
    let mut head = [0; 16];
    use std::io::Read;
    let read = std::fs::File::open(file)?.read(&mut head)?;
    if read < 16 || &head != b"SQLite format 3\0" {
        bail!("{NOT}.");
    }
    let content = Store::look_at(file).with_context(|| format!("{NOT}, or it is damaged"))?;
    let info = &content["info"];
    if info["app"] != "jira-test-assistant" {
        bail!("{NOT}.");
    }
    let version = info["version"].as_str().unwrap_or_default();
    if number(version) > number(env!("CARGO_PKG_VERSION")) {
        bail!("This backup was made with version {version}, which is newer than this one. Update the app first.");
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_passwords_stay_here() {
        let v =
            json!({"jira_base_url": "https://jira", "jira_api_token": "secret", "ai_api_key": "k"});
        assert_eq!(
            for_backup("ui_settings", v.clone()),
            Some(json!({"jira_base_url": "https://jira"}))
        );
        assert_eq!(for_backup("team", v.clone()), Some(v));
        assert_eq!(for_backup("access_password", json!("p")), None);
        assert_eq!(for_backup("access_sessions", json!({})), None);
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(number("0.60.0") > number("0.9.3"));
        assert!(number("1.0.0-beta") > number("0.60.0"));
        assert!(number("0.60.0") == number("0.60.0"));
    }
}
