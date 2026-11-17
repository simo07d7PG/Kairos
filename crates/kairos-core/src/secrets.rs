//! Where the Claude API key comes from.
//!
//! The `ANTHROPIC_API_KEY` environment variable wins when set. Otherwise,
//! on Windows, the key is read from the Windows Credential Manager, where
//! `kairos auth set` stores it. The key is never written to the config
//! file or to logs.

use std::fmt;

/// Environment variable holding the Claude API key.
pub const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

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
    store::get().map(|key| (key, KeySource::CredentialManager))
}

/// Whether this platform has a credential store Kairos can use.
pub fn store_supported() -> bool {
    cfg!(windows)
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
    store::set(validate_key(key)?)
}

/// Removes the stored key. Returns whether one was stored.
pub fn delete_api_key() -> Result<bool, String> {
    store::delete()
}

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
    const UNSUPPORTED: &str = "storing the key is only supported on Windows; set the ANTHROPIC_API_KEY environment variable instead";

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

    #[test]
    fn source_names_never_include_the_key() {
        assert!(KeySource::Environment.to_string().contains("ANTHROPIC_API_KEY"));
        assert_eq!(KeySource::CredentialManager.to_string(), "Windows Credential Manager");
    }
}
