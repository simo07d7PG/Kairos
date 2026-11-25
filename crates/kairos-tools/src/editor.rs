//! File viewing and editing for Claude's `text_editor_20250728` tool
//! (`str_replace_based_edit_tool`).
//!
//! Paths may be absolute or relative to the working directory. The caller
//! decides whether a path outside the working directory needs approval;
//! [`Editor::is_inside_root`] answers that question with symlinks resolved.

use std::{
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use serde_json::Value;

use crate::output::{DEFAULT_LIMIT, truncate_middle};

/// Name and type to declare in the request's `tools` array.
pub const TOOL_NAME: &str = "str_replace_based_edit_tool";
pub const TOOL_TYPE: &str = "text_editor_20250728";

const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_DIR_ENTRIES: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    View { path: String, range: Option<(usize, Option<usize>)> },
    Create { path: String, text: String },
    StrReplace { path: String, old: String, new: String },
    Insert { path: String, line: usize, text: String },
}

impl Command {
    /// Parses a `tool_use` input.
    pub fn parse(input: &Value) -> Result<Self, String> {
        let string = |name: &str| -> Result<String, String> {
            input
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("missing string field `{name}`"))
        };
        let command = string("command")?;
        let path = string("path")?;
        match command.as_str() {
            "view" => {
                let range = match input.get("view_range") {
                    None | Some(Value::Null) => None,
                    Some(Value::Array(items)) if items.len() == 2 => {
                        let start = items[0]
                            .as_u64()
                            .filter(|n| *n >= 1)
                            .ok_or("view_range start must be a line number >= 1")?;
                        let end = match items[1].as_i64() {
                            Some(-1) => None,
                            Some(n) if n >= start as i64 => Some(n as usize),
                            _ => return Err(
                                "view_range end must be >= start, or -1 for the end of the file"
                                    .to_owned(),
                            ),
                        };
                        Some((start as usize, end))
                    }
                    Some(_) => return Err("view_range must be [start, end]".to_owned()),
                };
                Ok(Self::View { path, range })
            }
            "create" => Ok(Self::Create { path, text: string("file_text")? }),
            "str_replace" => Ok(Self::StrReplace {
                path,
                old: string("old_str")?,
                new: input.get("new_str").and_then(Value::as_str).unwrap_or("").to_owned(),
            }),
            "insert" => {
                let line = input
                    .get("insert_line")
                    .and_then(Value::as_u64)
                    .ok_or("missing number field `insert_line`")?
                    as usize;
                let text = string("insert_text").or_else(|_| string("new_str"))?;
                Ok(Self::Insert { path, line, text })
            }
            other => {
                Err(format!("unknown command `{other}`; use view, create, str_replace or insert"))
            }
        }
    }

    pub fn path(&self) -> &str {
        match self {
            Self::View { path, .. }
            | Self::Create { path, .. }
            | Self::StrReplace { path, .. }
            | Self::Insert { path, .. } => path,
        }
    }

    /// Whether the command changes the file system.
    pub fn writes(&self) -> bool {
        !matches!(self, Self::View { .. })
    }

    /// Short description for logs and approval prompts.
    pub fn summary(&self) -> String {
        let verb = match self {
            Self::View { .. } => "view",
            Self::Create { .. } => "create",
            Self::StrReplace { .. } => "edit",
            Self::Insert { .. } => "insert into",
        };
        format!("{verb} {}", self.path())
    }
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// The result for the model.
    pub message: String,
    pub path: PathBuf,
    /// The copy of the file before the change, when it existed and backups are kept.
    pub backup: Option<PathBuf>,
    /// The file was there before.
    pub existed: bool,
}

#[derive(Debug)]
pub struct Editor {
    root: PathBuf,
    backup_dir: Option<PathBuf>,
    backups: AtomicU64,
    /// Held across each change (read, back up, write), so helpers editing at
    /// the same time cannot overwrite each other's edits.
    writing: Mutex<()>,
}

