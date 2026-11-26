//! The journal: `journal/YYYY-MM.jsonl` in the data directory, written by the harness, never by
//! the model. One entry for every finished job, desk turn that changed things, decided card and
//! promise, taken from the run's `report` and the files that changed. `recall` reads it to answer
//! "지난주 보고서 어디 있어?", the daily consolidation reads yesterday's, and the 기억 screen
//! shows it by day.
//!
//! (The change history of promises is a different log, `proactive::journal`.)

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

pub const DIR: &str = "journal";
/// Longest text kept in one field.
const MAX_FIELD_CHARS: usize = 1200;
/// Most list items kept in one field.
const MAX_ITEMS: usize = 40;

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// RFC 3339 with the owner's offset.
    pub at: String,
    /// `job`, `desk`, `decision` or `promise`.
    pub kind: String,
    /// One line: the job's title, the act, the promise.
    pub title: String,
    /// How it ended: `done`, `partial`, `blocked`, `failed`, `approved`, `denied`, `made`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did: Option<String>,
    /// Absolute paths of the files made or changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_verified: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// `D-7`, `F-3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The thread entry it is drawn as, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

impl Entry {
    pub fn new(at: &str, kind: &str, title: &str) -> Self {
        Self {
            at: at.to_owned(),
            kind: kind.to_owned(),
            title: crate::proactive::one_line(title, 300),
            status: None,
            did: None,
            files: Vec::new(),
            evidence: Vec::new(),
            not_verified: Vec::new(),
            pending: Vec::new(),
            job: None,
            id: None,
            seq: None,
        }
    }

    /// The local day it belongs to, `YYYY-MM-DD`.
    pub fn day(&self) -> &str {
        self.at.get(..10).unwrap_or(&self.at)
    }

    /// The entry in a few words, for recall and the consolidation.
    pub fn text(&self) -> String {
        let mut text = self.title.clone();
        if let Some(status) = &self.status {
            text.push_str(&format!(" ({status})"));
        }
        if let Some(did) = self.did.as_deref().filter(|did| !did.trim().is_empty()) {
            text.push_str(&format!(". {did}"));
        }
        if !self.files.is_empty() {
            text.push_str(&format!(". Files: {}", self.files.join(", ")));
        }
        if !self.evidence.is_empty() {
            text.push_str(&format!(". Checked: {}", self.evidence.join("; ")));
        }
        if !self.not_verified.is_empty() {
            text.push_str(&format!(". Not checked: {}", self.not_verified.join("; ")));
        }
        if !self.pending.is_empty() {
            text.push_str(&format!(". Pending: {}", self.pending.join("; ")));
        }
        text
    }
}

fn dir(root: &Path) -> PathBuf {
    root.join(DIR)
}

/// Appends `entry` to its month's file and syncs it. Long fields are shortened first.
pub fn append(root: &Path, entry: &Entry) -> io::Result<()> {
    let mut entry = entry.clone();
    let clip = |text: &str| crate::proactive::block(text, MAX_FIELD_CHARS);
    entry.did = entry.did.as_deref().map(clip);
    for list in [&mut entry.files, &mut entry.evidence, &mut entry.not_verified, &mut entry.pending]
    {
        list.truncate(MAX_ITEMS);
        for item in list.iter_mut() {
            *item = clip(item);
        }
    }
    let month = entry.at.get(..7).filter(|m| m.len() == 7).unwrap_or("unknown").to_owned();
    let path = dir(root).join(format!("{month}.jsonl"));
    fs::create_dir_all(dir(root))?;
    let mut line = serde_json::to_string(&entry).map_err(io::Error::other)?;
    line.push('\n');
    let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line.as_bytes())?;
    file.sync_data()
}

/// Like [`append`]; a failure is logged, never returned: the journal must not stop work.
pub fn record(root: &Path, entry: &Entry) {
    if let Err(error) = append(root, entry) {
        tracing::warn!(%error, "cannot write the journal");
    }
}

/// Every entry, oldest first. Lines that do not parse are skipped.
pub fn read(root: &Path) -> Vec<Entry> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir(root))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("jsonl"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let mut entries: Vec<Entry> = files
        .iter()
        .filter_map(|file| fs::read_to_string(file).ok())
        .flat_map(|text| {
            text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect::<Vec<Entry>>()
        })
        .collect();
    entries.sort_by(|a, b| {
        let at = |e: &Entry| chrono::DateTime::parse_from_rfc3339(&e.at).ok();
        at(a).cmp(&at(b))
    });
    entries
}

/// The days that have entries, newest first, with how many each has.
pub fn days(root: &Path) -> Vec<(String, usize)> {
    let mut days: Vec<(String, usize)> = Vec::new();
    for entry in read(root) {
        match days.iter_mut().find(|(day, _)| day == entry.day()) {
            Some((_, count)) => *count += 1,
            None => days.push((entry.day().to_owned(), 1)),
        }
    }
    days.sort_by(|a, b| b.0.cmp(&a.0));
    days
}

/// The entries of one local day, oldest first.
pub fn of_day(root: &Path, day: &str) -> Vec<Entry> {
    read(root).into_iter().filter(|entry| entry.day() == day).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_go_to_their_month_and_read_back_in_time_order() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut job = Entry::new("2026-11-20T16:10:00+09:00", "job", "11월 보고서 만들기");
        job.status = Some("done".to_owned());
        job.files = vec!["C:\\Users\\kim\\문서\\보고서_11월.docx".to_owned()];
        job.did = Some("거래처별 합계를 정리했어요.".to_owned());
        append(dir.path(), &job).expect("job");
        let promise = Entry::new("2026-10-31T09:00:00+09:00", "promise", "세무사 답장 확인");
        append(dir.path(), &promise).expect("promise");
        // A torn line from a crash is skipped.
        fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(DIR).join("2026-11.jsonl"))
            .and_then(|mut f| f.write_all(b"{\"at\":"))
            .expect("torn");
        let all = read(dir.path());
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].kind, "promise");
        assert!(all[1].text().contains("보고서_11월.docx") && all[1].text().contains("(done)"));
        assert_eq!(days(dir.path()), [("2026-11-20".to_owned(), 1), ("2026-10-31".to_owned(), 1)]);
        assert_eq!(of_day(dir.path(), "2026-11-20")[0].title, "11월 보고서 만들기");
        assert!(dir.path().join(DIR).join("2026-10.jsonl").exists());
    }
}
