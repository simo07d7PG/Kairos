//! Backend for Claude's memory tool (`memory_20250818`).
//!
//! Claude addresses files as `/memories/...`; they live in a directory on
//! this computer. Every path is checked so that nothing outside that
//! directory can be read or written. Return strings follow the formats
//! the tool documentation recommends.
//!
//! With a history directory set, every write is logged there and the
//! previous version of a changed or deleted file is kept, so a bad note can
//! be found and undone. That directory sits outside the memory directory,
//! where Claude cannot read or change it.

use std::{
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use serde_json::{Value, json};

pub const TOOL_NAME: &str = "memory";
pub const TOOL_TYPE: &str = "memory_20250818";

const ROOT: &str = "/memories";
/// Longest text returned by one `view`; Claude pages through longer files.
const MAX_VIEW_CHARS: usize = 16_000;
/// Largest memory file Kairos will write.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
/// Commands that change the memory directory.
const WRITE_COMMANDS: &[&str] = &["create", "str_replace", "insert", "delete", "rename"];
/// Name of the history directory, next to the memory directory.
const HISTORY_DIR: &str = "memory-history";
pub(crate) const HISTORY_LOG: &str = "log.jsonl";
pub(crate) const HISTORY_OLD_LOG: &str = "log.old.jsonl";
pub(crate) const VERSIONS_DIR: &str = "versions";
/// The log is rotated once it grows past this size; one old log is kept.
const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// Oldest kept versions are removed beyond this count.
const MAX_VERSIONS: usize = 500;

/// A file in the memory directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    /// Relative to the memory directory, with `/` separators.
    pub path: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// The path Claude's memory commands use for a path relative to the
/// memory directory.
pub fn virtual_path(relative: &str) -> String {
    format!("{ROOT}/{}", relative.trim_start_matches('/'))
}

/// A path as logged (`/memories/a/b.md`) made relative again.
pub fn relative_path(logged: &str) -> &str {
    logged.strip_prefix(ROOT).unwrap_or(logged).trim_start_matches('/')
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<FileInfo>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if hidden(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(root, &path, out);
        } else if let Ok(relative) = path.strip_prefix(root) {
            let parts: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(FileInfo {
                path: parts.join("/"),
                size: meta.len(),
                modified: meta.modified().ok(),
            });
        }
    }
}

/// Result of a memory command: text, or content blocks (for images).
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Text(String),
    Blocks(Vec<Value>),
}

/// Where writes are recorded, and what to record with each one.
#[derive(Debug, Clone)]
pub struct History {
    pub dir: PathBuf,
    /// Shown in the log, e.g. an RFC 3339 timestamp.
    pub time: String,
    pub task: Option<String>,
    /// Who made the change: `claude` for the tools, `user` for the UI.
    pub origin: Option<String>,
}

/// The history directory for a memory directory: its sibling
/// `memory-history`, outside the tree Claude can see.
pub fn history_dir(root: &Path) -> Option<PathBuf> {
    root.parent().map(|parent| parent.join(HISTORY_DIR))
}

/// Whether the command changes the memory directory (everything but `view`).
pub fn is_write(input: &Value) -> bool {
    input.get("command").and_then(Value::as_str).is_some_and(|c| WRITE_COMMANDS.contains(&c))
}

/// A readable description of a write for the user to approve, with long
/// text shortened. `None` for `view` and malformed input.
pub fn write_preview(input: &Value, max_chars: usize) -> Option<String> {
    let field = |name: &str| input.get(name).and_then(Value::as_str);
    let short = |text: &str| shorten(text, max_chars);
    let preview = match field("command")? {
        "create" => format!("create {}\n{}", field("path")?, short(field("file_text")?)),
        "str_replace" => format!(
            "edit {}\nreplace: {}\nwith: {}",
            field("path")?,
            short(field("old_str")?),
            short(field("new_str").unwrap_or(""))
        ),
        "insert" => format!(
            "insert at line {} of {}\n{}",
            input.get("insert_line")?.as_i64()?,
            field("path")?,
            short(field("insert_text").or_else(|| field("new_str"))?)
        ),
        "delete" => format!("delete {}", field("path")?),
        "rename" => format!("rename {} to {}", field("old_path")?, field("new_path")?),
        _ => return None,
    };
    Some(preview)
}

fn shorten(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}… ({} more characters)", total - max_chars)
}

#[derive(Debug, Clone)]
pub struct Memory {
    root: PathBuf,
    history: Option<History>,
}

impl Memory {
    pub fn new(root: PathBuf) -> Self {
        Self { root, history: None }
    }

