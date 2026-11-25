//! The undo record of one job or one desk turn: `undo/<key>.jsonl` in the data directory.
//!
//! Every change a file tool makes is appended before the call returns, with what it takes to
//! reverse it and a fingerprint of the result, so a later change by anyone else is noticed and
//! left alone. What nothing can take back (a shell command, a screen action, an outward call)
//! is listed too, so the owner is told so plainly. Undo walks the record backwards once and
//! appends how each line went.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::held::HeldStore;

pub const DIR: &str = "undo";
/// Files up to this size are compared by content; larger ones by size and time.
const HASH_LIMIT: u64 = 64 * 1024 * 1024;
/// Inside a folder, files up to this size are compared by content.
const DIR_HASH_LIMIT: u64 = 8 * 1024 * 1024;

/// What a file or folder looked like right after a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub size: u64,
    pub digest: String,
}

/// One change and how to take it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    /// Moved or renamed from `from` to `to`.
    Moved { from: String, to: String, after: Fingerprint },
    /// A copy made at `to`.
    Copied { to: String, after: Fingerprint },
    /// A folder made.
    Made { path: String },
    /// Put aside in hold `held`.
    Held { held: String, items: Vec<String> },
    /// A text file written: new (`backup` none) or changed (`backup` keeps the copy before).
    Written {
        path: String,
        #[serde(default)]
        backup: Option<String>,
        after: Fingerprint,
    },
    /// Done by a tool that keeps no undo: a command, a screen action, an outward call.
    Unrecorded { tool: String, what: String },
}

impl Change {
    pub fn reversible(&self) -> bool {
        !matches!(self, Self::Unrecorded { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub at: String,
    #[serde(flatten)]
    pub change: Change,
}

/// How a line went when it was undone: `skipped` holds why it was left alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undone {
    pub undone: u64,
    pub at: String,
    #[serde(default)]
    pub skipped: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Undone(Undone),
    Change(Entry),
}

/// One path in an undo's outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub seq: u64,
    /// `moved`, `copied`, `made`, `held`, `written` or `unrecorded`.
    pub kind: String,
    /// The path it concerns (where it goes back to), or the command.
    pub path: String,
    /// `missing`, `changed`, `occupied`, `not_empty`, `failed` or `not_reversible`.
    #[serde(default)]
    pub reason: Option<String>,
}

/// What an undo did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub undone: Vec<Item>,
    /// Reversible, but left alone: changed since, or its place is taken.
    pub skipped: Vec<Item>,
    /// Nothing could take these back.
    pub not_reversible: Vec<Item>,
}

/// What a record holds, for the report's 되돌리기.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Reversible changes not undone yet.
    pub reversible: usize,
    /// Changes nothing can take back.
    pub unrecorded: usize,
    /// Lines already undone (or tried).
    pub undone: usize,
}

/// The record's file for `key` (a job id, or `desk-<wake>`).
pub fn path_for(data_root: &Path, key: &str) -> PathBuf {
    let name: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect();
    data_root.join(DIR).join(format!("{name}.jsonl"))
}

/// Appends to one record.
#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
    lock: Mutex<()>,
}

