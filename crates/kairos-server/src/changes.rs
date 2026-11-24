//! Finds the files a run created or changed in the working folder, so the
//! window can offer to open them.
//!
//! Two sources are combined: paths the editor tool wrote to, and a bounded
//! scan of the folder for files modified since the run started.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use kairos_llm::{Message, Role};
use kairos_tools::editor;
use serde::{Deserialize, Serialize};

/// Most files reported for one run.
const MAX_FILES: usize = 200;
/// Most files looked at in the scan, so a huge folder cannot stall a run's end.
const MAX_SCANNED: usize = 5000;
const MAX_DIRS: usize = 2000;
/// File systems with coarse timestamps can round a change back to just before the start.
const SLACK: Duration = Duration::from_secs(2);

const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "__pycache__",
    "venv",
    "site-packages",
    "$recycle.bin",
    "system volume information",
];
const SKIPPED_FILES: &[&str] = &["thumbs.db", "desktop.ini"];

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    /// Absolute path.
    pub path: String,
    /// Path inside the working folder, with `/` separators.
    pub relative: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
}

/// Paths the editor tool wrote to in these messages, as given by Claude.
pub fn edited_paths(messages: &[Message]) -> Vec<String> {
    let mut paths = Vec::new();
    for message in messages.iter().filter(|m| m.role == Role::Assistant) {
        for block in &message.content {
            let Some(tool) = block.as_tool_use() else { continue };
            if tool.name != editor::TOOL_NAME {
                continue;
            }
            if let Ok(command) = editor::Command::parse(tool.input)
                && command.writes()
                && !paths.iter().any(|known| known == command.path())
            {
                paths.push(command.path().to_owned());
            }
        }
    }
    paths
}

/// Paths the run's helpers wrote to, read from the transcripts in the task's `helpers` folder that
/// were saved since `since`.
pub fn helper_edited_paths(task_dir: &Path, since: SystemTime) -> Vec<String> {
    let Ok(entries) = fs::read_dir(task_dir.join(kairos_core::agent::HELPERS_DIR)) else {
        return Vec::new();
    };
    let cutoff = since.checked_sub(SLACK).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut paths: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let recent = entry.metadata().and_then(|m| m.modified()).is_ok_and(|time| time >= cutoff);
        if !recent || path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let Ok(transcript) = serde_json::from_str::<kairos_core::agent::Transcript>(&text) else {
            continue;
        };
        for edited in edited_paths(&transcript.messages) {
            if !paths.contains(&edited) {
                paths.push(edited);
            }
        }
    }
    paths
}

