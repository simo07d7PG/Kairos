//! Watchers, configured by the user in the settings.
//!
//! * A **folder watcher** looks at a folder (and an optional glob) at each
//!   heartbeat tick and reports new or changed files. The scan is bounded,
//!   never follows links, and its state is stored so a restart does not report
//!   the same files again. The first scan only records what is there.
//! * A **check** is a prompt run on an interval as a read-only task that stays
//!   quiet unless it finds something. Its timing works like a schedule's.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use super::{
    Origin, StoreError, block,
    journal::Journal,
    new_id, one_line, read_json,
    schedule::{Due, MIN_INTERVAL_MINUTES, Rule, RuleError, Timing, due},
    schedules::MAX_PROMPT_CHARS,
    with_lock, write_json,
};

pub const FILE: &str = "watchers.json";
const STATE_DIR: &str = "watcher-state";
pub const MAX_WATCHERS: usize = 20;
pub const MAX_NAME_CHARS: usize = 60;
/// Quiet runs kept per check, at most.
pub const MAX_KEEP_RUNS: u32 = 50;
pub const DEFAULT_KEEP_RUNS: u32 = 10;

/// Limits of one folder scan.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_files: usize,
    pub max_depth: usize,
    pub max_time: Duration,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self { max_files: 5000, max_depth: 4, max_time: Duration::from_secs(2) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WatchKind {
    Folder {
        path: String,
        /// Only files whose name (or relative path) matches, e.g. `*.pdf`.
        #[serde(default)]
        glob: Option<String>,
    },
    Check {
        prompt: String,
        every_minutes: u32,
        /// Counted from here (RFC 3339; set when saved).
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Watcher {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(flatten)]
    pub watch: WatchKind,
    /// Quiet runs of a check that are kept.
    #[serde(default = "default_keep")]
    pub keep_runs: u32,
    pub created_at: String,
    pub updated_at: String,
    /// Checks: occurrences up to here are done.
    pub anchor_at: String,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub last_task_id: Option<String>,
    /// Folders: when the folder was last looked at.
    #[serde(default)]
    pub last_scan_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Folders: the last scan hit a limit and saw only part of the folder.
    #[serde(default)]
    pub partial: bool,
}

fn default_keep() -> u32 {
    DEFAULT_KEEP_RUNS
}

impl Watcher {
    fn check_rule(&self) -> Option<Rule> {
        match &self.watch {
            WatchKind::Check { every_minutes, anchor, .. } => {
                Some(Rule::Interval { minutes: *every_minutes, anchor: anchor.clone() })
            }
            WatchKind::Folder { .. } => None,
        }
    }

    pub fn anchor(&self) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(&self.anchor_at)
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
    }

    /// For a check: whether to run it now. Missed runs never catch up; a
    /// check that was due while the app was off simply runs at the next one.
    pub fn due<Tz: TimeZone>(&self, now: DateTime<Utc>, tz: &Tz) -> Result<Due, RuleError> {
        let Some(rule) = self.check_rule() else { return Ok(Due::Idle) };
        due(
            &Timing {
                rule: &rule,
                enabled: self.enabled,
                catch_up: true,
                anchor: self.anchor(),
                pending: self.pending,
            },
            now,
            tz,
        )
    }

    pub fn next_run<Tz: TimeZone>(&self, tz: &Tz) -> Option<DateTime<Utc>> {
        if !self.enabled {
            return None;
        }
        self.check_rule()?.next_after(self.anchor(), tz).ok().flatten()
    }
}

/// What the user gives to create a watcher.
#[derive(Debug, Clone, PartialEq)]
pub struct WatcherSpec {
    pub name: String,
    pub enabled: bool,
    pub watch: WatchKind,
    pub keep_runs: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct WatcherPatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub watch: Option<WatchKind>,
    pub keep_runs: Option<u32>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    items: Vec<Watcher>,
}

#[derive(Debug, Clone)]
pub struct WatcherStore {
    root: PathBuf,
    path: PathBuf,
    journal: Journal,
}

fn clean_watch(watch: WatchKind, now: DateTime<Utc>) -> Result<WatchKind, StoreError> {
    Ok(match watch {
        WatchKind::Folder { path, glob } => {
            let path = path.trim().to_owned();
            if path.is_empty() || path.chars().count() > 500 {
                return Err(StoreError::Invalid("choose a folder to watch".to_owned()));
            }
            let glob = glob.map(|g| g.trim().to_owned()).filter(|g| !g.is_empty());
            if glob.as_ref().is_some_and(|g| g.chars().count() > 100) {
                return Err(StoreError::Invalid("the file pattern is too long".to_owned()));
            }
            WatchKind::Folder { path, glob }
        }
        WatchKind::Check { prompt, every_minutes, anchor, project_id, workdir } => {
            let prompt = prompt.trim().to_owned();
            if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
                return Err(StoreError::Invalid("the prompt must not be empty".to_owned()));
            }
            if every_minutes < MIN_INTERVAL_MINUTES {
                return Err(StoreError::Invalid(RuleError::IntervalTooShort.to_string()));
            }
            if every_minutes > super::schedule::MAX_INTERVAL_MINUTES {
                return Err(StoreError::Invalid(RuleError::IntervalTooLong.to_string()));
            }
            WatchKind::Check {
                prompt: block(&prompt, MAX_PROMPT_CHARS),
                every_minutes,
                anchor: anchor.or_else(|| Some(now.to_rfc3339())),
                project_id: project_id.filter(|p| !p.is_empty()),
                workdir: workdir.map(|w| w.trim().to_owned()).filter(|w| !w.is_empty()),
            }
        }
    })
}