impl Editor {
    /// `root` is the working directory; `backup_dir` receives a copy of
    /// every file before it is overwritten or edited.
    pub fn new(root: PathBuf, backup_dir: Option<PathBuf>) -> Self {
        Self { root, backup_dir, backups: AtomicU64::new(0), writing: Mutex::new(()) }
    }

    pub fn resolve(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        let joined = if path.is_absolute() { path.to_owned() } else { self.root.join(path) };
        normalize(&joined)
    }

    /// Whether `path` lies within the working directory, following symlinks.
    pub fn is_inside_root(&self, path: &Path) -> bool {
        canonical_lenient(path).starts_with(canonical_lenient(&self.root))
    }

    pub fn execute(&self, command: &Command) -> Result<String, String> {
        match command {
            Command::View { range, .. } => self.view(&self.resolve(command.path()), *range),
            _ => self.write(command).map(|written| written.message),
        }
    }

    /// Runs a command that changes a file and says what it changed, for the undo record.
    pub fn write(&self, command: &Command) -> Result<Written, String> {
        let path = self.resolve(command.path());
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let existed = path.exists();
        let (message, backup) = match command {
            Command::View { .. } => return Err("view does not write".to_owned()),
            Command::Create { text, .. } => self.create(&path, text)?,
            Command::StrReplace { old, new, .. } => self.str_replace(&path, old, new)?,
            Command::Insert { line, text, .. } => self.insert(&path, *line, text)?,
        };
        Ok(Written { message, path, backup, existed })
    }

    fn view(&self, path: &Path, range: Option<(usize, Option<usize>)>) -> Result<String, String> {
        if path.is_dir() {
            if range.is_some() {
                return Err("view_range only applies to files".to_owned());
            }
            return list_dir(path);
        }
        let text = read_text(path)?;
        let lines: Vec<&str> = text.lines().collect();
        let (start, end) = match range {
            None => (1, lines.len()),
            Some((start, end)) => {
                if start > lines.len().max(1) {
                    return Err(format!(
                        "{} has {} lines; view_range starts after the end",
                        path.display(),
                        lines.len()
                    ));
                }
                (start, end.unwrap_or(lines.len()).min(lines.len()))
            }
        };
        let numbered: String = lines
            .iter()
            .enumerate()
            .skip(start - 1)
            .take(end.saturating_sub(start - 1))
            .map(|(index, line)| format!("{:>6}\t{line}\n", index + 1))
            .collect();
        if numbered.chars().count() > DEFAULT_LIMIT {
            return Ok(format!(
                "{}\n[output shortened; use view_range to read specific lines of this {}-line file]",
                truncate_middle(&numbered, DEFAULT_LIMIT),
                lines.len()
            ));
        }
        if numbered.is_empty() {
            return Ok(format!("{} is empty", path.display()));
        }
        Ok(numbered)
    }

    fn create(&self, path: &Path, text: &str) -> Result<(String, Option<PathBuf>), String> {
        if path.is_dir() {
            return Err(format!("{} is a directory", path.display()));
        }
        let backup = if path.exists() { Some(self.backup(path)?) } else { None };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(match backup {
            Some(Some(backup)) => (
                format!(
                    "Overwrote {} (previous version saved to {})",
                    path.display(),
                    backup.display()
                ),
                Some(backup),
            ),
            _ => (format!("Created {}", path.display()), None),
        })
    }

    fn str_replace(
        &self,
        path: &Path,
        old: &str,
        new: &str,
    ) -> Result<(String, Option<PathBuf>), String> {
        if old.is_empty() {
            return Err("old_str must not be empty".to_owned());
        }
        let text = read_text(path)?;
        let (old, new) = match text.matches(old).count() {
            0 if text.contains("\r\n") && old.contains('\n') && !old.contains("\r\n") => {
                // The model usually writes LF; match Windows line endings too.
                (old.replace('\n', "\r\n"), new.replace('\n', "\r\n"))
            }
            _ => (old.to_owned(), new.to_owned()),
        };
        let positions: Vec<usize> = text.match_indices(&old).map(|(at, _)| at).collect();
        match positions.len() {
            0 => {
                return Err(format!(
                    "old_str was not found in {}. It must match the file exactly, including whitespace and indentation; view the file to check.",
                    path.display()
                ));
            }
            1 => {}
            n => {
                let lines: Vec<String> =
                    positions.iter().map(|at| line_of(&text, *at).to_string()).collect();
                return Err(format!(
                    "old_str occurs {n} times in {} (lines {}). Include more surrounding text so it matches once.",
                    path.display(),
                    lines.join(", ")
                ));
            }
        }
        let backup = self.backup(path)?;
        let updated = text.replacen(&old, &new, 1);
        fs::write(path, &updated).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let line = line_of(&updated, positions[0]);
        let message = format!(
            "Edited {}. Lines around the change:\n{}",
            path.display(),
            snippet(&updated, line, new.lines().count().max(1))
        );
        Ok((message, backup))
    }

