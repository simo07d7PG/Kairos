//! Where the Claude API key comes from.
//!
//! The `ANTHROPIC_API_KEY` environment variable wins when set. Otherwise,
//! on Windows, the key is read from the Windows Credential Manager, where
//! `kairos auth set` stores it. The key is never written to the config
//! file or to logs.

use std::{ffi::OsStr, fmt, sync::Arc};

use kairos_tools::mcp::vault::Vault;

/// Environment variable holding the Claude API key. No command the agent runs inherits it
/// (`kairos_tools::shell::SECRET_ENV`).
pub const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// Set to any value to keep Kairos away from the credential store: the key then comes from
/// `ANTHROPIC_API_KEY` alone, and nothing is stored. Tests that start the `kairos` program set
/// it, so they never read or spend the owner's stored key.
pub const NO_STORE_ENV: &str = "KAIROS_NO_CREDENTIAL_STORE";

/// Whether the credential store is switched off for this process.
pub fn store_disabled() -> bool {
    switched_off(std::env::var_os(NO_STORE_ENV).as_deref())
}

/// Whether this value of `NO_STORE_ENV` switches the store off.
fn switched_off(value: Option<&OsStr>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

const STORE_DISABLED: &str =
    "the credential store is switched off for this process (KAIROS_NO_CREDENTIAL_STORE)";

const UNSUPPORTED: &str = "storing the key is only supported on Windows; set the ANTHROPIC_API_KEY environment variable instead";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    CredentialManager,
}

impl fmt::Display for KeySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Environment => "the ANTHROPIC_API_KEY environment variable",
            Self::CredentialManager => "Windows Credential Manager",
        })
    }
}

/// The API key and where it was found.
pub fn api_key() -> Option<(String, KeySource)> {
    if let Some(key) = std::env::var(API_KEY_ENV).ok().filter(|key| !key.trim().is_empty()) {
        return Some((key.trim().to_owned(), KeySource::Environment));
    }
    if store_disabled() {
        return None;
    }
    store::get().map(|key| (key, KeySource::CredentialManager))
}

/// Whether this platform has a credential store Kairos can use, and it is not switched off.
pub fn store_supported() -> bool {
    store_supported_with(std::env::var_os(NO_STORE_ENV).as_deref())
}

/// [`store_supported`] for a process whose `NO_STORE_ENV` is `switch`, such as a child process
/// a test starts.
pub fn store_supported_with(switch: Option<&OsStr>) -> bool {
    cfg!(windows) && !switched_off(switch)
}

/// Why this process cannot store the key, or `None` when it can.
pub fn store_unavailable() -> Option<&'static str> {
    if !cfg!(windows) {
        Some(UNSUPPORTED)
    } else if store_disabled() {
        Some(STORE_DISABLED)
    } else {
        None
    }
}

/// Checks the shape of a key typed by the user.
pub fn validate_key(key: &str) -> Result<&str, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("the key is empty".to_owned());
    }
    if key.chars().any(char::is_whitespace) {
        return Err("the key must not contain spaces".to_owned());
    }
    Ok(key)
}

/// Saves the key in the credential store.
pub fn save_api_key(key: &str) -> Result<(), String> {
    if store_disabled() {
        return Err(STORE_DISABLED.to_owned());
    }
    store::set(validate_key(key)?)
}

/// Removes the stored key. Returns whether one was stored.
pub fn delete_api_key() -> Result<bool, String> {
    if store_disabled() {
        return Err(STORE_DISABLED.to_owned());
    }
    store::delete()
}

/// One value per name, with no size handling.
pub trait RawStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<bool, String>;
}

/// Most characters in one credential. Windows Credential Manager keeps at
/// most 2560 bytes per credential and stores text as UTF-16.
const CHUNK_CHARS: usize = 900;

/// Stores long values (OAuth tokens can be long) as several credentials.
pub struct ChunkedVault<R> {
    raw: R,
    chunk_chars: usize,
}

impl<R: RawStore> ChunkedVault<R> {
    pub fn new(raw: R) -> Self {
        Self { raw, chunk_chars: CHUNK_CHARS }
    }

    #[cfg(test)]
    fn with_chunk(raw: R, chunk_chars: usize) -> Self {
        Self { raw, chunk_chars }
    }

    fn part_key(key: &str, index: usize) -> String {
        format!("{key}#{index}")
    }

    fn parts_of(&self, key: &str) -> Result<usize, String> {
        match self.raw.get(key)? {
            Some(head) => Ok(head.strip_prefix("c:").and_then(|n| n.parse().ok()).unwrap_or(0)),
            None => Ok(0),
        }
    }

    fn drop_parts(&self, key: &str, count: usize) {
        for index in 1..=count {
            let _ = self.raw.delete(&Self::part_key(key, index));
        }
    }
}

impl<R: RawStore> Vault for ChunkedVault<R> {
    fn supported(&self) -> bool {
        true
    }

    fn get(&self, key: &str) -> Result<Option<String>, String> {
        let Some(head) = self.raw.get(key)? else { return Ok(None) };
        if let Some(text) = head.strip_prefix("v:") {
            return Ok(Some(text.to_owned()));
        }
        let count: usize = head
            .strip_prefix("c:")
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| "the stored value is damaged".to_owned())?;
        let mut out = String::new();
        for index in 1..=count {
            let part = self
                .raw
                .get(&Self::part_key(key, index))?
                .ok_or_else(|| "the stored value is incomplete".to_owned())?;
            out.push_str(&part);
        }
        Ok(Some(out))
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let before = self.parts_of(key)?;
        let chars: Vec<char> = value.chars().collect();
        if chars.len() <= self.chunk_chars {
            self.raw.set(key, &format!("v:{value}"))?;
            self.drop_parts(key, before);
            return Ok(());
        }
        let parts: Vec<String> =
            chars.chunks(self.chunk_chars).map(|part| part.iter().collect()).collect();
        for (index, part) in parts.iter().enumerate() {
            self.raw.set(&Self::part_key(key, index + 1), part)?;
        }
        self.raw.set(key, &format!("c:{}", parts.len()))?;
        self.drop_parts_after(key, parts.len(), before);
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<bool, String> {
        let before = self.parts_of(key)?;
        let had = self.raw.delete(key)?;
        self.drop_parts(key, before);
        Ok(had)
    }
}

