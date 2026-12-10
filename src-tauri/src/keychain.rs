//! Tokens in the operating system's credential manager.
use anyhow::Result;
use jira_test_assistant::secrets::SecretStore;
use keyring::{Entry, Error};

/// Entries are saved under this service name, one per setting (e.g. "ai_api_key").
const SERVICE: &str = "io.github.a-guler.jira-test-assistant";

pub struct Keychain;

impl Keychain {
    /// The credential manager, if it works on this machine (on Linux it needs a running
    /// Secret Service such as GNOME Keyring or KWallet).
    pub fn open() -> Option<Self> {
        let probe = || -> Result<()> {
            let e = Entry::new(SERVICE, "__probe__")?;
            e.set_password("ok")?;
            let ok = e.get_password()? == "ok";
            e.delete_credential()?;
            anyhow::ensure!(ok, "read back a different value");
            Ok(())
        };
        match probe() {
            Ok(()) => Some(Keychain),
            Err(e) => {
                tracing::warn!(
                    "credential manager not available, tokens stay in the local database: {e:#}"
                );
                None
            }
        }
    }
}

impl SecretStore for Keychain {
    fn name(&self) -> String {
        if cfg!(windows) {
            "Windows Credential Manager"
        } else if cfg!(target_os = "macos") {
            "macOS Keychain"
        } else {
            "the system keyring (Secret Service)"
        }
        .into()
    }

    fn get(&self, key: &str) -> Result<Option<String>> {
        match Entry::new(SERVICE, key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        Ok(Entry::new(SERVICE, key)?.set_password(value)?)
    }

    fn delete(&self, key: &str) -> Result<()> {
        match Entry::new(SERVICE, key)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}