impl Journal {
    pub fn new(path: PathBuf) -> Self {
        Self { path, lock: Mutex::new(()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends a change, synced, and returns its number.
    pub fn record(&self, change: Change) -> io::Result<u64> {
        let _one = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let (entries, _) = read(&self.path);
        let seq = entries.last().map_or(1, |entry| entry.seq + 1);
        let entry = Entry { seq, at: chrono::Local::now().to_rfc3339(), change };
        append(&self.path, &Line::Change(entry))?;
        Ok(seq)
    }
}

fn append(path: &Path, line: &Line) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string(line).map_err(io::Error::other)?;
    text.push('\n');
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_data()
}

/// The changes of a record, oldest first, and how each undone one went.
pub fn read(path: &Path) -> (Vec<Entry>, BTreeMap<u64, Undone>) {
    let mut entries = Vec::new();
    let mut undone = BTreeMap::new();
    let Ok(text) = fs::read_to_string(path) else { return (entries, undone) };
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match serde_json::from_str::<Line>(line) {
            Ok(Line::Change(entry)) => entries.push(entry),
            Ok(Line::Undone(line)) => {
                undone.insert(line.undone, line);
            }
            Err(error) => tracing::warn!(%error, "skipping a damaged undo line"),
        }
    }
    (entries, undone)
}

pub fn summary(path: &Path) -> Summary {
    let (entries, undone) = read(path);
    let mut summary = Summary::default();
    for entry in &entries {
        if undone.contains_key(&entry.seq) {
            summary.undone += 1;
        } else if entry.change.reversible() {
            summary.reversible += 1;
        } else {
            summary.unrecorded += 1;
        }
    }
    summary
}

/// Takes back every change of the record not undone yet, newest first. A change made since by
/// anyone else, or a place taken again, is left alone and named.
pub fn undo(path: &Path, held: &HeldStore, by: &str) -> io::Result<Report> {
    let (entries, undone) = read(path);
    let mut report = Report::default();
    for entry in entries.iter().rev().filter(|entry| !undone.contains_key(&entry.seq)) {
        let results = reverse(&entry.change, held, by);
        let skipped = results.iter().find_map(|(_, reason)| reason.clone());
        append(
            path,
            &Line::Undone(Undone {
                undone: entry.seq,
                at: chrono::Local::now().to_rfc3339(),
                skipped,
            }),
        )?;
        let kind = kind_name(&entry.change);
        for (place, reason) in results {
            let item = Item { seq: entry.seq, kind: kind.to_owned(), path: place, reason };
            match item.reason.as_deref() {
                None => report.undone.push(item),
                Some("not_reversible") => report.not_reversible.push(item),
                Some(_) => report.skipped.push(item),
            }
        }
    }
    Ok(report)
}

fn kind_name(change: &Change) -> &'static str {
    match change {
        Change::Moved { .. } => "moved",
        Change::Copied { .. } => "copied",
        Change::Made { .. } => "made",
        Change::Held { .. } => "held",
        Change::Written { .. } => "written",
        Change::Unrecorded { .. } => "unrecorded",
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn unchanged(path: &Path, after: &Fingerprint) -> bool {
    fingerprint(path).is_ok_and(|now| now == *after)
}

/// Reverses one change; one result per path, `None` when it went back.
fn reverse(change: &Change, held: &HeldStore, by: &str) -> Vec<(String, Option<String>)> {
    let reason = |text: &str| Some(text.to_owned());
    match change {
        Change::Moved { from, to, after } => {
            let (from_path, to_path) = (Path::new(from), Path::new(to));
            let outcome = if !exists(to_path) {
                reason("missing")
            } else if !unchanged(to_path, after) {
                reason("changed")
            } else if exists(from_path) {
                reason("occupied")
            } else {
                move_path(to_path, from_path).err().map(|_| "failed".to_owned())
            };
            vec![(from.clone(), outcome)]
        }
        Change::Copied { to, after } => {
            let path = Path::new(to);
            let outcome = if !exists(path) {
                None
            } else if !unchanged(path, after) {
                reason("changed")
            } else {
                match held.hold(&[path.to_path_buf()], by, "undo of a copy") {
                    Ok((_, failed)) if failed.is_empty() => None,
                    _ => reason("failed"),
                }
            };
            vec![(to.clone(), outcome)]
        }
        Change::Made { path } => {
            let folder = Path::new(path);
            let outcome = if !exists(folder) {
                None
            } else if fs::read_dir(folder).is_ok_and(|mut d| d.next().is_some()) {
                reason("not_empty")
            } else {
                fs::remove_dir(folder).err().map(|_| "failed".to_owned())
            };
            vec![(path.clone(), outcome)]
        }
        Change::Held { held: id, items } => match held.restore(id, Some(items)) {
            Ok(restored) => {
                let mut out: Vec<(String, Option<String>)> =
                    restored.into_iter().map(|item| (item.path, item.skipped)).collect();
                // Items already back (restored from the store's own page) count as undone.
                for item in items {
                    if !out.iter().any(|(path, _)| path == item) {
                        out.push((item.clone(), None));
                    }
                }
                out
            }
            Err(_) => items.iter().map(|item| (item.clone(), reason("missing"))).collect(),
        },
        Change::Written { path, backup, after } => {
            let file = Path::new(path);
            let outcome = if !exists(file) {
                reason("missing")
            } else if !unchanged(file, after) {
                reason("changed")
            } else {
                match backup {
                    Some(backup) => fs::copy(backup, file).err().map(|_| "failed".to_owned()),
                    None => match held.hold(&[file.to_path_buf()], by, "undo of a new file") {
                        Ok((_, failed)) if failed.is_empty() => None,
                        _ => reason("failed"),
                    },
                }
            };
            vec![(path.clone(), outcome)]
        }
        Change::Unrecorded { what, .. } => vec![(what.clone(), reason("not_reversible"))],
    }
}

// ----- file system helpers shared with the held store and the file tools -----------------

/// An absolute path with `.` and `..` resolved lexically.
pub fn absolute(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Moves a file or folder; never over something that exists. Across volumes it copies,
/// checks the copy and only then removes the original.
pub fn move_path(from: &Path, to: &Path) -> io::Result<()> {
    if exists(to) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        ));
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if crosses_devices(&error) => {
            copy_path(from, to)?;
            if !same_content(from, to)? {
                let _ = remove_path(to);
                return Err(io::Error::other("the copy did not match the original; nothing moved"));
            }
            remove_path(from)
        }
        Err(error) => Err(error),
    }
}

