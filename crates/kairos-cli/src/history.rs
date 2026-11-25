//! `kairos tasks`: lists recent tasks from their transcripts.

use std::{fmt::Write as _, path::Path};

use kairos_core::agent::{Outcome, Transcript};

use crate::run::first_line;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub started_at: String,
    pub prompt: String,
    pub status: &'static str,
    pub resumable: bool,
    pub turns: u32,
    pub cost_usd: f64,
}

/// Tasks under `workspaces`, newest first.
pub fn list(workspaces: &Path, limit: usize) -> Vec<Entry> {
    let Ok(dirs) = std::fs::read_dir(workspaces) else {
        return Vec::new();
    };
    let mut dirs: Vec<_> = dirs.flatten().map(|dir| dir.path()).filter(|p| p.is_dir()).collect();
    // IDs start with a timestamp, so names sort by age.
    dirs.sort();
    dirs.reverse();
    dirs.iter()
        .filter_map(|dir| {
            let transcript = Transcript::load(dir).ok()?;
            let (status, resumable) = match &transcript.outcome {
                Some(Outcome::Completed { .. }) => ("done", false),
                Some(Outcome::Partial { .. }) => ("partly done", true),
                Some(Outcome::Blocked { .. }) => ("blocked", true),
                Some(Outcome::NeedsConfirmation { .. }) => ("needs confirmation", true),
                Some(Outcome::Refused { .. }) => ("declined", false),
                Some(Outcome::BudgetExceeded { .. }) => ("budget", true),
                Some(Outcome::TurnLimit { .. }) => ("turn limit", true),
                Some(Outcome::Stopped { .. }) => ("stopped", true),
                None => ("unfinished", true),
            };
            Some(Entry {
                id: dir.file_name()?.to_string_lossy().into_owned(),
                started_at: transcript
                    .started_at
                    .chars()
                    .take(16)
                    .collect::<String>()
                    .replace('T', " "),
                prompt: first_line(&transcript.task),
                status,
                resumable,
                turns: transcript.turns,
                cost_usd: transcript.cost_usd,
            })
        })
        .take(limit)
        .collect()
}

pub fn render(entries: &[Entry]) -> String {
    if entries.is_empty() {
        return "No tasks yet. Start one with `kairos run \"...\"`.\n".to_owned();
    }
    let width = entries.iter().map(|e| e.id.len()).max().unwrap_or(0);
    let mut out = String::new();
    for entry in entries {
        let _ = writeln!(
            out,
            "{:<width$}  {}  {:<10}  {:>3} turns  ${:>6.2}  {}",
            entry.id, entry.started_at, entry.status, entry.turns, entry.cost_usd, entry.prompt
        );
    }
    if entries.iter().any(|e| e.resumable) {
        out.push_str("\nContinue an unfinished task with `kairos resume <ID>`.\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, id: &str, outcome: Option<&str>) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).expect("task dir");
        let outcome = outcome.map_or("null".to_owned(), |o| o.to_owned());
        std::fs::write(
            dir.join(Transcript::FILE),
            format!(
                r#"{{"task":"tidy up\nthe folder","model":"m","workdir":"/w","started_at":"2026-11-18T09:30:00+09:00","turns":3,"cost_usd":0.5,"outcome":{outcome},"messages":[]}}"#
            ),
        )
        .expect("write transcript");
    }

    #[test]
    fn lists_newest_first_with_status() {
        let root = tempfile::tempdir().expect("temp dir");
        write(root.path(), "20261118-093000-001", Some(r#"{"kind":"completed","answer":"ok"}"#));
        write(root.path(), "20261118-100000-001", None);
        std::fs::create_dir_all(root.path().join("20261118-110000-001")).expect("dir"); // no transcript

        let entries = list(root.path(), 10);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "20261118-100000-001");
        assert_eq!(entries[0].status, "unfinished");
        assert!(entries[0].resumable);
        assert_eq!(entries[0].prompt, "tidy up");
        assert_eq!(entries[0].started_at, "2026-11-18 09:30");
        assert_eq!(entries[1].status, "done");
        assert!(!entries[1].resumable);

        let text = render(&entries);
        assert!(text.contains("kairos resume <ID>"));
        assert_eq!(list(root.path(), 1).len(), 1);
    }
}
