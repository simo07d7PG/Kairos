//! Shared foundation for Kairos: configuration, logging, error types, and
//! the agent loop.

pub mod agent;
pub mod config;
pub mod config_edit;
pub mod connections;
pub mod error;
pub mod logging;
pub mod notify;
pub mod policy;
pub mod proactive;
pub mod prompt;
pub mod recommended;
pub mod rules;
pub mod secrets;
pub mod security;
pub mod task_lock;
pub mod toolbox;
pub mod usage;

pub use config::{Config, DataDirs, LoadedConfig};
pub use error::{Error, Result};

/// Version of the Kairos workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