fn crosses_devices(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::CrossesDevices
        || (cfg!(unix) && error.raw_os_error() == Some(18))
        || (cfg!(windows) && error.raw_os_error() == Some(17))
}

/// Copies a file or a folder with everything in it; never over something that exists.
pub fn copy_path(from: &Path, to: &Path) -> io::Result<()> {
    if exists(to) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        ));
    }
    if fs::metadata(from)?.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_path(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(from, to).map(|_| ())
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Every file under `path` (or `path` itself), relative, with its size, sorted.
fn walk(path: &Path) -> io::Result<Vec<(PathBuf, u64, PathBuf)>> {
    let mut out = Vec::new();
    if !fs::metadata(path)?.is_dir() {
        out.push((PathBuf::new(), fs::metadata(path)?.len(), path.to_path_buf()));
        return Ok(out);
    }
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let full = entry.path();
            let meta = fs::metadata(&full)?;
            let relative = full.strip_prefix(path).unwrap_or(&full).to_path_buf();
            if meta.is_dir() {
                out.push((relative, u64::MAX, full.clone()));
                pending.push(full);
            } else {
                out.push((relative, meta.len(), full));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (left, right) = (walk(a)?, walk(b)?);
    if left.len() != right.len() {
        return Ok(false);
    }
    for ((rel_a, size_a, full_a), (rel_b, size_b, full_b)) in left.iter().zip(&right) {
        if rel_a != rel_b || size_a != size_b {
            return Ok(false);
        }
        if *size_a != u64::MAX
            && *size_a <= HASH_LIMIT
            && sha256_file(full_a)? != sha256_file(full_b)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Total bytes of a file or folder (0 when it cannot be read).
pub fn size_of(path: &Path) -> u64 {
    walk(path).map(|files| files.iter().filter(|f| f.1 != u64::MAX).map(|f| f.1).sum()).unwrap_or(0)
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn modified_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// What a file or folder looks like now: its size, and its content (or, for large files, its
/// time).
pub fn fingerprint(path: &Path) -> io::Result<Fingerprint> {
    let meta = fs::metadata(path)?;
    if !meta.is_dir() {
        let digest = if meta.len() <= HASH_LIMIT {
            sha256_file(path)?
        } else {
            format!("mtime:{}", modified_secs(path))
        };
        return Ok(Fingerprint { size: meta.len(), digest });
    }
    let mut hasher = Sha256::new();
    let mut size = 0;
    for (relative, bytes, full) in walk(path)? {
        let name = relative.to_string_lossy().replace('\\', "/");
        if bytes == u64::MAX {
            hasher.update(format!("d {name}\n").as_bytes());
            continue;
        }
        size += bytes;
        let content = if bytes <= DIR_HASH_LIMIT {
            sha256_file(&full)?
        } else {
            format!("mtime:{}", modified_secs(&full))
        };
        hasher.update(format!("f {name} {bytes} {content}\n").as_bytes());
    }
    Ok(Fingerprint { size, digest: hex(&hasher.finalize()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(journal: &Journal, change: Change) {
        journal.record(change).expect("record");
    }

    #[test]
    fn undo_reverses_newest_first_and_leaves_what_changed_since() {
        let temp = tempfile::tempdir().expect("temp dir");
        let home = temp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        let held = HeldStore::new(&temp.path().join("data"));
        let journal = Journal::new(path_for(&temp.path().join("data"), "job-1"));

        // A folder made, two files moved into it, one copied, one held.
        let folder = home.join("문서");
        fs::create_dir(&folder).expect("mkdir");
        record(&journal, Change::Made { path: folder.display().to_string() });
        for name in ["a.pdf", "b.pdf"] {
            fs::write(home.join(name), name).expect("file");
            move_path(&home.join(name), &folder.join(name)).expect("move");
            let after = fingerprint(&folder.join(name)).expect("fp");
            record(
                &journal,
                Change::Moved {
                    from: home.join(name).display().to_string(),
                    to: folder.join(name).display().to_string(),
                    after,
                },
            );
        }
        fs::write(home.join("c.txt"), "c").expect("file");
        copy_path(&home.join("c.txt"), &home.join("c 사본.txt")).expect("copy");
        let after = fingerprint(&home.join("c 사본.txt")).expect("fp");
        record(
            &journal,
            Change::Copied { to: home.join("c 사본.txt").display().to_string(), after },
        );
        fs::write(home.join("old.zip"), "zip").expect("file");
        let (manifest, _) = held.hold(&[home.join("old.zip")], "job-1", "old").expect("hold");
        record(
            &journal,
            Change::Held {
                held: manifest.id.clone(),
                items: vec![home.join("old.zip").display().to_string()],
            },
        );
        record(&journal, Change::Unrecorded { tool: "shell".into(), what: "echo hi".into() });
        // Someone edits b.pdf after the move.
        fs::write(folder.join("b.pdf"), "edited").expect("edit");

        let before = summary(journal.path());
        assert_eq!((before.reversible, before.unrecorded, before.undone), (5, 1, 0));
        let report = undo(journal.path(), &held, "owner").expect("undo");
        assert_eq!(report.not_reversible.len(), 1);
        assert_eq!(report.skipped.len(), 2, "{report:?}");
        assert!(report.skipped.iter().any(|i| i.reason.as_deref() == Some("changed")));
        assert!(report.skipped.iter().any(|i| i.reason.as_deref() == Some("not_empty")));
        assert!(home.join("a.pdf").exists() && home.join("old.zip").exists());
        assert!(!home.join("c 사본.txt").exists() && home.join("c.txt").exists());
        assert!(folder.join("b.pdf").exists(), "the changed file stays");
        // Undone once: a second undo has nothing left.
        assert_eq!(summary(journal.path()).undone, 6);
        assert_eq!(undo(journal.path(), &held, "owner").expect("again"), Report::default());
    }

    #[test]
    fn a_written_file_goes_back_to_its_backup_or_is_held_when_it_was_new() {
        let temp = tempfile::tempdir().expect("temp dir");
        let held = HeldStore::new(&temp.path().join("data"));
        let journal = Journal::new(path_for(&temp.path().join("data"), "desk-3"));
        let changed = temp.path().join("memo.txt");
        let backup = temp.path().join("0001-memo.txt");
        fs::write(&backup, "before").expect("backup");
        fs::write(&changed, "after").expect("file");
        record(
            &journal,
            Change::Written {
                path: changed.display().to_string(),
                backup: Some(backup.display().to_string()),
                after: fingerprint(&changed).expect("fp"),
            },
        );
        let new = temp.path().join("새 파일.md");
        fs::write(&new, "new").expect("file");
        record(
            &journal,
            Change::Written {
                path: new.display().to_string(),
                backup: None,
                after: fingerprint(&new).expect("fp"),
            },
        );
        let report = undo(journal.path(), &held, "owner").expect("undo");
        assert_eq!(report.undone.len(), 2, "{report:?}");
        assert_eq!(fs::read_to_string(&changed).expect("read"), "before");
        assert!(!new.exists());
        assert_eq!(held.list().len(), 1, "the new file is held, not deleted");
    }

    #[test]
    fn moves_never_overwrite_and_fingerprints_see_content() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (a, b) = (temp.path().join("a"), temp.path().join("b"));
        fs::write(&a, "1").expect("a");
        fs::write(&b, "2").expect("b");
        assert!(move_path(&a, &b).is_err());
        assert_eq!(fs::read_to_string(&b).expect("b"), "2");
        let before = fingerprint(temp.path()).expect("fp");
        fs::write(&a, "3").expect("a");
        assert_ne!(fingerprint(temp.path()).expect("fp"), before);
        assert!(path_for(temp.path(), "../evil").ends_with("___evil.jsonl"));
    }
}