    /// Records writes and keeps previous versions in `history.dir`.
    pub fn with_history(mut self, history: History) -> Self {
        self.history = Some(history);
        self
    }

    /// Every text-or-image file below the memory directory, sorted by path
    /// (relative, with `/`). Hidden entries are left out.
    pub fn files(&self) -> Vec<FileInfo> {
        let mut found = Vec::new();
        collect_files(&self.root, &self.root, &mut found);
        found.sort_by(|a, b| a.path.cmp(&b.path));
        found
    }

    /// The text of a file, by path relative to the memory directory.
    pub fn read_text(&self, relative: &str) -> Result<String, String> {
        let target = self.resolve(&format!("{ROOT}/{}", relative.trim_start_matches('/')))?;
        if !target.is_file() {
            return Err("not a file".to_owned());
        }
        fs::read_to_string(&target).map_err(|_| "not a text file".to_owned())
    }

    /// Runs one command. Errors are returned as `Err(text)` for an error
    /// tool result.
    pub fn execute(&self, input: &Value) -> Result<Output, String> {
        let result = self.execute_inner(input);
        if result.is_ok() && is_write(input) {
            // The write is Kairos's own, not a change to be reported.
            crate::trust::note_write(&self.root);
        }
        result
    }

    fn execute_inner(&self, input: &Value) -> Result<Output, String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Error: cannot open the memory directory: {e}"))?;
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        let command = field("command").ok_or("Error: missing `command`")?;
        if self.history.is_none() || !WRITE_COMMANDS.contains(&command) {
            return self.dispatch(command, input);
        }
        // Read the current version first; it is kept only if the write succeeds.
        let previous = match (command, field("path")) {
            ("create" | "str_replace" | "insert", Some(path)) => {
                self.resolve(path).ok().and_then(|target| fs::read(target).ok())
            }
            _ => None,
        };
        let output = self.dispatch(command, input)?;
        if command != "delete" {
            let path = field("path").or_else(|| field("old_path")).unwrap_or("");
            let kept = previous.and_then(|bytes| self.keep_version(path, Version::Bytes(&bytes)));
            self.log(command, input, kept.as_deref());
        }
        Ok(output)
    }

    fn dispatch(&self, command: &str, input: &Value) -> Result<Output, String> {
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        match command {
            "view" => {
                let path = field("path").ok_or("Error: missing `path`")?;
                self.view(path, input.get("view_range"))
            }
            "create" => {
                let path = field("path").ok_or("Error: missing `path`")?;
                let text = field("file_text").ok_or("Error: missing `file_text`")?;
                self.create(path, text).map(Output::Text)
            }
            "str_replace" => {
                let path = field("path").ok_or("Error: missing `path`")?;
                let old = field("old_str").ok_or("Error: missing `old_str`")?;
                self.str_replace(path, old, field("new_str").unwrap_or("")).map(Output::Text)
            }
            "insert" => {
                let path = field("path").ok_or("Error: missing `path`")?;
                let line = input
                    .get("insert_line")
                    .and_then(Value::as_i64)
                    .ok_or("Error: missing `insert_line`")?;
                let text = field("insert_text")
                    .or_else(|| field("new_str"))
                    .ok_or("Error: missing `insert_text`")?;
                self.insert(path, line, text).map(Output::Text)
            }
            "delete" => {
                let path = field("path").ok_or("Error: missing `path`")?;
                self.delete(path).map(Output::Text)
            }
            "rename" => {
                let old = field("old_path").ok_or("Error: missing `old_path`")?;
                let new = field("new_path").ok_or("Error: missing `new_path`")?;
                self.rename(old, new).map(Output::Text)
            }
            other => Err(format!("Error: unknown command {other}")),
        }
    }

    /// Maps `/memories/...` onto the memory directory, refusing anything
    /// that could leave it.
    fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let invalid = || format!("Error: {path} is not inside {ROOT}");
        let lower = path.to_ascii_lowercase();
        if lower.contains("%2e")
            || lower.contains("%2f")
            || lower.contains("%5c")
            || path.contains('\0')
        {
            return Err(invalid());
        }
        let rest = path.strip_prefix(ROOT).ok_or_else(invalid)?;
        if !(rest.is_empty() || rest.starts_with('/')) {
            return Err(invalid());
        }
        let mut resolved = self.root.clone();
        for part in rest.split(['/', '\\']).filter(|p| !p.is_empty()) {
            let component = Path::new(part).components().next();
            if part == "."
                || part == ".."
                || part.contains(':')
                || !matches!(component, Some(Component::Normal(_)))
            {
                return Err(invalid());
            }
            resolved.push(part);
        }
        // Symlinks inside the directory must not lead out of it.
        let canonical_root = self.root.canonicalize().map_err(|e| format!("Error: {e}"))?;
        let mut existing = resolved.as_path();
        while !existing.exists() {
            match existing.parent() {
                Some(parent) => existing = parent,
                None => break,
            }
        }
        if let Ok(canonical) = existing.canonicalize()
            && !canonical.starts_with(&canonical_root)
        {
            return Err(invalid());
        }
        Ok(resolved)
    }

    fn display(&self, path: &Path) -> String {
        let relative = path.strip_prefix(&self.root).unwrap_or(path);
        let parts: Vec<String> =
            relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        if parts.is_empty() { ROOT.to_owned() } else { format!("{ROOT}/{}", parts.join("/")) }
    }

    fn view(&self, path: &str, range: Option<&Value>) -> Result<Output, String> {
        let target = self.resolve(path)?;
        if target.is_dir() {
            return Ok(Output::Text(self.list(&target)));
        }
        if !target.is_file() {
            return Err(format!("The path {path} does not exist. Please provide a valid path."));
        }
        let extension = target
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if let Some(mime) = match extension.as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            _ => None,
        } {
            let size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
            if size > MAX_IMAGE_BYTES {
                return Err(format!("Error: {path} is too large to show ({size} bytes)"));
            }
            let bytes = fs::read(&target).map_err(|e| format!("Error: cannot read {path}: {e}"))?;
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            return Ok(Output::Blocks(vec![
                json!({"type": "text", "text": format!("Image {path}:")}),
                json!({"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}}),
            ]));
        }

        let text =
            fs::read_to_string(&target).map_err(|_| format!("Error: {path} is not a text file"))?;
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() > 999_999 {
            return Err(format!("File {path} exceeds maximum line limit of 999,999 lines."));
        }
        let (start, end) = match range.and_then(Value::as_array) {
            Some(items) if items.len() == 2 => {
                let start = items[0].as_i64().unwrap_or(1).max(1) as usize;
                let end = match items[1].as_i64() {
                    Some(-1) | None => lines.len(),
                    Some(n) => (n.max(0) as usize).min(lines.len()),
                };
                (start, end)
            }
            _ => (1, lines.len()),
        };
        let mut body = String::new();
        let mut truncated_at = None;
        for (index, line) in lines
            .iter()
            .enumerate()
            .skip(start.saturating_sub(1))
            .take(end.saturating_sub(start - 1))
        {
            let numbered = format!("{:>6}\t{line}\n", index + 1);
            if body.chars().count() + numbered.chars().count() > MAX_VIEW_CHARS {
                truncated_at = Some(index + 1);
                break;
            }
            body.push_str(&numbered);
        }
        let mut out = format!("Here's the content of {path} with line numbers:\n{body}");
        if let Some(line) = truncated_at {
            out.push_str(&format!(
                "[shortened at line {line} of {}; use view_range to read the rest]\n",
                lines.len()
            ));
        }
        Ok(Output::Text(out.trim_end().to_owned()))
    }

    fn list(&self, dir: &Path) -> String {
        let mut lines = vec![format!("{}\t{}", human_size(tree_size(dir)), self.display(dir))];
        let mut entries = Vec::new();
        collect(dir, 0, &mut entries);
        entries.sort();
        for entry in entries {
            let size = if entry.is_dir() {
                tree_size(&entry)
            } else {
                fs::metadata(&entry).map(|m| m.len()).unwrap_or(0)
            };
            lines.push(format!("{}\t{}", human_size(size), self.display(&entry)));
        }
        format!(
            "Here're the files and directories up to 2 levels deep in {}, excluding hidden items and node_modules:\n{}",
            self.display(dir),
            lines.join("\n")
        )
    }

    fn create(&self, path: &str, text: &str) -> Result<String, String> {
        let target = self.resolve(path)?;
        if target == self.root || target.is_dir() {
            return Err(format!("Error: {path} is a directory"));
        }
        check_size(text)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Error: cannot create {path}: {e}"))?;
        }
        fs::write(&target, text).map_err(|e| format!("Error: cannot write {path}: {e}"))?;
        Ok(format!("File created successfully at: {path}"))
    }

    fn read_file(&self, path: &str) -> Result<(PathBuf, String), String> {
        let target = self.resolve(path)?;
        if !target.is_file() {
            return Err(format!(
                "Error: The path {path} does not exist. Please provide a valid path."
            ));
        }
        let text =
            fs::read_to_string(&target).map_err(|_| format!("Error: {path} is not a text file"))?;
        Ok((target, text))
    }

    fn str_replace(&self, path: &str, old: &str, new: &str) -> Result<String, String> {
        let (target, text) = self.read_file(path)?;
        let positions: Vec<usize> = if old.is_empty() {
            Vec::new()
        } else {
            text.match_indices(old).map(|(at, _)| at).collect()
        };
        match positions.len() {
            0 => Err(format!(
                "No replacement was performed, old_str `{old}` did not appear verbatim in {path}."
            )),
            1 => {
                let updated = text.replacen(old, new, 1);
                check_size(&updated)?;
                fs::write(&target, &updated)
                    .map_err(|e| format!("Error: cannot write {path}: {e}"))?;
                let line = text[..positions[0]].matches('\n').count() + 1;
                let snippet: Vec<String> = updated
                    .lines()
                    .enumerate()
                    .skip(line.saturating_sub(3))
                    .take(new.lines().count().max(1) + 4)
                    .map(|(index, line)| format!("{:>6}\t{line}", index + 1))
                    .collect();
                Ok(format!("The memory file has been edited.\n{}", snippet.join("\n")))
            }
            _ => {
                let lines: Vec<String> = positions
                    .iter()
                    .map(|at| (text[..*at].matches('\n').count() + 1).to_string())
                    .collect();
                Err(format!(
                    "No replacement was performed. Multiple occurrences of old_str `{old}` in lines: {}. Please ensure it is unique",
                    lines.join(", ")
                ))
            }
        }
    }

    fn insert(&self, path: &str, line: i64, text: &str) -> Result<String, String> {
        let target = self.resolve(path)?;
        if !target.is_file() {
            return Err(format!("Error: The path {path} does not exist"));
        }
        let original =
            fs::read_to_string(&target).map_err(|_| format!("Error: {path} is not a text file"))?;
        let mut lines: Vec<&str> = original.lines().collect();
        if line < 0 || line as usize > lines.len() {
            return Err(format!(
                "Error: Invalid `insert_line` parameter: {line}. It should be within the range of lines of the file: [0, {}]",
                lines.len()
            ));
        }
        let insertion = text.strip_suffix('\n').unwrap_or(text);
        lines.insert(line as usize, insertion);
        let mut updated = lines.join("\n");
        updated.push('\n');
        check_size(&updated)?;
        fs::write(&target, updated).map_err(|e| format!("Error: cannot write {path}: {e}"))?;
        Ok(format!("The file {path} has been edited."))
    }

    fn delete(&self, path: &str) -> Result<String, String> {
        let target = self.resolve(path)?;
        if target == self.root {
            return Err(format!("Error: {ROOT} itself cannot be deleted"));
        }
        if !target.is_dir() && !target.is_file() {
            return Err(format!("Error: The path {path} does not exist"));
        }
        if self.history.is_some() {
            // Moving it into the history keeps it and deletes it in one step.
            let kept = self.keep_version(path, Version::Move(&target));
            if kept.is_some() || !target.exists() {
                self.log("delete", &json!({"path": path}), kept.as_deref());
                return Ok(format!("Successfully deleted {path}"));
            }
        }
        if target.is_dir() {
            fs::remove_dir_all(&target).map_err(|e| format!("Error: cannot delete {path}: {e}"))?;
        } else {
            fs::remove_file(&target).map_err(|e| format!("Error: cannot delete {path}: {e}"))?;
        }
        self.log("delete", &json!({"path": path}), None);
        Ok(format!("Successfully deleted {path}"))
    }

    fn rename(&self, old: &str, new: &str) -> Result<String, String> {
        let from = self.resolve(old)?;
        let to = self.resolve(new)?;
        if from == self.root {
            return Err(format!("Error: {ROOT} itself cannot be renamed"));
        }
        if !from.exists() {
            return Err(format!("Error: The path {old} does not exist"));
        }
        if to.exists() {
            return Err(format!("Error: The destination {new} already exists"));
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Error: cannot create {new}: {e}"))?;
        }
        fs::rename(&from, &to).map_err(|e| format!("Error: cannot rename {old}: {e}"))?;
        Ok(format!("Successfully renamed {old} to {new}"))
    }
}