    fn insert(
        &self,
        path: &Path,
        line: usize,
        text: &str,
    ) -> Result<(String, Option<PathBuf>), String> {
        let original = read_text(path)?;
        let line_count = original.lines().count();
        if line > line_count {
            return Err(format!(
                "insert_line {line} is past the end of {} ({line_count} lines)",
                path.display()
            ));
        }
        let eol = if original.contains("\r\n") { "\r\n" } else { "\n" };
        let mut insertion = text.replace("\r\n", "\n").replace('\n', eol);
        if !insertion.ends_with(eol) {
            insertion.push_str(eol);
        }

        let offset = if line == 0 {
            0
        } else {
            original.match_indices('\n').nth(line - 1).map_or(original.len(), |(at, _)| at + 1)
        };
        let mut updated = String::with_capacity(original.len() + insertion.len() + 2);
        updated.push_str(&original[..offset]);
        if offset == original.len() && !original.is_empty() && !original.ends_with('\n') {
            updated.push_str(eol);
        }
        updated.push_str(&insertion);
        updated.push_str(&original[offset..]);

        let backup = self.backup(path)?;
        fs::write(path, &updated).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let message = format!(
            "Inserted after line {line} of {}. Lines around the change:\n{}",
            path.display(),
            snippet(&updated, line + 1, text.lines().count().max(1))
        );
        Ok((message, backup))
    }

    /// Copies `path` into the backup directory, if one is configured.
    fn backup(&self, path: &Path) -> Result<Option<PathBuf>, String> {
        let Some(dir) = &self.backup_dir else {
            return Ok(None);
        };
        fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create backup directory {}: {e}", dir.display()))?;
        let number = self.backups.fetch_add(1, Ordering::Relaxed) + 1;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        let target = dir.join(format!("{number:04}-{name}"));
        fs::copy(path, &target).map_err(|e| format!("cannot back up {}: {e}", path.display()))?;
        Ok(Some(target))
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let metadata =
        fs::metadata(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} is {} bytes, larger than this tool handles; use the shell instead",
            path.display(),
            metadata.len()
        ));
    }
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.iter().take(8192).any(|&byte| byte == 0) {
        return Err(format!(
            "{} looks like a binary file; for a PDF, Office or Hancom document, an image or a text file in another encoding, use the read_file tool",
            path.display()
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        format!(
            "{} is not UTF-8 text; use the read_file tool, which detects the encoding (CP949, UTF-16), or the shell to convert it",
            path.display()
        )
    })
}

fn list_dir(root: &Path) -> Result<String, String> {
    let mut lines = vec![format!("{}:", root.display())];
    let mut count = 0;
    let mut truncated = false;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .map_err(|e| format!("cannot list {}: {e}", dir.display()))?
            .filter_map(Result::ok)
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries.iter().rev() {
            if entry.path().is_dir() && depth < 1 {
                stack.push((entry.path(), depth + 1));
            }
        }
        for entry in entries {
            if count >= MAX_DIR_ENTRIES {
                truncated = true;
                break;
            }
            let relative = entry
                .path()
                .strip_prefix(root)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| entry.path());
            let suffix = if entry.path().is_dir() { "/" } else { "" };
            lines.push(format!("  {}{suffix}", relative.display()));
            count += 1;
        }
    }
    if truncated {
        lines.push(format!("  [listing stopped at {MAX_DIR_ENTRIES} entries]"));
    }
    Ok(lines.join("\n"))
}

