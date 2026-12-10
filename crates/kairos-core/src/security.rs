//! What Kairos protects about itself: which files are watched for unexplained
//! changes, and the log of what was found.
//!
//! The comparison itself lives in `kairos_tools::trust`; this module knows
//! which files of a Kairos installation matter and keeps a small log of the
//! events so the settings screen can show them after a restart.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use kairos_tools::trust::{self, Kind};
use serde::{Deserialize, Serialize};

use crate::{
    config::{self, DataDirs},
    grants,
    proactive::followups,
};

const LOG_FILE: &str = "security-log.jsonl";
/// The log is rotated once it is this big.
const LOG_MAX_BYTES: u64 = 256 * 1024;

/// The config file in use: the one the environment names, or the standard one.
pub fn config_file() -> Option<PathBuf> {
    config::path_from_env().or_else(config::default_config_path)
}

/// The files and folders watched for unexplained changes.
pub fn watched(dirs: &DataDirs, config_file: Option<&Path>) -> Vec<(Kind, PathBuf)> {
    let mut list = vec![
        (Kind::Rules, dirs.root.join(grants::FILE)),
        (Kind::Schedules, dirs.root.join(followups::FILE)),
        (Kind::Schedules, dirs.root.join(crate::proactive::goals::FILE)),
        (Kind::Schedules, dirs.root.join(crate::proactive::suggestions::FILE)),
        (Kind::Extensions, dirs.root.join(crate::proactive::extensions::FILE)),
        (Kind::Skills, dirs.skills.clone()),
        (Kind::Memory, dirs.memories.clone()),
        (Kind::Memory, dirs.root.join(crate::memory::PROFILE_FILE)),
    ];
    if let Some(file) = config_file {
        list.push((Kind::Config, file.to_path_buf()));
    }
    list
}

/// Starts watching (and records what each is now, if it was not watched yet).
pub fn register(dirs: &DataDirs, config_file: Option<&Path>) -> Vec<PathBuf> {
    let list = watched(dirs, config_file);
    for (kind, path) in &list {
        trust::watch(*kind, path);
    }
    list.into_iter().map(|(_, path)| path).collect()
}

/// One entry of the security log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// RFC 3339.
    pub time: String,
    /// `tamper`, `kept`, `restored` or `edited` (a change made outside Kairos while it was idle).
    pub event: String,
    /// The kind of file: `rules`, `schedules`, `config`, `skills`, `memory` or `extensions`.
    pub kind: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub task: Option<String>,
    /// The change this entry is about (matches [`kairos_tools::trust::Change::id`]).
    #[serde(default)]
    pub id: Option<u64>,
}

impl LogEntry {
    pub fn new(
        event: &str,
        kind: Kind,
        files: &[String],
        task: Option<&str>,
        id: Option<u64>,
    ) -> Self {
        Self {
            time: chrono::Local::now().to_rfc3339(),
            event: event.to_owned(),
            kind: kind.as_str().to_owned(),
            files: files.to_vec(),
            task: task.map(str::to_owned),
            id,
        }
    }
}

/// Appends to the log. A failure is logged and otherwise ignored.
pub fn record(root: &Path, entry: &LogEntry) {
    let path = root.join(LOG_FILE);
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(root)?;
        if fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
            fs::rename(&path, path.with_extension("old.jsonl"))?;
        }
        let line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
        writeln!(file, "{line}")
    };
    if let Err(error) = write() {
        tracing::warn!(%error, "cannot write the security log");
    }
}

/// The newest `limit` entries, newest first.
pub fn recent(root: &Path, limit: usize) -> Vec<LogEntry> {
    let text = fs::read_to_string(root.join(LOG_FILE)).unwrap_or_default();
    let mut entries: Vec<LogEntry> =
        text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    entries.reverse();
    entries.truncate(limit);
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_keeps_the_newest_entries_first_and_skips_damage() {
        let dir = tempfile::tempdir().expect("temp dir");
        for n in 0..5 {
            record(
                dir.path(),
                &LogEntry::new("tamper", Kind::Rules, &[], Some(&format!("t{n}")), Some(n)),
            );
        }
        fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(LOG_FILE))
            .and_then(|mut f| writeln!(f, "not json"))
            .expect("damage");
        let entries = recent(dir.path(), 3);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].task.as_deref(), Some("t4"));
        assert_eq!(entries[2].task.as_deref(), Some("t2"));
        assert!(recent(&dir.path().join("none"), 3).is_empty());
    }

    #[test]
    fn the_watched_list_covers_what_grants_power() {
        let dirs = DataDirs::new(PathBuf::from("data"));
        let list = watched(&dirs, Some(Path::new("config.toml")));
        let kinds: Vec<Kind> = list.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            kinds,
            [
                Kind::Rules,
                Kind::Schedules,
                Kind::Schedules,
                Kind::Schedules,
                Kind::Extensions,
                Kind::Skills,
                Kind::Memory,
                Kind::Memory,
                Kind::Config
            ]
        );
        assert!(list.iter().any(|(_, path)| path.ends_with(followups::FILE)));
        assert!(list.iter().any(|(_, path)| path.ends_with(crate::memory::PROFILE_FILE)));
        assert!(list.iter().any(|(_, path)| path.ends_with(crate::proactive::goals::FILE)));
        assert!(list.iter().any(|(_, path)| path.ends_with(crate::proactive::suggestions::FILE)));
        assert!(list.iter().any(|(_, path)| path.ends_with(crate::proactive::extensions::FILE)));
        assert_eq!(watched(&dirs, None).len(), 8);
    }
}
