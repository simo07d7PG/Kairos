//! Shared foundation for Kairos: configuration, logging, error types, and
//! the agent loop.

pub mod address;
pub mod agent;
pub mod catalog;
pub mod clock;
pub mod config;
pub mod config_edit;
pub mod connections;
pub mod error;
pub mod grants;
pub mod journal;
pub mod logging;
pub mod memory;
pub mod notify;
pub mod permissions;
pub mod policy;
pub mod proactive;
pub mod probes;
pub mod prompt;
pub mod recall;
pub mod recommended;
pub mod rules;
pub mod secretary;
pub mod secrets;
pub mod security;
pub mod session;
pub mod task_lock;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod toolbox;
pub mod usage;

pub use config::{Config, DataDirs, LoadedConfig};
pub use error::{Error, Result};

/// Version of the Kairos workspace (the single source is `[workspace.package]` in `Cargo.toml`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Short git commit the build was made from, or `unknown` (no git, or a source archive).
pub const GIT_COMMIT: &str = env!("KAIROS_GIT_COMMIT");
/// UTC date of the build, `YYYY-MM-DD`.
pub const BUILD_DATE: &str = env!("KAIROS_BUILD_DATE");
/// `kairos --version` text: version, commit and build date.
pub const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("KAIROS_GIT_COMMIT"),
    ", ",
    env!("KAIROS_BUILD_DATE"),
    ")"
);

#[cfg(test)]
mod build_info_tests {
    use super::*;

    #[test]
    fn build_info_is_filled_in() {
        assert!(!VERSION.is_empty());
        assert!(
            GIT_COMMIT == "unknown"
                || (GIT_COMMIT.len() >= 4 && GIT_COMMIT.bytes().all(|b| b.is_ascii_hexdigit()))
        );
        let date: Vec<&str> = BUILD_DATE.split('-').collect();
        assert_eq!(date.len(), 3, "{BUILD_DATE}");
        assert!(date.iter().all(|part| part.bytes().all(|b| b.is_ascii_digit())));
        assert_eq!(LONG_VERSION, format!("{VERSION} ({GIT_COMMIT}, {BUILD_DATE})"));
    }
}