impl WatcherStore {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            path: root.join(FILE),
            journal: Journal::new(root, "watchers"),
        }
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    pub fn list(&self) -> Vec<Watcher> {
        with_lock(&self.path, || read_json::<Stored>(&self.path).items)
    }

    pub fn get(&self, id: &str) -> Option<Watcher> {
        self.list().into_iter().find(|w| w.id == id)
    }

    fn modify<T>(
        &self,
        change: impl FnOnce(&mut Vec<Watcher>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        with_lock(&self.path, || {
            let mut stored = read_json::<Stored>(&self.path);
            let out = change(&mut stored.items)?;
            write_json(&self.path, &stored)?;
            Ok(out)
        })
    }

    pub fn create(
        &self,
        spec: WatcherSpec,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Watcher, StoreError> {
        let watch = clean_watch(spec.watch, now)?;
        let name = one_line(&spec.name, MAX_NAME_CHARS);
        if name.is_empty() {
            return Err(StoreError::Invalid("the name must not be empty".to_owned()));
        }
        let keep_runs = spec.keep_runs.unwrap_or(DEFAULT_KEEP_RUNS).clamp(1, MAX_KEEP_RUNS);
        let created = self.modify(|items| {
            if items.len() >= MAX_WATCHERS {
                return Err(StoreError::Limit(format!("at most {MAX_WATCHERS} watchers")));
            }
            let stamp = now.to_rfc3339();
            let watcher = Watcher {
                id: new_id("w", now, |id| items.iter().any(|w| w.id == id)),
                name,
                enabled: spec.enabled,
                watch,
                keep_runs,
                created_at: stamp.clone(),
                updated_at: stamp.clone(),
                anchor_at: stamp,
                pending: false,
                last_run_at: None,
                last_task_id: None,
                last_scan_at: None,
                last_error: None,
                partial: false,
            };
            items.push(watcher.clone());
            Ok(watcher)
        })?;
        self.journal.record(origin, "create", &created.id, None::<&Watcher>, Some(&created));
        Ok(created)
    }

    pub fn update(
        &self,
        id: &str,
        patch: WatcherPatch,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Watcher, StoreError> {
        let (before, after) = self.modify(|items| {
            let watcher = items.iter_mut().find(|w| w.id == id).ok_or(StoreError::NotFound)?;
            let before = watcher.clone();
            let mut next = before.clone();
            if let Some(name) = &patch.name {
                let name = one_line(name, MAX_NAME_CHARS);
                if name.is_empty() {
                    return Err(StoreError::Invalid("the name must not be empty".to_owned()));
                }
                next.name = name;
            }
            if let Some(keep) = patch.keep_runs {
                next.keep_runs = keep.clamp(1, MAX_KEEP_RUNS);
            }
            let mut restart = false;
            if let Some(watch) = patch.watch.clone() {
                if std::mem::discriminant(&watch) != std::mem::discriminant(&next.watch) {
                    return Err(StoreError::Invalid("a watcher's kind cannot change".to_owned()));
                }
                let watch = clean_watch(watch, now)?;
                restart = watch != next.watch;
                next.watch = watch;
            }
            if let Some(enabled) = patch.enabled
                && enabled != next.enabled
            {
                next.enabled = enabled;
                restart |= enabled;
            }
            if restart {
                next.anchor_at = now.to_rfc3339();
                next.pending = false;
            }
            next.updated_at = now.to_rfc3339();
            *watcher = next.clone();
            Ok((before, next))
        })?;
        // A different folder is a different baseline.
        if before.watch != after.watch {
            self.clear_state(id);
        }
        self.journal.record(origin, "update", id, Some(&before), Some(&after));
        Ok(after)
    }

    pub fn delete(&self, id: &str, origin: &Origin) -> Result<(), StoreError> {
        let before = self.modify(|items| {
            let at = items.iter().position(|w| w.id == id).ok_or(StoreError::NotFound)?;
            Ok(items.remove(at))
        })?;
        self.clear_state(id);
        self.journal.record(origin, "delete", id, Some(&before), None::<&Watcher>);
        Ok(())
    }

    /// Like [`ScheduleStore::advance`](super::schedules::ScheduleStore::advance).
    pub fn advance(&self, id: &str, at: DateTime<Utc>) -> Result<(), StoreError> {
        self.modify(|items| {
            let watcher = items.iter_mut().find(|w| w.id == id).ok_or(StoreError::NotFound)?;
            if at > watcher.anchor() {
                watcher.anchor_at = at.to_rfc3339();
            }
            watcher.pending = false;
            Ok(())
        })
    }

    pub fn mark_pending(&self, id: &str) -> Result<(), StoreError> {
        self.modify(|items| {
            let watcher = items.iter_mut().find(|w| w.id == id).ok_or(StoreError::NotFound)?;
            watcher.pending = true;
            Ok(())
        })
    }

    pub fn record_run(
        &self,
        id: &str,
        now: DateTime<Utc>,
        result: Result<&str, &str>,
    ) -> Result<(), StoreError> {
        self.modify(|items| {
            let watcher = items.iter_mut().find(|w| w.id == id).ok_or(StoreError::NotFound)?;
            watcher.pending = false;
            watcher.last_run_at = Some(now.to_rfc3339());
            match result {
                Ok(task) => {
                    watcher.last_task_id = Some(task.to_owned());
                    watcher.last_error = None;
                }
                Err(message) => watcher.last_error = Some(one_line(message, 300)),
            }
            Ok(())
        })
    }

    fn state_path(&self, id: &str) -> PathBuf {
        self.root.join(STATE_DIR).join(format!("{id}.json"))
    }

    fn clear_state(&self, id: &str) {
        let _ = fs::remove_file(self.state_path(id));
    }

    /// Looks at a folder watcher's folder and reports what is new or changed
    /// since the last scan. The first scan reports nothing. The new state is
    /// saved before this returns, so the same files are reported once.
    pub fn scan(
        &self,
        id: &str,
        now: DateTime<Utc>,
        limits: ScanLimits,
    ) -> Result<Option<FolderChanges>, StoreError> {
        let watcher = self.get(id).ok_or(StoreError::NotFound)?;
        let WatchKind::Folder { path, glob } = &watcher.watch else { return Ok(None) };
        let scanned = scan_folder(Path::new(path), glob.as_deref(), limits);
        let state_path = self.state_path(id);
        let mut changes = None;
        let mut error = scanned.error.clone();
        if scanned.error.is_none() {
            let before: FolderState = read_json(&state_path);
            if before.baselined {
                changes = Some(diff(&before.files, &scanned.files));
            } else {
                changes = Some(FolderChanges::default());
            }
            let state = FolderState { baselined: true, files: scanned.files.clone() };
            if let Err(e) = with_lock(&state_path, || write_json(&state_path, &state)) {
                error = Some(format!("cannot save the folder state: {e}"));
            }
        }
        let partial = scanned.truncated;
        self.modify(|items| {
            if let Some(w) = items.iter_mut().find(|w| w.id == id) {
                w.last_scan_at = Some(now.to_rfc3339());
                w.last_error = error.clone();
                w.partial = partial;
            }
            Ok(())
        })?;
        Ok(changes)
    }
}

/// What changed in a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderChanges {
    pub new: Vec<String>,
    pub changed: Vec<String>,
}

impl FolderChanges {
    pub fn is_empty(&self) -> bool {
        self.new.is_empty() && self.changed.is_empty()
    }
}

/// Size and modification time (seconds) of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub size: u64,
    pub modified: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FolderState {
    #[serde(default)]
    baselined: bool,
    #[serde(default)]
    files: BTreeMap<String, Signature>,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub files: BTreeMap<String, Signature>,
    /// A limit stopped the scan before it saw everything.
    pub truncated: bool,
    pub error: Option<String>,
}

/// Whether `entry` is a link or junction, which a scan never follows.
fn is_link(entry: &fs::DirEntry) -> bool {
    let Ok(kind) = entry.file_type() else { return true };
    kind.is_symlink() || is_reparse_point(entry)
}

#[cfg(windows)]
fn is_reparse_point(entry: &fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    entry.metadata().is_ok_and(|m| m.file_attributes() & REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_reparse_point(_entry: &fs::DirEntry) -> bool {
    false
}

/// Lists the files under `root` (relative names with `/`), within `limits`.
pub fn scan_folder(root: &Path, glob: Option<&str>, limits: ScanLimits) -> Scan {
    let mut scan = Scan::default();
    if !root.is_dir() {
        scan.error = Some("the folder does not exist or cannot be read".to_owned());
        return scan;
    }
    let started = Instant::now();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    'walk: while let Some((dir, prefix, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if started.elapsed() > limits.max_time {
                scan.truncated = true;
                break 'walk;
            }
            if is_link(&entry) {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative =
                if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if kind.is_dir() {
                if depth < limits.max_depth {
                    stack.push((entry.path(), relative, depth + 1));
                } else {
                    scan.truncated = true;
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            if let Some(pattern) = glob {
                let target = if pattern.contains('/') { relative.as_str() } else { name.as_str() };
                if !glob_match(pattern, target) {
                    continue;
                }
            }
            if scan.files.len() >= limits.max_files {
                scan.truncated = true;
                break 'walk;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                .unwrap_or_else(|| {
                    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
                });
            scan.files.insert(relative, Signature { size: meta.len(), modified });
        }
    }
    scan
}

/// New and changed files between two scans (removed files are ignored).
pub fn diff(
    before: &BTreeMap<String, Signature>,
    now: &BTreeMap<String, Signature>,
) -> FolderChanges {
    let mut changes = FolderChanges::default();
    for (name, signature) in now {
        match before.get(name) {
            None => changes.new.push(name.clone()),
            Some(old) if old != signature => changes.changed.push(name.clone()),
            Some(_) => {}
        }
    }
    changes
}

/// `*` matches any run of characters except `/`, `**` any run including `/`, `?` one
/// character. Case is ignored.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let text: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => {
                let deep = p.get(1) == Some(&'*');
                let rest = if deep { &p[2..] } else { &p[1..] };
                (0..=t.len())
                    .any(|used| go(rest, &t[used..]) && (deep || !t[..used].contains(&'/')))
            }
            Some('?') => t.first().is_some_and(|c| *c != '/') && go(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && go(&p[1..], &t[1..]),
        }
    }
    go(&pattern, &text)
}

