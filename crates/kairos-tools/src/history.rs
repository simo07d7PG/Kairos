//! Reading the change history that memory and skill stores keep: the log of
//! who changed what, and the previous versions it points to.

use std::{fs, path::Path};

use serde_json::Value;

use crate::memory::{HISTORY_LOG, HISTORY_OLD_LOG, VERSIONS_DIR};

/// One logged change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// RFC 3339.
    pub time: String,
    /// `user` or `claude`. Entries from before the field existed were all Claude's.
    pub origin: String,
    pub task: Option<String>,
    /// `create`, `str_replace`, `insert`, `delete`, `rename` or `save`.
    pub command: String,
    /// The file (memory, as logged: `/memories/...`) or the skill name.
    pub path: Option<String>,
    pub new_path: Option<String>,
    /// The content before this change, as `versions/<name>`.
    pub version: Option<String>,
}

/// Every logged change, oldest first. A missing or damaged log is empty;
/// damaged lines are skipped.
pub fn read_log(dir: &Path) -> Vec<Entry> {
    [HISTORY_OLD_LOG, HISTORY_LOG]
        .iter()
        .filter_map(|name| fs::read_to_string(dir.join(name)).ok())
        .flat_map(|text| text.lines().filter_map(parse_line).collect::<Vec<_>>())
        .collect()
}

fn parse_line(line: &str) -> Option<Entry> {
    let value: Value = serde_json::from_str(line).ok()?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(Entry {
        time: text("time")?,
        origin: text("origin").unwrap_or_else(|| "claude".to_owned()),
        task: text("task"),
        command: text("command")?,
        path: text("path").or_else(|| text("name")),
        new_path: text("new_path"),
        version: text("previous"),
    })
}

/// The text of a kept version. Only plain file names under `versions/` are
/// read, and only files holding text.
pub fn version_text(dir: &Path, version: &str) -> Option<String> {
    let name = version.strip_prefix(VERSIONS_DIR)?.strip_prefix('/')?;
    if name.is_empty() || name.contains(['/', '\\']) || name == ".." || name == "." {
        return None;
    }
    let path = dir.join(VERSIONS_DIR).join(name);
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_logs_in_order_and_defaults_the_origin() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(
            dir.path().join(HISTORY_OLD_LOG),
            "{\"time\":\"t1\",\"task\":\"a\",\"command\":\"create\",\"path\":\"/memories/x.md\",\"previous\":null}\n",
        )
        .expect("old log");
        fs::write(
            dir.path().join(HISTORY_LOG),
            "not json\n{\"time\":\"t2\",\"origin\":\"user\",\"command\":\"save\",\"name\":\"s\",\"previous\":\"versions/1-000-s\"}\n",
        )
        .expect("log");
        let entries = read_log(dir.path());
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].origin, "claude");
        assert_eq!(entries[0].path.as_deref(), Some("/memories/x.md"));
        assert_eq!(entries[1].origin, "user");
        assert_eq!(entries[1].path.as_deref(), Some("s"));
        assert_eq!(entries[1].version.as_deref(), Some("versions/1-000-s"));
        assert!(read_log(&dir.path().join("none")).is_empty());
    }

    #[test]
    fn versions_are_read_only_from_the_versions_folder() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::create_dir_all(dir.path().join("versions/sub")).expect("dirs");
        fs::write(dir.path().join("versions/ok"), "old text").expect("version");
        fs::write(dir.path().join("secret"), "no").expect("secret");
        assert_eq!(version_text(dir.path(), "versions/ok").as_deref(), Some("old text"));
        for bad in [
            "versions/../secret",
            "versions/sub/x",
            "../secret",
            "secret",
            "versions/",
            "versions/sub",
            "versions/..",
            "versions\\ok",
            "/etc/passwd",
        ] {
            assert_eq!(version_text(dir.path(), bad), None, "{bad}");
        }
    }
}
