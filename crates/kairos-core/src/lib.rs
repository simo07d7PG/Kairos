//! Shared foundation for Kairos: configuration, logging, and error types.

pub mod config;
pub mod error;
pub mod logging;

pub use config::{Config, DataDirs, LoadedConfig};
pub use error::{Error, Result};

/// Version of the Kairos workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