/// 1-based line number of byte offset `at`.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

fn snippet(text: &str, line: usize, span: usize) -> String {
    let start = line.saturating_sub(4).max(1);
    let end = line + span + 3;
    text.lines()
        .enumerate()
        .skip(start - 1)
        .take(end - start + 1)
        .map(|(index, line)| format!("{:>6}\t{line}", index + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Removes `.` and resolves `..` without touching the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Canonical form of the deepest existing ancestor, with the rest appended.
fn canonical_lenient(path: &Path) -> PathBuf {
    let path = normalize(path);
    let mut existing = path.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            return rest.iter().rev().fold(canonical, |acc, part| acc.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn setup() -> (tempfile::TempDir, Editor) {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("work");
        fs::create_dir_all(&root).expect("root");
        let editor = Editor::new(root, Some(dir.path().join("backups")));
        (dir, editor)
    }

    fn run(editor: &Editor, input: Value) -> Result<String, String> {
        editor.execute(&Command::parse(&input)?)
    }

    #[test]
    fn concurrent_edits_of_one_file_are_not_lost() {
        let (dir, editor) = setup();
        let lines: String = (0..16).map(|i| format!("line {i}\n")).collect();
        run(&editor, json!({"command": "create", "path": "shared.txt", "file_text": lines}))
            .expect("create");
        std::thread::scope(|scope| {
            for i in 0..16 {
                let editor = &editor;
                scope.spawn(move || {
                    run(
                        editor,
                        json!({"command": "str_replace", "path": "shared.txt",
                            "old_str": format!("line {i}\n"), "new_str": format!("edited {i}\n")}),
                    )
                    .expect("edit");
                });
            }
        });
        let text = fs::read_to_string(dir.path().join("work/shared.txt")).expect("read");
        assert_eq!(text.matches("edited").count(), 16, "{text}");
        // Every change backed up the file first, under its own number.
        let backups = fs::read_dir(dir.path().join("backups")).expect("backups").count();
        assert_eq!(backups, 16);
    }

    #[test]
    fn parses_commands_and_rejects_bad_input() {
        assert!(matches!(
            Command::parse(&json!({"command": "view", "path": "a", "view_range": [2, -1]})),
            Ok(Command::View { range: Some((2, None)), .. })
        ));
        assert!(
            Command::parse(&json!({"command": "view", "path": "a", "view_range": [3, 1]})).is_err()
        );
        assert!(Command::parse(&json!({"command": "delete", "path": "a"})).is_err());
        assert!(Command::parse(&json!({"command": "create", "path": "a"})).is_err());
        let insert = Command::parse(
            &json!({"command": "insert", "path": "a", "insert_line": 0, "new_str": "x"}),
        )
        .expect("insert");
        assert!(insert.writes());
        assert_eq!(insert.summary(), "insert into a");
    }

    #[test]
    fn create_view_and_overwrite_with_backup() {
        let (dir, editor) = setup();
        let created = run(
            &editor,
            json!({"command": "create", "path": "notes/a.txt", "file_text": "one\ntwo\nthree\n"}),
        )
        .expect("create");
        assert!(created.starts_with("Created"), "{created}");

        let view =
            run(&editor, json!({"command": "view", "path": "notes/a.txt", "view_range": [2, 3]}))
                .expect("view");
        assert_eq!(view, "     2\ttwo\n     3\tthree\n");

        let overwritten =
            run(&editor, json!({"command": "create", "path": "notes/a.txt", "file_text": "new"}))
                .expect("overwrite");
        assert!(overwritten.contains("previous version saved"), "{overwritten}");
        let backup = dir.path().join("backups/0001-a.txt");
        assert_eq!(fs::read_to_string(backup).expect("backup"), "one\ntwo\nthree\n");

        let listing = run(&editor, json!({"command": "view", "path": "."})).expect("list");
        assert!(listing.contains("notes/") && listing.contains("a.txt"), "{listing}");
    }

    #[test]
    fn str_replace_requires_exactly_one_match() {
        let (_dir, editor) = setup();
        run(
            &editor,
            json!({"command": "create", "path": "f.rs", "file_text": "let a = 1;\nlet b = 1;\n"}),
        )
        .expect("create");

        let ambiguous = run(
            &editor,
            json!({"command": "str_replace", "path": "f.rs", "old_str": "= 1", "new_str": "= 2"}),
        )
        .expect_err("two matches");
        assert!(ambiguous.contains("2 times") && ambiguous.contains("lines 1, 2"), "{ambiguous}");

        let missing = run(
            &editor,
            json!({"command": "str_replace", "path": "f.rs", "old_str": "let c", "new_str": ""}),
        )
        .expect_err("no match");
        assert!(missing.contains("not found"), "{missing}");

        let edited = run(&editor, json!({"command": "str_replace", "path": "f.rs", "old_str": "let b = 1;", "new_str": "let b = 2;"})).expect("edit");
        assert!(edited.contains("let b = 2;"), "{edited}");
        assert_eq!(
            fs::read_to_string(editor.resolve("f.rs")).expect("read"),
            "let a = 1;\nlet b = 2;\n"
        );
    }

    #[test]
    fn str_replace_handles_windows_line_endings() {
        let (_dir, editor) = setup();
        fs::write(editor.resolve("w.txt"), "first\r\nsecond\r\nthird\r\n").expect("write");
        run(&editor, json!({"command": "str_replace", "path": "w.txt", "old_str": "first\nsecond", "new_str": "1\n2"})).expect("edit");
        assert_eq!(
            fs::read_to_string(editor.resolve("w.txt")).expect("read"),
            "1\r\n2\r\nthird\r\n"
        );
    }

    #[test]
    fn insert_at_start_middle_and_end() {
        let (_dir, editor) = setup();
        fs::write(editor.resolve("i.txt"), "a\nb").expect("write");
        run(
            &editor,
            json!({"command": "insert", "path": "i.txt", "insert_line": 0, "insert_text": "start"}),
        )
        .expect("start");
        run(
            &editor,
            json!({"command": "insert", "path": "i.txt", "insert_line": 2, "insert_text": "mid"}),
        )
        .expect("middle");
        run(
            &editor,
            json!({"command": "insert", "path": "i.txt", "insert_line": 4, "insert_text": "end"}),
        )
        .expect("end");
        assert_eq!(
            fs::read_to_string(editor.resolve("i.txt")).expect("read"),
            "start\na\nmid\nb\nend\n"
        );
        assert!(
            run(
                &editor,
                json!({"command": "insert", "path": "i.txt", "insert_line": 99, "insert_text": "x"})
            )
            .is_err()
        );
    }

    #[test]
    fn refuses_binary_and_missing_files() {
        let (_dir, editor) = setup();
        fs::write(editor.resolve("bin.dat"), [0u8, 1, 2]).expect("write");
        assert!(
            run(&editor, json!({"command": "view", "path": "bin.dat"}))
                .expect_err("binary")
                .contains("binary")
        );
        assert!(
            run(&editor, json!({"command": "view", "path": "nope.txt"}))
                .expect_err("missing")
                .contains("cannot open")
        );
    }

    #[test]
    fn detects_paths_outside_the_root() {
        let (dir, editor) = setup();
        assert!(editor.is_inside_root(&editor.resolve("sub/new.txt")));
        assert!(editor.is_inside_root(&editor.resolve("./a/../b.txt")));
        assert!(!editor.is_inside_root(&editor.resolve("../outside.txt")));
        assert!(!editor.is_inside_root(&dir.path().join("backups")));
        assert!(!editor.is_inside_root(Path::new(if cfg!(windows) {
            "C:\\Windows\\win.ini"
        } else {
            "/etc/passwd"
        })));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_root_count_as_outside() {
        let (dir, editor) = setup();
        let outside = dir.path().join("secret");
        fs::create_dir_all(&outside).expect("outside dir");
        std::os::unix::fs::symlink(&outside, editor.resolve("link")).expect("symlink");
        assert!(!editor.is_inside_root(&editor.resolve("link/file.txt")));
    }
}