/// What to keep as the previous version of a memory path.
pub(crate) enum Version<'a> {
    Bytes(&'a [u8]),
    /// Move the file or directory itself (used for deletes).
    Move(&'a Path),
}

impl Memory {
    fn keep_version(&self, path: &str, version: Version<'_>) -> Option<String> {
        let history = self.history.as_ref()?;
        let flat: String = path.strip_prefix(ROOT).unwrap_or(path).to_owned();
        let flat = if flat.trim_matches('/').is_empty() { "memories".to_owned() } else { flat };
        store_version(history, &flat, version)
    }

    /// Appends one line to the history log.
    fn log(&self, command: &str, input: &Value, previous: Option<&str>) {
        let Some(history) = &self.history else { return };
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        let mut entry = json!({
            "time": history.time,
            "origin": history.origin,
            "task": history.task,
            "command": command,
            "path": field("path").or_else(|| field("old_path")),
            "previous": previous,
        });
        if let Some(new_path) = field("new_path") {
            entry["new_path"] = json!(new_path);
        }
        append_log(history, &entry);
    }
}

/// Stores a previous version under `versions/` in the history directory
/// and returns its name there. `label` is made file-name safe and ends the
/// stored name. Failures are logged, not returned: the history must never
/// block the user's work.
pub(crate) fn store_version(
    history: &History,
    label: &str,
    version: Version<'_>,
) -> Option<String> {
    let versions = history.dir.join(VERSIONS_DIR);
    if let Err(error) = fs::create_dir_all(&versions) {
        tracing::warn!(%error, dir = %versions.display(), "cannot create history directory");
        return None;
    }
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let flat: String = label
        .trim_start_matches('/')
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(100)
        .collect();
    let flat = if flat.is_empty() { "unnamed".to_owned() } else { flat };
    let mut n = 0;
    let mut name = format!("{millis:013}-{n:03}-{flat}");
    while versions.join(&name).exists() {
        n += 1;
        name = format!("{millis:013}-{n:03}-{flat}");
    }
    let target = versions.join(&name);
    let stored = match version {
        Version::Bytes(bytes) => fs::write(&target, bytes),
        Version::Move(source) => fs::rename(source, &target),
    };
    if let Err(error) = stored {
        tracing::warn!(%error, label, "cannot keep the previous version");
        return None;
    }
    prune(&versions);
    Some(format!("{VERSIONS_DIR}/{name}"))
}

/// Appends one JSON line to the history log, rotating it when it is large.
pub(crate) fn append_log(history: &History, entry: &Value) {
    let log = history.dir.join(HISTORY_LOG);
    let written = fs::create_dir_all(&history.dir).and_then(|()| {
        if fs::metadata(&log).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
            fs::rename(&log, history.dir.join(HISTORY_OLD_LOG))?;
        }
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&log)?;
        writeln!(file, "{entry}")
    });
    if let Err(error) = written {
        tracing::warn!(%error, path = %log.display(), "cannot write the history log");
    }
}

