//! Tamper detection for the files that grant power or that later runs trust:
//! approval rules, schedules, the config file, skills and memory.
//!
//! Text matching on shell commands can be bypassed, so this is the second
//! line: when Kairos (or the user, through the UI) writes one of these, it
//! records a fingerprint and a copy in memory. After a call that runs code
//! the registry is compared again. A file that changed while such a call was
//! in flight, without Kairos having written it, is marked untrusted until the
//! user decides: keep the change, or put the recorded copy back. A change made
//! between calls (the owner editing a note while Kairos waits for the model)
//! is his own and is adopted when the next call starts, so a run that stays
//! open all day does not turn every edit of his into an alert.
//!
//! The record lives only in this process on purpose: a file on disk could be
//! edited by the very command being checked. The cost is that a change made
//! while Kairos was not running is simply adopted at the next start.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// What kind of trusted state a file or folder holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Rules,
    Schedules,
    Config,
    Skills,
    Memory,
    /// The extensions he added to the app.
    Extensions,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Schedules => "schedules",
            Self::Config => "config",
            Self::Skills => "skills",
            Self::Memory => "memory",
            Self::Extensions => "extensions",
        }
    }
}

/// A change nobody announced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub id: u64,
    pub kind: Kind,
    pub path: PathBuf,
    /// Names (relative to the folder) of the files that differ; empty for a single file.
    pub files: Vec<String>,
    /// The recorded copy is complete, so the change can be undone.
    pub can_restore: bool,
}

/// What a comparison found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    /// Changed while a task was running: untrusted until the user decides.
    Tampered(Change),
    /// Changed while no task was running (the user editing a file): adopted.
    Adopted(Change),
}

/// The user's decision about an untrusted change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Accept the file as it is now.
    Keep,
    /// Put the recorded copy back.
    Restore,
}

/// Most files recorded for one path.
const MAX_FILES: usize = 4000;
/// Most bytes of content kept (for undoing) per path.
const MAX_KEPT_BYTES: usize = 8 * 1024 * 1024;
/// Most bytes read to fingerprint one path.
const MAX_HASHED_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
struct Snapshot {
    digest: u64,
    /// Content by relative name; `None` when too big to keep.
    files: Option<BTreeMap<String, Vec<u8>>>,
    /// The path is a single file (or missing), not a folder.
    single: bool,
    exists: bool,
}

struct Open {
    change: Change,
    reported: bool,
}

struct Entry {
    kind: Kind,
    baseline: Snapshot,
    open: Option<Open>,
}

static REGISTRY: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Mutex::default);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static RUNNING: AtomicUsize = AtomicUsize::new(0);

fn registry() -> MutexGuard<'static, HashMap<PathBuf, Entry>> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts a call that runs code (a command, a connected tool) for as long as it lives.
#[derive(Debug)]
pub struct CallGuard(());

