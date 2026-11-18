//! The API key as seen by the server: where it can be saved and where the
//! active one comes from. A trait, so tests never touch the real store.

use kairos_core::secrets::{self, KeySource};

pub trait KeyStore: Send + Sync {
    /// Whether a key can be saved on this machine.
    fn supported(&self) -> bool;
    fn save(&self, key: &str) -> Result<(), String>;
    /// Removes the stored key. Returns whether one was stored.
    fn delete(&self) -> Result<bool, String>;
    /// Where the key in use comes from, if there is one.
    fn active_source(&self) -> Option<KeySource>;
}

/// Windows Credential Manager, with `ANTHROPIC_API_KEY` taking precedence.
pub struct SystemKeyStore;

impl KeyStore for SystemKeyStore {
    fn supported(&self) -> bool {
        secrets::store_supported()
    }

    fn save(&self, key: &str) -> Result<(), String> {
        secrets::save_api_key(key)
    }

    fn delete(&self) -> Result<bool, String> {
        secrets::delete_api_key()
    }

    fn active_source(&self) -> Option<KeySource> {
        secrets::api_key().map(|(_, source)| source)
    }
}
