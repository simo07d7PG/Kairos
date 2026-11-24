//! The change history of schedules, watchers and the backlog: one JSON line
//! per change, outside anything Claude's file tools are pointed at.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde::Serialize;
use serde_json::{Value, json};

use super::Origin;

const DIR: &str = "proactive-history";
/// The log is rotated once it is this big.
const MAX_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone)]
pub struct Journal {
    path: PathBuf,
}

impl Journal {
    /// The log named `name` under the data directory.
    pub fn new(root: &Path, name: &str) -> Self {
        Self { path: root.join(DIR).join(format!("{name}.jsonl")) }
    }

    /// Appends one entry. A failure is logged and otherwise ignored: the
    /// history must never stop a change.
    pub fn record<T: Serialize>(
        &self,
        origin: &Origin,
        action: &str,
        id: &str,
        before: Option<&T>,
        after: Option<&T>,
    ) {
        let entry = json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "origin": origin.who,
            "task": origin.task,
            "action": action,
            "id": id,
            "before": before.and_then(|v| serde_json::to_value(v).ok()),
            "after": after.and_then(|v| serde_json::to_value(v).ok()),
        });
        if let Err(error) = self.append(&entry) {
            tracing::warn!(%error, path = %self.path.display(), "cannot write the history");
        }
    }

    fn append(&self, entry: &Value) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::metadata(&self.path).is_ok_and(|m| m.len() > MAX_BYTES) {
            fs::rename(&self.path, self.path.with_extension("old.jsonl"))?;
        }
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        writeln!(file, "{entry}")
    }

    /// The newest `limit` entries, oldest first.
    pub fn read(&self, limit: usize) -> Vec<Value> {
        let text = fs::read_to_string(&self.path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(limit);
        lines[start..].iter().filter_map(|line| serde_json::from_str(line).ok()).collect()
    }
}
