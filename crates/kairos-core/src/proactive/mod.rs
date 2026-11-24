//! What Kairos does without being told: schedules, the backlog, watchers and
//! the heartbeat.
//!
//! The stores are file-backed and keep nothing in memory, so every handle in a
//! process sees the same data. A process-wide lock per file serializes
//! changes, and files are replaced by rename so a crash never leaves half a
//! file. Everything here is persistent state that later runs trust, so each
//! change is also written to a history log with its origin.

pub mod backlog;
pub mod heartbeat;
pub mod journal;
pub mod schedule;
pub mod schedules;
pub mod watchers;

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use serde::{Serialize, de::DeserializeOwned};

/// Who made a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// `user`, `claude`, `heartbeat` or `system`.
    pub who: &'static str,
    /// The conversation that made it, if any.
    pub task: Option<String>,
}

impl Origin {
    pub fn user() -> Self {
        Self { who: "user", task: None }
    }

    pub fn system() -> Self {
        Self { who: "system", task: None }
    }

    pub fn heartbeat() -> Self {
        Self { who: "heartbeat", task: None }
    }

    pub fn claude(task: &str) -> Self {
        Self { who: "claude", task: Some(task.to_owned()) }
    }
}

/// One lock per file path, shared by every store handle in the process.
fn lock_for(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut map = LOCKS.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner);
    map.entry(path.to_path_buf()).or_default().clone()
}

/// Runs `change` while holding the lock of `path`.
pub(crate) fn with_lock<T>(path: &Path, change: impl FnOnce() -> T) -> T {
    let lock = lock_for(path);
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    change()
}

/// Reads a JSON file; a missing or unreadable file gives the default.
pub(crate) fn read_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
            tracing::warn!(%error, path = %path.display(), "cannot read stored data");
            T::default()
        }),
        Err(_) => T::default(),
    }
}

/// Writes JSON through a temporary file and a rename.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)?;
    kairos_tools::trust::note_write(path);
    Ok(())
}

/// One line of plain text from model or user text: control characters and runs
/// of whitespace become single spaces and at most `max` characters remain.
pub fn one_line(text: &str, max: usize) -> String {
    let spaced: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    shorten(&line, max)
}

/// Multi-line text with control characters (other than newlines) removed and a length cap.
pub fn block(text: &str, max: usize) -> String {
    let kept: String =
        text.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect();
    shorten(kept.trim(), max)
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// An id such as `b20261124093015-001` that `taken` does not know.
pub(crate) fn new_id(
    prefix: &str,
    now: chrono::DateTime<chrono::Utc>,
    taken: impl Fn(&str) -> bool,
) -> String {
    let stamp = now.format("%Y%m%d%H%M%S");
    let mut number = 1;
    loop {
        let id = format!("{prefix}{stamp}-{number:03}");
        if !taken(&id) {
            return id;
        }
        number += 1;
    }
}

/// Why a stored-data request was refused. The messages are English; the
/// server shows its own Korean text for each kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    NotFound,
    Invalid(String),
    /// A limit (count, per-run cap) was reached.
    Limit(String),
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::Invalid(message) | Self::Limit(message) | Self::Io(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}