impl<R: RawStore> ChunkedVault<R> {
    fn drop_parts_after(&self, key: &str, keep: usize, before: usize) {
        for index in keep + 1..=before {
            let _ = self.raw.delete(&Self::part_key(key, index));
        }
    }
}

/// The credential store for connector secrets: Windows Credential Manager,
/// or nothing where there is none (secrets are then refused, never written to disk).
pub fn system_vault() -> Arc<dyn Vault> {
    if store_disabled() {
        return Arc::new(kairos_tools::mcp::vault::NoVault);
    }
    #[cfg(windows)]
    {
        Arc::new(ChunkedVault::new(vault_store::Raw))
    }
    #[cfg(not(windows))]
    {
        Arc::new(kairos_tools::mcp::vault::NoVault)
    }
}

#[cfg(windows)]
mod vault_store {
    pub struct Raw;

    impl super::RawStore for Raw {
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            match entry(key)?.get_password() {
                Ok(value) => Ok(Some(value)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }

        fn set(&self, key: &str, value: &str) -> Result<(), String> {
            entry(key)?.set_password(value).map_err(|error| error.to_string())
        }

        fn delete(&self, key: &str) -> Result<bool, String> {
            match entry(key)?.delete_credential() {
                Ok(()) => Ok(true),
                Err(keyring::Error::NoEntry) => Ok(false),
                Err(error) => Err(error.to_string()),
            }
        }
    }

    fn entry(key: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(super::VAULT_SERVICE, key).map_err(|error| error.to_string())
    }
}

#[cfg(windows)]
const VAULT_SERVICE: &str = "Kairos connections";

#[cfg(windows)]
mod store {
    const SERVICE: &str = "Kairos";
    const USER: &str = "anthropic-api-key";

    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, USER).map_err(|error| error.to_string())
    }

    pub fn get() -> Option<String> {
        entry().ok()?.get_password().ok().filter(|key| !key.is_empty())
    }

    pub fn set(key: &str) -> Result<(), String> {
        entry()?.set_password(key).map_err(|error| error.to_string())
    }

    pub fn delete() -> Result<bool, String> {
        match entry()?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[cfg(not(windows))]
mod store {
    use super::UNSUPPORTED;

    pub fn get() -> Option<String> {
        None
    }

    pub fn set(_key: &str) -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn delete() -> Result<bool, String> {
        Err(UNSUPPORTED.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_typed_keys() {
        assert_eq!(validate_key("  sk-ant-abc \n"), Ok("sk-ant-abc"));
        assert!(validate_key("   ").is_err());
        assert!(validate_key("sk ant").is_err());
    }

    /// A store that, like Windows Credential Manager, refuses long values.
    #[derive(Default)]
    struct Limited {
        values: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    }

    impl RawStore for Limited {
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            Ok(self.values.lock().expect("lock").get(key).cloned())
        }
        fn set(&self, key: &str, value: &str) -> Result<(), String> {
            if value.chars().count() > 20 {
                return Err("too long".to_owned());
            }
            self.values.lock().expect("lock").insert(key.to_owned(), value.to_owned());
            Ok(())
        }
        fn delete(&self, key: &str) -> Result<bool, String> {
            Ok(self.values.lock().expect("lock").remove(key).is_some())
        }
    }

    #[test]
    fn long_values_are_split_and_joined_again() {
        let vault = ChunkedVault::with_chunk(Limited::default(), 10);
        assert_eq!(vault.get("k").expect("get"), None);
        vault.set("k", "short").expect("set");
        assert_eq!(vault.get("k").expect("get").as_deref(), Some("short"));
        let long = "토큰-abcdefghijklmnopqrstuvwxyz-0123456789";
        vault.set("k", long).expect("set long");
        assert_eq!(vault.get("k").expect("get").as_deref(), Some(long));
        let keys = |v: &ChunkedVault<Limited>| v.raw.values.lock().expect("lock").len();
        assert!(keys(&vault) > 2);
        // A shorter value leaves no stale parts behind.
        vault.set("k", "x".repeat(15).as_str()).expect("set");
        assert_eq!(vault.get("k").expect("get").as_deref(), Some("xxxxxxxxxxxxxxx"));
        assert_eq!(keys(&vault), 3);
        vault.set("k", "tiny").expect("set");
        assert_eq!(keys(&vault), 1);
        vault.set("k", long).expect("set long");
        assert!(vault.delete("k").expect("delete"));
        assert_eq!(keys(&vault), 0);
        assert!(!vault.delete("k").expect("delete"));
    }

    #[test]
    fn the_switch_turns_the_store_off_on_every_platform() {
        assert_eq!(store_supported_with(None), cfg!(windows));
        assert_eq!(store_supported_with(Some(OsStr::new(""))), cfg!(windows));
        assert!(!store_supported_with(Some(OsStr::new("1"))));
        assert_eq!(store_unavailable().is_none(), store_supported());
    }

    #[test]
    fn source_names_never_include_the_key() {
        assert!(KeySource::Environment.to_string().contains("ANTHROPIC_API_KEY"));
        assert_eq!(KeySource::CredentialManager.to_string(), "Windows Credential Manager");
    }
}