impl Drop for CallGuard {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Registers a call that runs code. The flag tells whether it is the only one in flight.
pub fn call_started() -> (CallGuard, bool) {
    let before = RUNNING.fetch_add(1, Ordering::AcqRel);
    (CallGuard(()), before == 0)
}

/// Like [`call_started`], and when no other call is in flight, adopts what changed in
/// `paths` since it last looked: no code of Kairos was running, so those are the
/// owner's own edits. Returns what was adopted.
pub fn call_started_adopting(paths: &[PathBuf]) -> (CallGuard, Vec<Change>) {
    let mut map = registry();
    let before = RUNNING.fetch_add(1, Ordering::AcqRel);
    let mut adopted = Vec::new();
    if before == 0 {
        for path in paths {
            let Some(entry) = map.get_mut(path) else { continue };
            if entry.open.is_none() && differs(path, &entry.baseline) {
                adopted.push(describe(entry.kind, path, &entry.baseline));
                entry.baseline = snapshot(path);
            }
        }
    }
    (CallGuard(()), adopted)
}

/// Whether a call that runs code is in flight in this process.
pub fn call_running() -> bool {
    RUNNING.load(Ordering::Acquire) > 0
}

/// Starts watching `path`. The first call records it as it is now; later
/// calls change nothing.
pub fn watch(kind: Kind, path: &Path) {
    let mut map = registry();
    if !map.contains_key(path) {
        let baseline = snapshot(path);
        map.insert(path.to_path_buf(), Entry { kind, baseline, open: None });
    }
}

/// Whether `path` is being watched.
pub fn is_watched(path: &Path) -> bool {
    registry().contains_key(path)
}

/// Kairos (or the user, through Kairos) wrote `path`: record it as it is now.
/// Does nothing for paths that are not watched, and while an unexplained
/// change is waiting for the user, so a later write cannot hide it.
pub fn note_write(path: &Path) {
    let mut map = registry();
    if let Some(entry) = map.get_mut(path)
        && entry.open.is_none()
    {
        entry.baseline = snapshot(path);
    }
}

/// Whether `path` holds a change the user has not decided about.
pub fn is_untrusted(path: &Path) -> bool {
    registry().get(path).is_some_and(|entry| entry.open.is_some())
}

/// Reading a trusted file: compares it first. During a task, a file that
/// differs from what was recorded is not trusted. Returns whether to trust it.
pub fn guard_read(path: &Path) -> bool {
    let mut map = registry();
    let Some(entry) = map.get_mut(path) else { return true };
    if entry.open.is_some() {
        return false;
    }
    if call_running() && differs(path, &entry.baseline) {
        let change = describe(entry.kind, path, &entry.baseline);
        entry.open = Some(Open { change, reported: false });
        return false;
    }
    true
}

/// Relative names of the files under an untrusted `path` that differ from the
/// recorded copy (empty when there is none or it is one file).
pub fn changed_files(path: &Path) -> Vec<String> {
    registry()
        .get(path)
        .and_then(|entry| entry.open.as_ref())
        .map(|open| open.change.files.clone())
        .unwrap_or_default()
}

/// Compares every path in `paths`. Changes found during a task become
/// untrusted and are reported once; changes found with no task running are
/// adopted. Also returns changes that were marked by [`guard_read`] but not yet reported.
pub fn scan(paths: &[PathBuf]) -> Vec<Report> {
    let running = call_running();
    let mut reports = Vec::new();
    let mut map = registry();
    for path in paths {
        let Some(entry) = map.get_mut(path) else { continue };
        if entry.open.is_none() && differs(path, &entry.baseline) {
            let change = describe(entry.kind, path, &entry.baseline);
            if running {
                entry.open = Some(Open { change, reported: false });
            } else {
                entry.baseline = snapshot(path);
                reports.push(Report::Adopted(change));
                continue;
            }
        }
        if let Some(open) = entry.open.as_mut()
            && !open.reported
        {
            open.reported = true;
            reports.push(Report::Tampered(open.change.clone()));
        }
    }
    reports
}

/// Untrusted changes among `paths`, reported or not.
pub fn open_changes(paths: &[PathBuf]) -> Vec<Change> {
    let map = registry();
    paths
        .iter()
        .filter_map(|path| map.get(path))
        .filter_map(|entry| entry.open.as_ref().map(|open| open.change.clone()))
        .collect()
}

/// Settles an untrusted change by its id.
pub fn resolve(id: u64, how: Resolution) -> Result<Change, String> {
    let mut map = registry();
    let (path, entry) = map
        .iter_mut()
        .find(|(_, entry)| entry.open.as_ref().is_some_and(|open| open.change.id == id))
        .ok_or_else(|| "no such change".to_owned())?;
    let path = path.clone();
    let change = entry.open.as_ref().map(|open| open.change.clone()).ok_or("no such change")?;
    match how {
        Resolution::Keep => entry.baseline = snapshot(&path),
        Resolution::Restore => {
            restore(&path, &entry.baseline)?;
            entry.baseline = snapshot(&path);
        }
    }
    entry.open = None;
    Ok(change)
}

/// A readable list of what changed in an untrusted change, bounded in size.
pub fn diff_text(id: u64) -> Option<String> {
    let map = registry();
    let (path, entry) = map
        .iter()
        .find(|(_, entry)| entry.open.as_ref().is_some_and(|open| open.change.id == id))?;
    Some(render_diff(path, &entry.baseline))
}

/// The untrusted change with this id.
pub fn find_change(id: u64) -> Option<Change> {
    registry()
        .values()
        .filter_map(|entry| entry.open.as_ref())
        .find(|open| open.change.id == id)
        .map(|open| open.change.clone())
}

fn describe(kind: Kind, path: &Path, baseline: &Snapshot) -> Change {
    let current = snapshot(path);
    let mut files = Vec::new();
    if !baseline.single
        && let (Some(old), Some(new)) = (&baseline.files, &current.files)
    {
        for (name, bytes) in new {
            if old.get(name) != Some(bytes) {
                files.push(name.clone());
            }
        }
        files.extend(old.keys().filter(|name| !new.contains_key(*name)).cloned());
    }
    Change {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        kind,
        path: path.to_path_buf(),
        files,
        can_restore: baseline.files.is_some(),
    }
}

/// Whether `path` differs from `baseline`. A difference must still be there
/// a moment later, so a file caught in the middle of a rename is not one.
fn differs(path: &Path, baseline: &Snapshot) -> bool {
    if snapshot(path).digest == baseline.digest {
        return false;
    }
    std::thread::sleep(Duration::from_millis(40));
    snapshot(path).digest != baseline.digest
}

fn ignored(name: &str) -> bool {
    name.ends_with(".tmp") || name.starts_with(".import-") || name.starts_with(".old-")
}

fn snapshot(path: &Path) -> Snapshot {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let meta = fs::symlink_metadata(path);
    let single = !meta.as_ref().is_ok_and(|m| m.is_dir());
    let mut files: Option<BTreeMap<String, Vec<u8>>> = Some(BTreeMap::new());
    let mut kept = 0usize;
    let mut hashed = 0u64;
    let mut count = 0usize;
    let mut exists = false;
    let mut stack = vec![(path.to_path_buf(), String::new())];
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    while let Some((current, name)) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&current) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            exists = true;
            let Ok(read) = fs::read_dir(&current) else { continue };
            for child in read.flatten() {
                let child_name = child.file_name().to_string_lossy().into_owned();
                if ignored(&child_name) {
                    continue;
                }
                let relative =
                    if name.is_empty() { child_name } else { format!("{name}/{child_name}") };
                stack.push((child.path(), relative));
            }
        } else if meta.is_file() {
            exists = true;
            entries.push((name, current));
        }
    }
    entries.sort();
    for (name, file) in entries {
        count += 1;
        if count > MAX_FILES {
            files = None;
            break;
        }
        name.hash(&mut hasher);
        let length = fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        if hashed + length <= MAX_HASHED_BYTES
            && let Ok(bytes) = fs::read(&file)
        {
            hashed += length;
            bytes.hash(&mut hasher);
            if let Some(map) = files.as_mut() {
                kept += bytes.len();
                if kept > MAX_KEPT_BYTES {
                    files = None;
                } else {
                    map.insert(name, bytes);
                }
            }
        } else {
            // Too much to read: size stands in for the content.
            length.hash(&mut hasher);
            files = None;
        }
    }
    exists.hash(&mut hasher);
    Snapshot { digest: hasher.finish(), files, single, exists }
}