/// Removes the oldest versions beyond [`MAX_VERSIONS`]. Names start with a
/// timestamp, so name order is age order.
fn prune(versions: &Path) {
    let Ok(entries) = fs::read_dir(versions) else { return };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    if paths.len() <= MAX_VERSIONS {
        return;
    }
    paths.sort();
    for path in &paths[..paths.len() - MAX_VERSIONS] {
        let removed = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        if let Err(error) = removed {
            tracing::warn!(%error, path = %path.display(), "cannot prune memory history");
        }
    }
}

fn check_size(text: &str) -> Result<(), String> {
    if text.len() > MAX_FILE_BYTES {
        return Err(format!(
            "Error: memory files are limited to {} KB; keep notes short or split them",
            MAX_FILE_BYTES / 1024
        ));
    }
    Ok(())
}

fn hidden(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.starts_with('.') || name == "node_modules"
    })
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if hidden(&path) {
            continue;
        }
        out.push(path.clone());
        if path.is_dir() && depth < 1 {
            collect(&path, depth + 1, out);
        }
    }
}

fn tree_size(path: &Path) -> u64 {
    if path.is_file() {
        return fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    fs::read_dir(path)
        .map(|entries| entries.filter_map(Result::ok).map(|e| tree_size(&e.path())).sum())
        .unwrap_or(0)
        .max(4096)
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1}M", b as f64 / (1024.0 * 1024.0)),
        b if b >= 1024 => format!("{:.1}K", b as f64 / 1024.0),
        b => format!("{b}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Memory) {
        let dir = tempfile::tempdir().expect("temp dir");
        let memory = Memory::new(dir.path().join("memories"));
        (dir, memory)
    }

    fn run(memory: &Memory, input: Value) -> Result<String, String> {
        match memory.execute(&input)? {
            Output::Text(text) => Ok(text),
            Output::Blocks(blocks) => Ok(format!("{blocks:?}")),
        }
    }

    #[test]
    fn empty_store_lists_the_root() {
        let (_dir, memory) = setup();
        let listing = run(&memory, json!({"command": "view", "path": "/memories"})).expect("view");
        assert!(
            listing
                .starts_with("Here're the files and directories up to 2 levels deep in /memories"),
            "{listing}"
        );
        assert!(listing.ends_with("\t/memories"), "{listing}");
    }

    #[test]
    fn create_view_edit_and_list() {
        let (_dir, memory) = setup();
        let created = run(
            &memory,
            json!({"command": "create", "path": "/memories/preferences.md", "file_text": "- 보고서는 한국어\n- 폴더: D:/work\n"}),
        );
        assert_eq!(
            created,
            Ok("File created successfully at: /memories/preferences.md".to_owned())
        );
        run(&memory, json!({"command": "create", "path": "/memories/procedures/receipts.md", "file_text": "1. read PDFs\n"})).expect("nested");

        let view = run(&memory, json!({"command": "view", "path": "/memories/preferences.md"}))
            .expect("view");
        assert_eq!(
            view,
            "Here's the content of /memories/preferences.md with line numbers:\n     1\t- 보고서는 한국어\n     2\t- 폴더: D:/work"
        );
        let ranged = run(
            &memory,
            json!({"command": "view", "path": "/memories/preferences.md", "view_range": [2, -1]}),
        )
        .expect("range");
        assert!(
            ranged.ends_with("     2\t- 폴더: D:/work") && !ranged.contains("     1\t"),
            "{ranged}"
        );

        let edited = run(&memory, json!({"command": "str_replace", "path": "/memories/preferences.md", "old_str": "D:/work", "new_str": "E:/work"})).expect("edit");
        assert!(
            edited.starts_with("The memory file has been edited.") && edited.contains("E:/work"),
            "{edited}"
        );
        let inserted = run(
            &memory,
            json!({"command": "insert", "path": "/memories/preferences.md", "insert_line": 0, "insert_text": "# 취향\n"}),
        );
        assert_eq!(inserted, Ok("The file /memories/preferences.md has been edited.".to_owned()));
        let view = run(&memory, json!({"command": "view", "path": "/memories/preferences.md"}))
            .expect("view");
        assert!(view.contains("     1\t# 취향"), "{view}");

        let listing = run(&memory, json!({"command": "view", "path": "/memories"})).expect("list");
        assert!(listing.contains("\t/memories/preferences.md"), "{listing}");
        assert!(listing.contains("\t/memories/procedures/receipts.md"), "{listing}");
    }

    #[test]
    fn errors_follow_the_documented_wording() {
        let (_dir, memory) = setup();
        run(
            &memory,
            json!({"command": "create", "path": "/memories/a.txt", "file_text": "x\nx\n"}),
        )
        .expect("create");
        assert_eq!(
            run(&memory, json!({"command": "view", "path": "/memories/missing.txt"})),
            Err("The path /memories/missing.txt does not exist. Please provide a valid path."
                .to_owned())
        );
        assert_eq!(
            run(&memory, json!({"command": "str_replace", "path": "/memories/a.txt", "old_str": "y", "new_str": "z"})),
            Err("No replacement was performed, old_str `y` did not appear verbatim in /memories/a.txt.".to_owned())
        );
        let duplicate = run(&memory, json!({"command": "str_replace", "path": "/memories/a.txt", "old_str": "x", "new_str": "z"})).expect_err("duplicate");
        assert!(
            duplicate.contains("Multiple occurrences") && duplicate.contains("lines: 1, 2"),
            "{duplicate}"
        );
        assert!(run(&memory, json!({"command": "insert", "path": "/memories/a.txt", "insert_line": 9, "insert_text": "z"}))
            .expect_err("bad line")
            .contains("[0, 2]"));
        assert_eq!(
            run(
                &memory,
                json!({"command": "rename", "old_path": "/memories/a.txt", "new_path": "/memories/a.txt"})
            ),
            Err("Error: The destination /memories/a.txt already exists".to_owned())
        );
        assert!(run(&memory, json!({"command": "delete", "path": "/memories"})).is_err());
    }

    #[test]
    fn rename_and_delete() {
        let (_dir, memory) = setup();
        run(&memory, json!({"command": "create", "path": "/memories/draft.md", "file_text": "x"}))
            .expect("create");
        assert_eq!(
            run(
                &memory,
                json!({"command": "rename", "old_path": "/memories/draft.md", "new_path": "/memories/notes/final.md"})
            ),
            Ok("Successfully renamed /memories/draft.md to /memories/notes/final.md".to_owned())
        );
        assert_eq!(
            run(&memory, json!({"command": "delete", "path": "/memories/notes"})),
            Ok("Successfully deleted /memories/notes".to_owned())
        );
        assert!(
            run(&memory, json!({"command": "view", "path": "/memories/notes/final.md"})).is_err()
        );
    }

    #[test]
    fn refuses_paths_outside_the_memory_directory() {
        let (dir, memory) = setup();
        std::fs::write(dir.path().join("secret.txt"), "secret").expect("write");
        for path in [
            "/memories/../secret.txt",
            "/memories/%2e%2e/secret.txt",
            "/memoriesX/a.txt",
            "/etc/passwd",
            "memories/a.txt",
            "/memories/..\\secret.txt",
            "/memories/C:\\Windows\\win.ini",
        ] {
            let result = run(&memory, json!({"command": "view", "path": path}));
            assert!(result.as_ref().is_err_and(|e| e.contains("not inside")), "{path}: {result:?}");
            let result = run(&memory, json!({"command": "create", "path": path, "file_text": "x"}));
            assert!(result.is_err(), "{path} create: {result:?}");
        }
        assert_eq!(std::fs::read_to_string(dir.path().join("secret.txt")).expect("read"), "secret");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_escape() {
        let (dir, memory) = setup();
        memory.execute(&json!({"command": "view", "path": "/memories"})).expect("init");
        std::os::unix::fs::symlink(dir.path(), dir.path().join("memories/link")).expect("symlink");
        let result = run(
            &memory,
            json!({"command": "create", "path": "/memories/link/escape.txt", "file_text": "x"}),
        );
        assert!(result.is_err(), "{result:?}");
        assert!(!dir.path().join("escape.txt").exists());
    }

    #[test]
    fn images_are_returned_as_image_blocks() {
        let (_dir, memory) = setup();
        memory.execute(&json!({"command": "view", "path": "/memories"})).expect("init");
        std::fs::write(memory.root.join("chart.png"), b"\x89PNG data").expect("write");
        match memory
            .execute(&json!({"command": "view", "path": "/memories/chart.png"}))
            .expect("view")
        {
            Output::Blocks(blocks) => assert_eq!(blocks[1]["source"]["media_type"], "image/png"),
            Output::Text(text) => panic!("expected an image, got {text}"),
        }
    }

    #[test]
    fn long_files_are_shortened_with_a_hint() {
        let (_dir, memory) = setup();
        let text: String = (0..3000).map(|i| format!("line {i} with some words\n")).collect();
        run(&memory, json!({"command": "create", "path": "/memories/long.md", "file_text": text}))
            .expect("create");
        let view =
            run(&memory, json!({"command": "view", "path": "/memories/long.md"})).expect("view");
        assert!(view.chars().count() < MAX_VIEW_CHARS + 300);
        assert!(view.contains("use view_range"), "{}", &view[view.len() - 200..]);
        let too_big = "x".repeat(MAX_FILE_BYTES + 1);
        assert!(
            run(
                &memory,
                json!({"command": "create", "path": "/memories/huge.md", "file_text": too_big})
            )
            .is_err()
        );
    }

    #[test]
    fn files_lists_everything_visible_and_read_text_stays_inside() {
        let (dir, memory) = setup();
        run(&memory, json!({"command": "create", "path": "/memories/b.md", "file_text": "bee"}))
            .expect("create");
        run(&memory, json!({"command": "create", "path": "/memories/a/c.md", "file_text": "sea"}))
            .expect("create");
        fs::write(dir.path().join("memories/.hidden"), "x").expect("hidden");
        let files = memory.files();
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a/c.md", "b.md"]);
        assert_eq!(files[1].size, 3);
        assert_eq!(memory.read_text("a/c.md").as_deref(), Ok("sea"));
        assert!(memory.read_text("../secret").is_err());
        assert!(memory.read_text("a").is_err(), "a folder is not a file");
        assert!(memory.read_text("missing.md").is_err());
        assert_eq!(virtual_path("a/c.md"), "/memories/a/c.md");
        assert_eq!(relative_path("/memories/a/c.md"), "a/c.md");
    }

    fn with_history(dir: &tempfile::TempDir) -> Memory {
        let root = dir.path().join("memories");
        let history = History {
            dir: history_dir(&root).expect("parent"),
            time: "2026-11-18T09:00:00+09:00".to_owned(),
            task: Some("task-1".to_owned()),
            origin: Some("claude".to_owned()),
        };
        Memory::new(root).with_history(history)
    }

    fn versions(dir: &tempfile::TempDir) -> Vec<(String, String)> {
        let mut found: Vec<(String, String)> =
            fs::read_dir(dir.path().join("memory-history/versions"))
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .map(|e| {
                            let name = e.file_name().to_string_lossy().into_owned();
                            (name, fs::read_to_string(e.path()).unwrap_or_default())
                        })
                        .collect()
                })
                .unwrap_or_default();
        found.sort();
        found
    }

    fn log_lines(dir: &tempfile::TempDir) -> Vec<Value> {
        fs::read_to_string(dir.path().join("memory-history/log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect()
    }

    #[test]
    fn writes_are_logged_and_previous_versions_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let memory = with_history(&dir);
        let note = "/memories/preferences.md";
        run(&memory, json!({"command": "create", "path": note, "file_text": "- Korean\n"}))
            .expect("create");
        assert!(versions(&dir).is_empty(), "a new file has no previous version");
        run(&memory, json!({"command": "str_replace", "path": note, "old_str": "Korean", "new_str": "English"}))
            .expect("edit");
        run(&memory, json!({"command": "view", "path": note})).expect("view");
        run(&memory, json!({"command": "rename", "old_path": note, "new_path": "/memories/p.md"}))
            .expect("rename");
        run(&memory, json!({"command": "delete", "path": "/memories/p.md"})).expect("delete");
        assert!(!dir.path().join("memories/p.md").exists());

        let kept = versions(&dir);
        assert_eq!(kept.len(), 2, "{kept:?}");
        let find = |suffix: &str| kept.iter().find(|(name, _)| name.ends_with(suffix)).cloned();
        let edited = find("-preferences.md").expect("kept before the edit");
        let deleted = find("-p.md").expect("kept on delete");
        assert_eq!((edited.1.as_str(), deleted.1.as_str()), ("- Korean\n", "- English\n"));

        let log = log_lines(&dir);
        let commands: Vec<&str> = log.iter().filter_map(|e| e["command"].as_str()).collect();
        assert_eq!(commands, ["create", "str_replace", "rename", "delete"], "view is not logged");
        assert_eq!(log[0]["task"], "task-1");
        assert_eq!(log[0]["time"], "2026-11-18T09:00:00+09:00");
        assert_eq!(log[0]["path"], note);
        assert!(log[0]["previous"].is_null());
        assert_eq!(log[1]["previous"], format!("versions/{}", edited.0));
        assert_eq!(log[2]["new_path"], "/memories/p.md");
        assert_eq!(log[3]["previous"], format!("versions/{}", deleted.0));

        // The history is outside what Claude can reach.
        let escape =
            run(&memory, json!({"command": "view", "path": "/memories/../memory-history"}));
        assert!(escape.is_err());
    }

    #[test]
    fn failed_writes_are_not_recorded_and_versions_are_capped() {
        let dir = tempfile::tempdir().expect("temp dir");
        let memory = with_history(&dir);
        let note = "/memories/a.md";
        run(&memory, json!({"command": "create", "path": note, "file_text": "x"})).expect("create");
        assert!(
            run(
                &memory,
                json!({"command": "str_replace", "path": note, "old_str": "y", "new_str": "z"})
            )
            .is_err()
        );
        assert!(versions(&dir).is_empty());
        assert_eq!(log_lines(&dir).len(), 1);

        for i in 0..MAX_VERSIONS + 3 {
            run(&memory, json!({"command": "create", "path": note, "file_text": i.to_string()}))
                .expect("overwrite");
        }
        assert_eq!(versions(&dir).len(), MAX_VERSIONS);
    }

    #[test]
    fn previews_describe_writes_only() {
        let long = "y".repeat(50);
        let create = json!({"command": "create", "path": "/memories/a.md", "file_text": long});
        assert!(is_write(&create));
        assert_eq!(
            write_preview(&create, 10).as_deref(),
            Some("create /memories/a.md\nyyyyyyyyyy… (40 more characters)")
        );
        let edit = json!({"command": "str_replace", "path": "/memories/a.md", "old_str": "a", "new_str": "b"});
        assert_eq!(
            write_preview(&edit, 10).as_deref(),
            Some("edit /memories/a.md\nreplace: a\nwith: b")
        );
        let rename =
            json!({"command": "rename", "old_path": "/memories/a", "new_path": "/memories/b"});
        assert_eq!(
            write_preview(&rename, 10).as_deref(),
            Some("rename /memories/a to /memories/b")
        );
        let view = json!({"command": "view", "path": "/memories"});
        assert!(!is_write(&view));
        assert_eq!(write_preview(&view, 10), None);
    }
}