#[cfg(test)]
mod tests {
    use chrono::Duration as Span;

    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-24T00:00:00Z").expect("time").with_timezone(&Utc)
    }

    fn folder(path: &Path, glob: Option<&str>) -> WatcherSpec {
        WatcherSpec {
            name: "Downloads".to_owned(),
            enabled: true,
            watch: WatchKind::Folder {
                path: path.display().to_string(),
                glob: glob.map(str::to_owned),
            },
            keep_runs: None,
        }
    }

    fn check(minutes: u32) -> WatcherSpec {
        WatcherSpec {
            name: "Inbox".to_owned(),
            enabled: true,
            watch: WatchKind::Check {
                prompt: "Check my inbox".to_owned(),
                every_minutes: minutes,
                anchor: None,
                project_id: None,
                workdir: None,
            },
            keep_runs: None,
        }
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.pdf", "Report.PDF"));
        assert!(!glob_match("*.pdf", "report.pdfx"));
        assert!(glob_match("report-??.txt", "report-01.txt"));
        assert!(!glob_match("*.txt", "dir/a.txt"));
        assert!(glob_match("**/*.txt", "dir/sub/a.txt"));
        assert!(glob_match("docs/*.md", "docs/a.md"));
        assert!(glob_match("*", "anything"));
    }

    #[test]
    fn folder_changes_are_reported_once_across_restarts() {
        let root = tempfile::tempdir().expect("data");
        let watched = tempfile::tempdir().expect("watched");
        fs::write(watched.path().join("old.txt"), "old").expect("write");
        let store = WatcherStore::new(root.path());
        let made =
            store.create(folder(watched.path(), None), &Origin::user(), now()).expect("created");
        let limits = ScanLimits::default();
        // The first scan only records what is there.
        let first = store.scan(&made.id, now(), limits).expect("scan").expect("folder");
        assert!(first.is_empty());
        fs::write(watched.path().join("new.txt"), "hello").expect("write");
        fs::create_dir(watched.path().join("sub")).expect("dir");
        fs::write(watched.path().join("sub/deep.txt"), "x").expect("write");
        // A new handle, as after a restart, still knows the baseline.
        let restarted = WatcherStore::new(root.path());
        let second = restarted.scan(&made.id, now(), limits).expect("scan").expect("folder");
        assert_eq!(second.new, ["new.txt", "sub/deep.txt"]);
        assert!(second.changed.is_empty());
        let third = restarted.scan(&made.id, now(), limits).expect("scan").expect("folder");
        assert!(third.is_empty(), "reported once");
        // A change in size is a change.
        fs::write(watched.path().join("old.txt"), "much longer than before").expect("write");
        let fourth = restarted.scan(&made.id, now(), limits).expect("scan").expect("folder");
        assert_eq!(fourth.changed, ["old.txt"]);
        assert!(restarted.get(&made.id).expect("stored").last_scan_at.is_some());
    }

    #[test]
    fn the_glob_filters_and_a_missing_folder_is_an_error_not_a_report() {
        let root = tempfile::tempdir().expect("data");
        let watched = tempfile::tempdir().expect("watched");
        let store = WatcherStore::new(root.path());
        let made = store
            .create(folder(watched.path(), Some("*.pdf")), &Origin::user(), now())
            .expect("created");
        store.scan(&made.id, now(), ScanLimits::default()).expect("baseline");
        fs::write(watched.path().join("a.txt"), "x").expect("write");
        fs::write(watched.path().join("b.pdf"), "x").expect("write");
        let found =
            store.scan(&made.id, now(), ScanLimits::default()).expect("scan").expect("folder");
        assert_eq!(found.new, ["b.pdf"]);
        let gone = store
            .create(folder(&watched.path().join("missing"), None), &Origin::user(), now())
            .expect("created");
        let result = store.scan(&gone.id, now(), ScanLimits::default()).expect("scan");
        assert_eq!(result, None);
        assert!(store.get(&gone.id).expect("stored").last_error.is_some());
    }

    #[test]
    fn the_scan_is_bounded() {
        let watched = tempfile::tempdir().expect("watched");
        for n in 0..30 {
            fs::write(watched.path().join(format!("f{n}.txt")), "x").expect("write");
        }
        let limits = ScanLimits { max_files: 10, ..ScanLimits::default() };
        let scan = scan_folder(watched.path(), None, limits);
        assert_eq!(scan.files.len(), 10);
        assert!(scan.truncated);
        // Depth is limited too.
        let mut deep = watched.path().to_path_buf();
        for n in 0..8 {
            deep = deep.join(format!("d{n}"));
        }
        fs::create_dir_all(&deep).expect("dirs");
        fs::write(deep.join("hidden.txt"), "x").expect("write");
        let limits = ScanLimits { max_depth: 2, ..ScanLimits::default() };
        let scan = scan_folder(watched.path(), None, limits);
        assert!(scan.files.keys().all(|name| !name.contains("hidden")));
        assert!(scan.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let outside = tempfile::tempdir().expect("outside");
        fs::write(outside.path().join("secret.txt"), "x").expect("write");
        let watched = tempfile::tempdir().expect("watched");
        std::os::unix::fs::symlink(outside.path(), watched.path().join("link")).expect("link");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            watched.path().join("file-link"),
        )
        .expect("link");
        fs::write(watched.path().join("real.txt"), "x").expect("write");
        let scan = scan_folder(watched.path(), None, ScanLimits::default());
        assert_eq!(scan.files.keys().collect::<Vec<_>>(), ["real.txt"]);
    }

    #[test]
    fn checks_use_an_interval_and_never_catch_up_in_a_burst() {
        let root = tempfile::tempdir().expect("data");
        let store = WatcherStore::new(root.path());
        assert!(store.create(check(5), &Origin::user(), now()).is_err());
        let made = store.create(check(30), &Origin::user(), now()).expect("created");
        let tz = chrono::Utc;
        assert_eq!(made.next_run(&tz), Some(now() + Span::minutes(30)));
        // Off for a day: one run, then the anchor moves to the latest occurrence.
        let later = now() + Span::hours(24) + Span::minutes(10);
        let Due::Fire { at, .. } = made.due(later, &tz).expect("due") else { panic!("due") };
        store.advance(&made.id, at).expect("advance");
        let after = store.get(&made.id).expect("stored");
        assert_eq!(after.due(later, &tz), Ok(Due::Idle));
    }

    #[test]
    fn validation_and_history() {
        let root = tempfile::tempdir().expect("data");
        let store = WatcherStore::new(root.path());
        let mut spec = folder(Path::new(""), None);
        assert!(store.create(spec.clone(), &Origin::user(), now()).is_err());
        spec.name = "  ".to_owned();
        spec.watch = WatchKind::Folder { path: "x".to_owned(), glob: None };
        assert!(store.create(spec, &Origin::user(), now()).is_err());
        let made = store.create(check(60), &Origin::claude("t9"), now()).expect("created");
        let patch = WatcherPatch { enabled: Some(false), ..Default::default() };
        let paused = store.update(&made.id, patch, &Origin::user(), now()).expect("paused");
        assert!(!paused.enabled && paused.next_run(&chrono::Utc).is_none());
        let kind = WatcherPatch {
            watch: Some(WatchKind::Folder { path: "x".into(), glob: None }),
            ..Default::default()
        };
        assert!(store.update(&made.id, kind, &Origin::user(), now()).is_err());
        store.delete(&made.id, &Origin::user()).expect("deleted");
        let history = store.journal().read(10);
        assert_eq!(history[0]["origin"], "claude");
        assert_eq!(history.len(), 3);
    }

    #[test]
    fn old_files_load() {
        let root = tempfile::tempdir().expect("data");
        let old = r#"{"items":[{"id":"w1","name":"n","enabled":true,"kind":"folder","path":"C:/x",
            "created_at":"a","updated_at":"a","anchor_at":"2026-11-01T00:00:00Z"}]}"#;
        fs::write(root.path().join(FILE), old).expect("write");
        let list = WatcherStore::new(root.path()).list();
        assert_eq!(list[0].keep_runs, DEFAULT_KEEP_RUNS);
        assert!(matches!(list[0].watch, WatchKind::Folder { glob: None, .. }));
    }
}
