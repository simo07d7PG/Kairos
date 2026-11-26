//! Where connector secrets live. The trait is implemented by the credential
//! store in `kairos-core`; tests use [`MemoryVault`].

use std::{collections::BTreeMap, sync::Mutex};

/// A place for secret values, keyed by short names.
pub trait Vault: Send + Sync {
    /// Whether values can be kept at all on this machine.
    fn supported(&self) -> bool;
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    /// Returns whether a value was stored.
    fn delete(&self, key: &str) -> Result<bool, String>;
}

/// Key of an environment variable secret of a server.
pub fn env_key(server: &str, name: &str) -> String {
    format!("mcp/{server}/env/{name}")
}

/// Key of a header secret of a server.
pub fn header_key(server: &str, name: &str) -> String {
    format!("mcp/{server}/header/{}", name.to_ascii_lowercase())
}

/// Key of the OAuth sign-in (client registration and tokens) of a server.
pub fn oauth_key(server: &str) -> String {
    format!("mcp/{server}/oauth")
}

/// Key of the client secret of a server whose OAuth client he registered himself (Google has no
/// dynamic registration).
pub fn oauth_client_key(server: &str) -> String {
    format!("mcp/{server}/oauth-client")
}

/// Prefix of every key of a server.
pub fn server_prefix(server: &str) -> String {
    format!("mcp/{server}/")
}

const NO_STORE: &str =
    "이 PC에는 비밀 값을 안전하게 보관할 곳(자격 증명 관리자)이 없어 저장하지 않아요.";

/// A machine without a credential store: nothing can be kept.
pub struct NoVault;

impl Vault for NoVault {
    fn supported(&self) -> bool {
        false
    }

    fn get(&self, _key: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn set(&self, _key: &str, _value: &str) -> Result<(), String> {
        Err(NO_STORE.to_owned())
    }

    fn delete(&self, _key: &str) -> Result<bool, String> {
        Ok(false)
    }
}

/// Keeps values in memory. For tests and for one-off runs.
#[derive(Default)]
pub struct MemoryVault {
    values: Mutex<BTreeMap<String, String>>,
}

impl MemoryVault {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every stored key, sorted.
    pub fn keys(&self) -> Vec<String> {
        self.values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }
}

impl Vault for MemoryVault {
    fn supported(&self) -> bool {
        true
    }

    fn get(&self, key: &str) -> Result<Option<String>, String> {
        let values = self.values.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(values.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let mut values = self.values.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        values.insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<bool, String> {
        let mut values = self.values.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(values.remove(key).is_some())
    }
}