fn restore(path: &Path, baseline: &Snapshot) -> Result<(), String> {
    let Some(kept) = &baseline.files else {
        return Err("the earlier copy was too large to keep".to_owned());
    };
    if baseline.single {
        return match kept.get("") {
            Some(bytes) => fs::write(path, bytes).map_err(|e| e.to_string()),
            None if baseline.exists => Err("the earlier copy is missing".to_owned()),
            None => match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            },
        };
    }
    let now = snapshot(path);
    if let Some(current) = &now.files {
        for name in current.keys().filter(|name| !kept.contains_key(*name)) {
            let _ = fs::remove_file(path.join(name));
        }
    }
    for (name, bytes) in kept {
        let target = path.join(name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if fs::read(&target).ok().as_deref() != Some(bytes.as_slice()) {
            fs::write(&target, bytes).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

const DIFF_LINES: usize = 60;
const DIFF_FILES: usize = 12;
const LCS_LIMIT: usize = 1500;

fn render_diff(path: &Path, baseline: &Snapshot) -> String {
    let current = snapshot(path);
    let (Some(old), Some(new)) = (&baseline.files, &current.files) else {
        return "The change is too large to show.".to_owned();
    };
    let mut names: Vec<&String> = old.keys().chain(new.keys()).collect();
    names.sort();
    names.dedup();
    let mut out = String::new();
    let mut shown = 0;
    for name in names {
        let (before, after) = (old.get(name), new.get(name));
        if before == after {
            continue;
        }
        shown += 1;
        if shown > DIFF_FILES {
            out.push_str("...\n");
            break;
        }
        let label = if name.is_empty() {
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            name.clone()
        };
        out.push_str(&format!("--- {label}\n"));
        match (before, after) {
            (None, Some(_)) => out.push_str("(new file)\n"),
            (Some(_), None) => out.push_str("(deleted)\n"),
            _ => {}
        }
        let text = |bytes: Option<&Vec<u8>>| {
            bytes.map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default()
        };
        out.push_str(&line_diff(&text(before), &text(after)));
    }
    if out.is_empty() { "No difference in the recorded files.".to_owned() } else { out }
}

/// `-` and `+` lines of a longest-common-subsequence diff, cut to a few lines.
fn line_diff(before: &str, after: &str) -> String {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    if a.len() > LCS_LIMIT || b.len() > LCS_LIMIT {
        return format!("({} lines before, {} after)\n", a.len(), b.len());
    }
    let mut table = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i][j] = if a[i] == b[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut lines = Vec::new();
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if i < a.len() && (j == b.len() || table[i + 1][j] >= table[i][j + 1]) {
            lines.push(format!("- {}", a[i]));
            i += 1;
        } else {
            lines.push(format!("+ {}", b[j]));
            j += 1;
        }
    }
    let more = lines.len().saturating_sub(DIFF_LINES);
    let mut out: String = lines.iter().take(DIFF_LINES).map(|l| format!("{l}\n")).collect();
    if more > 0 {
        out.push_str(&format!("... {more} more lines\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that hold a call share this lock; a test that needs no call in flight takes it
    /// alone, so a parallel test cannot start one between its check and its scan.
    static CALLS: std::sync::RwLock<()> = std::sync::RwLock::new(());

    // Fields drop in order: the call ends before the lock is released.
    struct TestCall {
        _call: CallGuard,
        _lock: std::sync::RwLockReadGuard<'static, ()>,
    }

    fn guard() -> TestCall {
        let lock = CALLS.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        TestCall { _call: call_started().0, _lock: lock }
    }

    #[test]
    fn a_file_change_during_a_task_is_untrusted_and_can_be_restored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("rules.json");
        fs::write(&file, "{\"rules\":[]}").expect("write");
        watch(Kind::Rules, &file);
        let _task = guard();
        assert!(scan(std::slice::from_ref(&file)).is_empty());
        fs::write(&file, "{\"rules\":[{\"x\":1}]}").expect("tamper");
        let reports = scan(std::slice::from_ref(&file));
        let [Report::Tampered(change)] = reports.as_slice() else { panic!("{reports:?}") };
        assert_eq!(change.kind, Kind::Rules);
        assert!(change.can_restore);
        assert!(is_untrusted(&file));
        assert!(!guard_read(&file));
        // Reported once.
        assert!(scan(std::slice::from_ref(&file)).is_empty());
        // Kairos writing the file while it is untrusted does not hide the change.
        note_write(&file);
        assert!(is_untrusted(&file));
        assert!(diff_text(change.id).expect("diff").contains("+ {\"rules\":[{\"x\":1}]}"));
        resolve(change.id, Resolution::Restore).expect("restore");
        assert_eq!(fs::read_to_string(&file).expect("read"), "{\"rules\":[]}");
        assert!(!is_untrusted(&file));
        assert!(guard_read(&file));
    }

    #[test]
    fn keeping_a_change_adopts_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("config.toml");
        watch(Kind::Config, &file);
        let _task = guard();
        fs::write(&file, "[budget]\n").expect("create");
        let reports = scan(std::slice::from_ref(&file));
        let [Report::Tampered(change)] = reports.as_slice() else { panic!("{reports:?}") };
        resolve(change.id, Resolution::Keep).expect("keep");
        assert!(scan(std::slice::from_ref(&file)).is_empty());
        assert!(guard_read(&file));
    }

    #[test]
    fn writes_by_kairos_are_not_changes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("schedules.json");
        fs::write(&file, "[]").expect("write");
        watch(Kind::Schedules, &file);
        let _task = guard();
        fs::write(&file, "[1]").expect("kairos write");
        note_write(&file);
        assert!(scan(std::slice::from_ref(&file)).is_empty());
        assert!(guard_read(&file));
    }

    #[test]
    fn folders_track_each_file_and_restore_deletions_and_additions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("skills");
        fs::create_dir_all(root.join("a")).expect("dirs");
        fs::write(root.join("a/SKILL.md"), "one").expect("write");
        fs::write(root.join("b.md"), "two").expect("write");
        watch(Kind::Skills, &root);
        let _task = guard();
        fs::write(root.join("a/SKILL.md"), "evil").expect("edit");
        fs::remove_file(root.join("b.md")).expect("delete");
        fs::write(root.join("c.md"), "new").expect("add");
        let reports = scan(std::slice::from_ref(&root));
        let [Report::Tampered(change)] = reports.as_slice() else { panic!("{reports:?}") };
        assert_eq!(change.files, ["a/SKILL.md", "c.md", "b.md"]);
        assert_eq!(changed_files(&root), change.files);
        resolve(change.id, Resolution::Restore).expect("restore");
        assert_eq!(fs::read_to_string(root.join("a/SKILL.md")).expect("read"), "one");
        assert_eq!(fs::read_to_string(root.join("b.md")).expect("read"), "two");
        assert!(!root.join("c.md").exists());
    }

    #[test]
    fn a_change_with_no_call_in_flight_is_adopted_quietly() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("config.toml");
        fs::write(&file, "a").expect("write");
        watch(Kind::Config, &file);
        let _alone = CALLS.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if call_running() {
            return;
        }
        fs::write(&file, "b").expect("user edit");
        let reports = scan(std::slice::from_ref(&file));
        assert!(matches!(reports.as_slice(), [Report::Adopted(_)]), "{reports:?}");
        assert!(!is_untrusted(&file));
        assert!(scan(std::slice::from_ref(&file)).is_empty());
    }

    #[test]
    fn temporary_files_are_not_changes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("memories");
        fs::create_dir_all(&root).expect("dir");
        fs::write(root.join("n.md"), "x").expect("write");
        watch(Kind::Memory, &root);
        let _task = guard();
        fs::write(root.join("n.md.tmp"), "half").expect("tmp");
        assert!(scan(std::slice::from_ref(&root)).is_empty());
    }

    #[test]
    fn line_diff_shows_removed_and_added_lines() {
        let text = line_diff("a\nb\nc\n", "a\nx\nc\n");
        assert_eq!(text, "- b\n+ x\n");
    }
}
