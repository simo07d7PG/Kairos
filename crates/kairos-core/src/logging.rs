//! Logging setup: human-readable console output plus optional JSON files
//! that rotate daily.

use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};

use tracing_appender::{
    non_blocking::WorkerGuard,
    rolling::{RollingFileAppender, Rotation},
};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use crate::error::{Error, Result};

/// Environment variable holding a log filter such as `debug` or
/// `kairos_core=trace,info`.
pub const LOG_ENV: &str = "KAIROS_LOG";

#[derive(Debug, Clone, Default)]
pub struct LogOptions {
    /// Filter directives. Takes precedence over `verbose`.
    pub filter: Option<String>,
    /// Use `debug` instead of `info` when no filter is given.
    pub verbose: bool,
    /// Directory for log files. No files are written when unset.
    pub log_dir: Option<PathBuf>,
}

/// Keeps the background log writer alive. Hold it until the process exits
/// so buffered lines are flushed.
#[must_use = "dropping the guard stops file logging"]
pub struct LogGuard {
    _file: Option<WorkerGuard>,
}

/// Installs the global logger. Call once, early in `main`.
pub fn init(options: LogOptions) -> Result<LogGuard> {
    let directives = options
        .filter
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| if options.verbose { "debug" } else { "info" }.to_owned());
    let filter = EnvFilter::try_new(&directives)
        .map_err(|error| Error::Logging(format!("bad log filter {directives:?}: {error}")))?;

    let (file_layer, guard) = match options.log_dir {
        Some(dir) => {
            let appender = RollingFileAppender::builder()
                .rotation(Rotation::DAILY)
                .filename_prefix("kairos")
                .filename_suffix("log")
                .build(&dir)
                .map_err(|error| Error::Logging(format!("{}: {error}", dir.display())))?;
            let (writer, guard) = tracing_appender::non_blocking(appender);
            (
                Some(fmt::layer().json().with_ansi(false).with_writer(writer)),
                Some(guard),
            )
        }
        None => (None, None),
    };

    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_ansi(io::stderr().is_terminal())
                .with_writer(io::stderr),
        )
        .with(file_layer)
        .try_init()
        .map_err(|error| Error::Logging(error.to_string()))?;

    Ok(LogGuard { _file: guard })
}
