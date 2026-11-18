//! Backend for Claude's memory tool (`memory_20250818`).
//!
//! Claude addresses files as `/memories/...`; they live in a directory on
//! this computer. Every path is checked so that nothing outside that
//! directory can be read or written. Return strings follow the formats
//! the tool documentation recommends.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use base64::Engine;
use serde_json::{Value, json};

pub const TOOL_NAME: &str = "memory";
pub const TOOL_TYPE: &str = "memory_20250818";

const ROOT: &str = "/memories";
/// Longest text returned by one `view`; Claude pages through longer files.
const MAX_VIEW_CHARS: usize = 16_000;
/// Largest memory file Kairos will write.
const MAX_FILE_BYTES: usize = 256 * 1024;
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;

/// Result of a memory command: text, or content blocks (for images).
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Text(String),
    Blocks(Vec<Value>),
}

#[derive(Debug, Clone)]
pub struct Memory {
    root: PathBuf,
}

impl Memory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Runs one command. Errors are returned as `Err(text)` for an error
    /// tool result.
    pub fn execute(&self, input: &Value) -> Result<Output, String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Error: cannot open the memory directory: {e}"))?;
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        let command = field("command").ok_or("Error: missing `command`")?;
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
        if target.is_dir() {
            fs::remove_dir_all(&target).map_err(|e| format!("Error: cannot delete {path}: {e}"))?;
        } else if target.is_file() {
            fs::remove_file(&target).map_err(|e| format!("Error: cannot delete {path}: {e}"))?;
        } else {
            return Err(format!("Error: The path {path} does not exist"));
        }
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
}