/// Files changed since `since`, newest first: the edited paths plus whatever
/// the scan finds. Only regular files that really live inside `workdir`.
pub fn collect(workdir: &Path, since: SystemTime, edited: &[String]) -> Vec<ChangedFile> {
    let Ok(root) = workdir.canonicalize() else { return Vec::new() };
    let mut seen = HashSet::new();
    let mut found: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut add = |path: PathBuf, size: u64, modified: SystemTime| {
        if seen.insert(path.clone()) {
            found.push((path, size, modified));
        }
    };

    for raw in edited {
        let path = root.join(raw);
        // Resolving links also catches an edit that went through one out of the folder.
        let Ok(path) = path.canonicalize() else { continue };
        if !path.starts_with(&root) {
            continue;
        }
        if let Ok(meta) = fs::metadata(&path)
            && meta.is_file()
        {
            add(path, meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        }
    }

    let cutoff = since.checked_sub(SLACK).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut pending = vec![root.clone()];
    let (mut scanned, mut dirs) = (0usize, 0usize);
    'scan: while let Some(dir) = pending.pop() {
        dirs += 1;
        if dirs > MAX_DIRS {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            // `file_type` does not follow links, so links are never entered or listed.
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_str()) {
                    pending.push(entry.path());
                }
            } else if kind.is_file() {
                scanned += 1;
                if scanned > MAX_SCANNED {
                    break 'scan;
                }
                if name.starts_with('.')
                    || name.starts_with("~$")
                    || SKIPPED_FILES.contains(&name.as_str())
                {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let Ok(modified) = meta.modified() else { continue };
                if modified >= cutoff {
                    add(entry.path(), meta.len(), modified);
                }
            }
        }
    }

    found.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    found.truncate(MAX_FILES);
    found
        .into_iter()
        .map(|(path, size, _)| ChangedFile {
            relative: path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
            path: crate::tasks::strip_verbatim(path).display().to_string(),
            size,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use kairos_llm::Block;
    use serde_json::json;

    use super::*;

    fn past() -> SystemTime {
        SystemTime::now() - Duration::from_secs(3600)
    }

    fn set_old(path: &Path) {
        let file = fs::File::options().write(true).open(path).expect("open");
        file.set_modified(SystemTime::now() - Duration::from_secs(7200)).expect("mtime");
    }

    #[test]
    fn editor_writes_are_collected_but_views_are_not() {
        let call = |input| {
            Block(json!({"type": "tool_use", "id": "t", "name": editor::TOOL_NAME, "input": input}))
        };
        let messages = vec![
            Message::user_text("go"),
            Message::assistant(vec![
                call(json!({"command": "create", "path": "a.txt", "file_text": "x"})),
                call(json!({"command": "view", "path": "b.txt"})),
                call(
                    json!({"command": "str_replace", "path": "a.txt", "old_str": "x", "new_str": "y"}),
                ),
                Block(
                    json!({"type": "tool_use", "id": "u", "name": "shell", "input": {"command": "ls"}}),
                ),
            ]),
        ];
        assert_eq!(edited_paths(&messages), ["a.txt"]);
    }

    #[test]
    fn new_files_and_edited_paths_are_reported_with_relative_names() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        fs::create_dir_all(root.join("sub")).expect("sub");
        fs::write(root.join("new.txt"), "n").expect("new");
        fs::write(root.join("sub").join("deep.md"), "d").expect("deep");
        fs::write(root.join("old.txt"), "o").expect("old");
        set_old(&root.join("old.txt"));

        let files = collect(root, past() + Duration::from_secs(3000), &[]);
        let names: Vec<&str> = files.iter().map(|f| f.relative.as_str()).collect();
        assert!(names.contains(&"new.txt") && names.contains(&"sub/deep.md"), "{names:?}");
        assert!(!names.contains(&"old.txt"));

        // An edit to an old file counts when the editor reports it.
        let files = collect(root, SystemTime::now(), &["old.txt".to_owned()]);
        assert!(files.iter().any(|f| f.relative == "old.txt" && f.size == 1));
    }

    #[test]
    fn hidden_and_dependency_folders_are_skipped() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        for dir in [".git", "node_modules", "target", "__pycache__", "keep"] {
            fs::create_dir_all(root.join(dir)).expect("dir");
            fs::write(root.join(dir).join("f.txt"), "x").expect("file");
        }
        fs::write(root.join(".hidden"), "x").expect("hidden");
        fs::write(root.join("~$lock.docx"), "x").expect("lock");
        let files = collect(root, past(), &[]);
        let names: Vec<&str> = files.iter().map(|f| f.relative.as_str()).collect();
        assert_eq!(names, ["keep/f.txt"]);
    }

    #[test]
    fn the_scan_is_bounded() {
        let temp = tempfile::tempdir().expect("temp");
        for index in 0..250 {
            fs::write(temp.path().join(format!("f{index:03}.txt")), "x").expect("file");
        }
        assert_eq!(collect(temp.path(), past(), &[]).len(), MAX_FILES);
    }

    #[test]
    fn paths_outside_the_folder_are_ignored() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        fs::create_dir_all(&work).expect("work");
        fs::write(temp.path().join("outside.txt"), "x").expect("outside");
        let outside = temp.path().join("outside.txt").display().to_string();
        let files = collect(
            &work,
            SystemTime::now() + Duration::from_secs(60),
            &["../outside.txt".to_owned(), outside, "missing.txt".to_owned()],
        );
        assert!(files.is_empty(), "{files:?}");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed_out_of_the_folder() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&work).expect("work");
        fs::create_dir_all(&elsewhere).expect("elsewhere");
        fs::write(elsewhere.join("secret.txt"), "x").expect("secret");
        std::os::unix::fs::symlink(&elsewhere, work.join("link")).expect("dir link");
        std::os::unix::fs::symlink(elsewhere.join("secret.txt"), work.join("file-link"))
            .expect("file link");
        let files = collect(&work, past(), &["file-link".to_owned(), "link/secret.txt".to_owned()]);
        assert!(files.is_empty(), "{files:?}");
    }
}
