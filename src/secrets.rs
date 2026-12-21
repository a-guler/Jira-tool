//! Where tokens and API keys are kept.
//!
//! By default they are saved with the other settings in the SQLite database (file readable by its
//! owner only). The desktop app plugs in the operating system's credential manager instead
//! (Windows Credential Manager, macOS Keychain, Secret Service on Linux): the database then holds
//! no secrets at all.
use crate::sync::Locked;
use anyhow::Result;

/// Names of the secret settings. Each is stored under this name in the credential manager.
pub const SECRET_KEYS: [&str; 5] = [
    "jira_api_token",
    "ai_api_key",
    "emb_api_key",
    "xray_client_secret",
    "confluence_api_token",
];

pub trait SecretStore: Send + Sync {
    /// Shown in the UI, e.g. "Windows Credential Manager".
    fn name(&self) -> String;
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
}

/// In-memory store, for tests.
#[derive(Default)]
pub struct MemorySecrets(std::sync::Mutex<std::collections::HashMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn name(&self) -> String {
        "memory".into()
    }
    fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.0.locked().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<()> {
        self.0.locked().insert(key.into(), value.into());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.0.locked().remove(key);
        Ok(())
    }
}
