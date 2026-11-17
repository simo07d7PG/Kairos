//! Error type shared across Kairos crates.
//!
//! Messages describe only their own level; the underlying cause is exposed
//! through `source()`. Print the whole chain when showing errors to people.

use std::{io, path::PathBuf};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot read config file {path}")]
    ConfigRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("invalid config file {path}")]
    ConfigParse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },

    #[error("invalid config: {0}")]
    ConfigInvalid(String),

    #[error("cannot prepare directory {path}")]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("cannot initialize logging: {0}")]
    Logging(String),
}
