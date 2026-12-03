//! How Kairos addresses the owner: one word or title he chooses ("대표님" unless he says
//! otherwise). It lives in the config (`[owner] address`), opens every conversation, and the
//! screens use it. He changes it in the settings, or asks Kairos to (`set_address`), which goes
//! through the memory approval policy. Every change is kept in `address-history.jsonl` in the
//! data directory.

use std::{
    fmt, fs,
    io::{self, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};

/// What Kairos calls him until he says otherwise.
pub const DEFAULT: &str = "대표님";
/// The history of changes, one JSON line each, oldest first.
pub const HISTORY: &str = "address-history.jsonl";
/// Longest form of address, in characters: a name and a title, not a sentence.
pub const MAX_CHARS: usize = 20;

/// Why a form of address was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Empty,
    TooLong,
    /// Line breaks, tabs or other control characters.
    Control,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "the form of address is empty",
            Self::TooLong => "the form of address is longer than 20 characters",
            Self::Control => "the form of address has line breaks or control characters",
        })
    }
}

/// The form of address as it is kept: trimmed, short, on one line.
pub fn normalize(text: &str) -> Result<String, Problem> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Problem::Empty);
    }
    if text.chars().any(char::is_control) {
        return Err(Problem::Control);
    }
    if text.chars().count() > MAX_CHARS {
        return Err(Problem::TooLong);
    }
    Ok(text.to_owned())
}

/// Who made a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangedBy {
    /// He did, in the settings or with the undo button.
    Owner,
    /// Kairos did, at his request (`set_address`).
    Kairos,
}

/// One change of the form of address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// RFC 3339.
    pub at: String,
    pub before: String,
    pub after: String,
    pub by: ChangedBy,
    /// The job that made it, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
}

/// Adds a change to the history in `root` (the data directory).
pub fn record(root: &Path, change: &Change) -> io::Result<()> {
    let mut line = serde_json::to_string(change).map_err(io::Error::other)?;
    line.push('\n');
    fs::create_dir_all(root)?;
    let mut file = fs::OpenOptions::new().create(true).append(true).open(root.join(HISTORY))?;
    file.write_all(line.as_bytes())?;
    file.sync_data()
}

/// Every change kept in `root`, oldest first. Lines that cannot be read are skipped.
pub fn history(root: &Path) -> Vec<Change> {
    fs::read_to_string(root.join(HISTORY))
        .map(|text| text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_of_address_is_trimmed_and_kept_short_on_one_line() {
        assert_eq!(normalize("  호영님 ").as_deref(), Ok("호영님"));
        assert_eq!(normalize("Mr. Kim").as_deref(), Ok("Mr. Kim"));
        assert_eq!(normalize("   "), Err(Problem::Empty));
        assert_eq!(normalize("호영\n님"), Err(Problem::Control));
        assert_eq!(normalize(&"가".repeat(MAX_CHARS)).map(|t| t.chars().count()), Ok(MAX_CHARS));
        assert_eq!(normalize(&"가".repeat(MAX_CHARS + 1)), Err(Problem::TooLong));
    }

    #[test]
    fn changes_are_kept_in_order_and_unreadable_lines_are_skipped() {
        let temp = tempfile::tempdir().expect("temp dir");
        assert!(history(temp.path()).is_empty());
        let change = |before: &str, after: &str, by| Change {
            at: "2026-12-03T10:00:00+09:00".to_owned(),
            before: before.to_owned(),
            after: after.to_owned(),
            by,
            job: None,
        };
        record(temp.path(), &change(DEFAULT, "호영님", ChangedBy::Kairos)).expect("record");
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(temp.path().join(HISTORY))
            .expect("open history");
        file.write_all(b"not json\n").expect("write");
        record(temp.path(), &change("호영님", DEFAULT, ChangedBy::Owner)).expect("record");
        let kept = history(temp.path());
        assert_eq!(kept.len(), 2);
        assert_eq!((kept[0].after.as_str(), kept[0].by), ("호영님", ChangedBy::Kairos));
        assert_eq!((kept[1].after.as_str(), kept[1].by), (DEFAULT, ChangedBy::Owner));
    }
}
