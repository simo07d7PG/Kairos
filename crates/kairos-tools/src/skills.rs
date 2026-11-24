//! Backend for the `skill` tool: procedures Claude worked out and saved so
//! later tasks can reuse them.
//!
//! Each skill is `<root>/<name>/SKILL.md`: a frontmatter block with `name`
//! and `description`, then Markdown instructions. Claude only ever passes a
//! skill name, which is validated, so nothing outside the skills directory
//! can be reached.
//!
//! With a history set, every save and delete is logged and the previous
//! version kept, in a directory next to the skills directory.

use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde_json::{Value, json};

use crate::memory::{History, Version, append_log, store_version};

pub const TOOL_NAME: &str = "skill";

const FILE_NAME: &str = "SKILL.md";
const HISTORY_DIR: &str = "skills-history";
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_DESCRIPTION_CHARS: usize = 300;
/// Largest skill body Kairos will write.
pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Most skills listed in the system prompt, most recently updated first.
pub const MAX_LISTED: usize = 100;
/// Supporting files (next to `SKILL.md`): plain-text references a skill may carry.
pub const MAX_SUPPORT_FILE_BYTES: usize = 64 * 1024;
pub const MAX_SUPPORT_TOTAL_BYTES: usize = 256 * 1024;
pub const MAX_SUPPORT_FILES: usize = 20;
const MAX_SUPPORT_DEPTH: usize = 3;
const MAX_SUPPORT_NAME_CHARS: usize = 64;
/// Extensions of the text files a skill may carry. Scripts and programs are
/// not among them: a skill is instructions, and it never brings code along.
pub const SUPPORT_EXTENSIONS: &[&str] =
    &["md", "markdown", "txt", "json", "yaml", "yml", "toml", "csv", "tsv", "xml", "html"];

/// The history directory for a skills directory: its sibling `skills-history`.
pub fn history_dir(root: &Path) -> Option<PathBuf> {
    root.parent().map(|parent| parent.join(HISTORY_DIR))
}

/// Whether the command changes saved skills (everything but `view`).
pub fn is_write(input: &Value) -> bool {
    input.get("command").and_then(Value::as_str).is_some_and(|c| matches!(c, "save" | "delete"))
}

/// A readable description of a change for the user to approve, with long
/// text shortened. `None` for `view` and malformed input.
pub fn write_preview(input: &Value, max_chars: usize) -> Option<String> {
    let field = |name: &str| input.get(name).and_then(Value::as_str);
    match field("command")? {
        "save" => Some(format!(
            "save skill `{}`\ndescription: {}\n{}",
            field("name")?,
            field("description")?,
            shorten(field("content")?, max_chars)
        )),
        "delete" => Some(format!("delete skill `{}`", field("name")?)),
        _ => None,
    }
}

fn shorten(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}… ({} more characters)", total - max_chars)
}

/// A saved skill as shown in listings.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub updated: SystemTime,
}

#[derive(Debug, Clone)]
pub struct Skills {
    root: PathBuf,
    history: Option<History>,
}

impl Skills {
    pub fn new(root: PathBuf) -> Self {
        Self { root, history: None }
    }

    /// Records changes and keeps previous versions in `history.dir`.
    #[must_use]
    pub fn with_history(mut self, history: History) -> Self {
        self.history = Some(history);
        self
    }

    /// Runs one command. Errors are returned as `Err(text)` for an error
    /// tool result.
    pub fn execute(&self, input: &Value) -> Result<String, String> {
        let result = self.execute_inner(input);
        if result.is_ok() && is_write(input) {
            // The write is Kairos's own, not a change to be reported.
            crate::trust::note_write(&self.root);
        }
        result
    }

    fn execute_inner(&self, input: &Value) -> Result<String, String> {
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        let command = field("command").ok_or("Error: missing `command`")?;
        let name = field("name").ok_or("Error: missing `name`")?;
        match command {
            "view" => match field("path").filter(|p| !p.trim().is_empty()) {
                Some(path) => self.read_support(name, path),
                None => self.view_with_files(name),
            },
            "save" => self.save(
                name,
                field("description").ok_or("Error: missing `description`")?,
                field("content").ok_or("Error: missing `content`")?,
            ),
            "delete" => self.delete(name),
            other => {
                Err(format!("Error: unknown command `{other}`; use `view`, `save` or `delete`"))
            }
        }
    }

    /// Saved skills, most recently updated first. Folders without a valid
    /// name or a readable `SKILL.md` are skipped.
    pub fn list(&self) -> Vec<SkillInfo> {
        let Ok(entries) = fs::read_dir(&self.root) else { return Vec::new() };
        let mut skills: Vec<SkillInfo> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_owned();
                let file = self.dir(&name).ok()?.join(FILE_NAME);
                let meta = fs::symlink_metadata(&file).ok().filter(|m| m.is_file())?;
                let text = fs::read_to_string(&file).ok()?;
                let description = parse(&text).map(|(_, d, _)| d).unwrap_or_default();
                Some(SkillInfo { name, description, updated: meta.modified().ok()? })
            })
            .collect();
        skills.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.name.cmp(&b.name)));
        skills
    }

    /// A saved skill's description and Markdown instructions.
    pub fn read(&self, name: &str) -> Result<(String, String), String> {
        let text = self.view(name)?;
        parse(&text)
            .map(|(_, description, body)| (description, body))
            .ok_or_else(|| format!("Error: skill `{name}` has no readable header"))
    }

    /// `SKILL.md` as Claude reads it: followed by the list of supporting files, if any.
    fn view_with_files(&self, name: &str) -> Result<String, String> {
        let mut text = self.view(name)?;
        let files = self.support_files(name).unwrap_or_default();
        if !files.is_empty() {
            text.push_str(
                "\n\n---\nSupporting files of this skill (read one with `view` and `path`):",
            );
            for file in &files {
                text.push_str(&format!("\n- {} ({} bytes)", file.path, file.size));
            }
        }
        Ok(text)
    }

    /// The plain-text files saved next to `SKILL.md`, sorted by path.
    pub fn support_files(&self, name: &str) -> Result<Vec<SupportFile>, String> {
        let dir = self.dir(name)?;
        let mut found = Vec::new();
        collect_support(&dir, "", 0, &mut found);
        found.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(found)
    }

    /// Reads one supporting file. The path must be one `check_support_path`
    /// accepts and name a plain file inside the skill's own folder.
    pub fn read_support(&self, name: &str, path: &str) -> Result<String, String> {
        let dir = self.dir(name)?;
        check_support_path(path)?;
        let mut file = dir.clone();
        for part in path.split('/') {
            file.push(part);
            // No folder or file on the way may be a link out of the skill.
            if fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(format!("Error: `{path}` is not a file of skill `{name}`"));
            }
        }
        let meta = fs::symlink_metadata(&file)
            .ok()
            .filter(|m| m.is_file())
            .ok_or_else(|| format!("Error: skill `{name}` has no file `{path}`"))?;
        if meta.len() > MAX_SUPPORT_FILE_BYTES as u64 {
            return Err(format!(
                "Error: `{path}` is larger than {} KB",
                MAX_SUPPORT_FILE_BYTES / 1024
            ));
        }
        fs::read_to_string(&file).map_err(|_| format!("Error: `{path}` is not readable text"))
    }

    /// Copies the supporting files of `from` to the skill `to` (used by rename).
    pub fn copy_support(&self, from: &str, to: &str) -> Result<(), String> {
        let files = self.support_files(from)?;
        let target = self.dir(to)?;
        for file in files {
            let text = self.read_support(from, &file.path)?;
            let destination = join_support(&target, &file.path);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("Error: cannot copy: {e}"))?;
            }
            fs::write(&destination, text).map_err(|e| format!("Error: cannot copy: {e}"))?;
        }
        crate::trust::note_write(&self.root);
        Ok(())
    }

    /// Writes a skill that came from outside (an imported file), with its
    /// supporting files, all or nothing. Replaces the skill of that name only
    /// when `replace` is set. The change is logged as an `import`.
    pub fn install(&self, skill: &Incoming, replace: bool) -> Result<(), String> {
        let name = skill.name.as_str();
        let dir = self.dir(name)?;
        let description = check_description(&skill.description)?;
        if skill.body.trim().is_empty() {
            return Err("Error: `content` must not be empty".to_owned());
        }
        if skill.body.len() > MAX_BODY_BYTES {
            return Err(format!(
                "Error: skills are limited to {} KB; keep the steps short or split the skill",
                MAX_BODY_BYTES / 1024
            ));
        }
        let mut total = 0;
        if skill.files.len() > MAX_SUPPORT_FILES {
            return Err(format!("Error: at most {MAX_SUPPORT_FILES} supporting files"));
        }
        for (path, text) in &skill.files {
            check_support_path(path)?;
            total += text.len();
            if text.len() > MAX_SUPPORT_FILE_BYTES || total > MAX_SUPPORT_TOTAL_BYTES {
                return Err("Error: supporting files are too large".to_owned());
            }
        }
        let file = dir.join(FILE_NAME);
        let exists = file.is_file();
        if exists && !replace {
            return Err(format!("Error: skill `{name}` already exists"));
        }
        let previous = fs::read(&file).ok();
        // Built beside the target and moved into place, so a failure leaves the old skill whole.
        let staging = self.root.join(format!(".import-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&staging);
        let built = (|| -> std::io::Result<()> {
            fs::create_dir_all(&staging)?;
            let text = format!(
                "---\nname: {name}\ndescription: {description}\n---\n\n{}\n",
                skill.body.trim()
            );
            fs::write(staging.join(FILE_NAME), text)?;
            for (path, text) in &skill.files {
                let destination = join_support(&staging, path);
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(destination, text)?;
            }
            Ok(())
        })();
        if let Err(error) = built {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("Error: cannot import skill `{name}`: {error}"));
        }
        let old = self.root.join(format!(".old-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&old);
        if exists && let Err(error) = fs::rename(&dir, &old) {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("Error: cannot replace skill `{name}`: {error}"));
        }
        if let Err(error) = fs::rename(&staging, &dir) {
            if exists {
                let _ = fs::rename(&old, &dir);
            }
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("Error: cannot import skill `{name}`: {error}"));
        }
        let _ = fs::remove_dir_all(&old);
        let kept = previous.and_then(|bytes| self.keep(name, Version::Bytes(&bytes)));
        self.log("import", name, kept.as_deref());
        crate::trust::note_write(&self.root);
        Ok(())
    }

    fn dir(&self, name: &str) -> Result<PathBuf, String> {
        check_name(name)?;
        let dir = self.root.join(name);
        // A symlinked skill folder could point anywhere.
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("Error: `{name}` is not a valid skill folder"));
        }
        Ok(dir)
    }

    /// The stored `SKILL.md` as written, for export.
    pub fn raw(&self, name: &str) -> Result<String, String> {
        self.view(name)
    }

    fn view(&self, name: &str) -> Result<String, String> {
        let file = self.dir(name)?.join(FILE_NAME);
        fs::read_to_string(&file).map_err(|_| unknown(name))
    }

    fn save(&self, name: &str, description: &str, content: &str) -> Result<String, String> {
        let dir = self.dir(name)?;
        let description = check_description(description)?;
        if content.trim().is_empty() {
            return Err("Error: `content` must not be empty".to_owned());
        }
        if content.len() > MAX_BODY_BYTES {
            return Err(format!(
                "Error: skills are limited to {} KB; keep the steps short or split the skill",
                MAX_BODY_BYTES / 1024
            ));
        }
        let file = dir.join(FILE_NAME);
        let previous = fs::read(&file).ok();
        let text =
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{}\n", content.trim());
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Error: cannot create skill `{name}`: {e}"))?;
        let temporary = dir.join(format!("{FILE_NAME}.tmp"));
        fs::write(&temporary, text)
            .and_then(|()| fs::rename(&temporary, &file))
            .map_err(|e| format!("Error: cannot save skill `{name}`: {e}"))?;
        let kept = previous.and_then(|bytes| self.keep(name, Version::Bytes(&bytes)));
        self.log("save", name, kept.as_deref());
        Ok(format!("Saved skill `{name}`."))
    }

    fn delete(&self, name: &str) -> Result<String, String> {
        let dir = self.dir(name)?;
        let file = dir.join(FILE_NAME);
        if !file.is_file() {
            return Err(unknown(name));
        }
        let kept = fs::read(&file).ok().and_then(|bytes| self.keep(name, Version::Bytes(&bytes)));
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("Error: cannot delete skill `{name}`: {e}"))?;
        self.log("delete", name, kept.as_deref());
        Ok(format!("Deleted skill `{name}`."))
    }

    fn keep(&self, name: &str, version: Version<'_>) -> Option<String> {
        store_version(self.history.as_ref()?, name, version)
    }

    fn log(&self, command: &str, name: &str, previous: Option<&str>) {
        let Some(history) = &self.history else { return };
        let entry = json!({
            "time": history.time,
            "origin": history.origin,
            "task": history.task,
            "command": command,
            "name": name,
            "previous": previous,
        });
        append_log(history, &entry);
    }
}

/// A supporting file of a skill, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportFile {
    /// Relative to the skill's folder, with `/`.
    pub path: String,
    pub size: u64,
}

/// A skill to be installed from outside, already checked by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub name: String,
    pub description: String,
    /// Markdown instructions, without the header.
    pub body: String,
    /// Supporting files: relative path and text.
    pub files: Vec<(String, String)>,
}

fn join_support(base: &Path, path: &str) -> PathBuf {
    path.split('/').fold(base.to_path_buf(), |dir, part| dir.join(part))
}

fn collect_support(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<SupportFile>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.filter_map(Result::ok) {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        if kind.is_dir() && depth + 1 < MAX_SUPPORT_DEPTH {
            collect_support(&entry.path(), &path, depth + 1, out);
        } else if kind.is_file() && check_support_path(&path).is_ok() {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(SupportFile { path, size });
        }
    }
}

/// Whether `path` may name a supporting file: relative, `/`-separated, at most
/// three levels, plain names only, a text extension, and not `SKILL.md` itself.
pub fn check_support_path(path: &str) -> Result<(), String> {
    let bad = || Err(format!("Error: invalid file path `{}`", shorten(path, 60)));
    let parts: Vec<&str> = path.split('/').collect();
    if parts.is_empty() || parts.len() > MAX_SUPPORT_DEPTH {
        return bad();
    }
    for part in &parts {
        let valid = !part.is_empty()
            && part.chars().count() <= MAX_SUPPORT_NAME_CHARS
            && !part.starts_with('.')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !valid {
            return bad();
        }
    }
    let file = parts[parts.len() - 1];
    let extension = file.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    if file.eq_ignore_ascii_case(FILE_NAME)
        || !extension.is_some_and(|e| SUPPORT_EXTENSIONS.contains(&e.as_str()))
    {
        return bad();
    }
    Ok(())
}

/// The header of a skill file as written by other tools: only `name` and
/// `description` are read; everything else is reported but not kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Header {
    pub name: Option<String>,
    /// On one line, whitespace collapsed.
    pub description: Option<String>,
    /// Other top-level keys found in the header.
    pub other_keys: Vec<String>,
    /// Markdown after the header.
    pub body: String,
}

/// Reads a `SKILL.md` leniently: quoted and folded (`>`, `|`) descriptions, CRLF
/// line ends and a byte-order mark are accepted.
pub fn parse_header(text: &str) -> Result<Header, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let rest = text
        .strip_prefix("---\n")
        .ok_or("the file must start with a `---` header holding name and description")?;
    let mut head = Vec::new();
    let mut body = None;
    let mut lines = rest.split('\n');
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            body = Some(lines.collect::<Vec<_>>().join("\n"));
            break;
        }
        head.push(line);
    }
    let body = body.ok_or("the header is not closed with `---`")?;
    let mut header = Header { body: body.trim().to_owned(), ..Header::default() };
    let mut at = 0;
    while at < head.len() {
        let line = head[at];
        at += 1;
        let indented = line.starts_with([' ', '\t']);
        if line.trim().is_empty() || indented || line.trim_start().starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let key = key.trim().to_owned();
        let value = value.trim();
        let mut parts = vec![value.to_owned()];
        // Continuation lines belong to this key.
        while at < head.len() && (head[at].starts_with([' ', '\t']) || head[at].trim().is_empty()) {
            parts.push(head[at].trim().to_owned());
            at += 1;
        }
        let joined =
            if value.starts_with(['>', '|']) { parts[1..].join(" ") } else { parts.join(" ") };
        let joined = unquote(joined.trim());
        let single_line: String = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        match key.as_str() {
            "name" => header.name = Some(single_line),
            "description" => header.description = Some(single_line),
            _ => header.other_keys.push(key),
        }
    }
    Ok(header)
}

fn unquote(value: &str) -> String {
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            let inner = &value[1..value.len() - 1];
            return if quote == '"' {
                inner.replace("\\\"", "\"").replace("\\\\", "\\")
            } else {
                inner.replace("''", "'")
            };
        }
    }
    value.to_owned()
}

fn unknown(name: &str) -> String {
    format!("Error: no skill named `{name}`")
}

/// Lowercase letters, digits and single hyphens inside; at most 64 chars.
pub fn check_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.chars().count() <= MAX_NAME_CHARS
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "Error: invalid skill name `{}`; use lowercase letters, digits and hyphens, up to {MAX_NAME_CHARS} characters, not starting or ending with a hyphen",
            shorten(name, 40)
        ))
    }
}

fn check_description(description: &str) -> Result<&str, String> {
    let description = description.trim();
    if description.is_empty() {
        return Err("Error: `description` must not be empty".to_owned());
    }
    if description.chars().any(char::is_control) {
        return Err("Error: `description` must be a single line of plain text".to_owned());
    }
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(format!(
            "Error: `description` is limited to {MAX_DESCRIPTION_CHARS} characters; say what the skill does and when to use it"
        ));
    }
    Ok(description)
}

/// Splits a skill file into name, description and body.
pub fn parse(text: &str) -> Option<(String, String, String)> {
    let rest =
        text.strip_prefix("---")?.strip_prefix(['\n']).or_else(|| text.strip_prefix("---\r\n"))?;
    let (head, body) = rest.split_once("\n---")?;
    let (mut name, mut description) = (None, None);
    for line in head.lines() {
        if let Some((key, value)) = line.split_once(':') {
            match key.trim() {
                "name" => name = Some(value.trim().to_owned()),
                "description" => description = Some(value.trim().to_owned()),
                _ => {}
            }
        }
    }
    let body = body.split_once('\n').map_or("", |(_, b)| b).trim().to_owned();
    Some((name?, description?, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Skills) {
        let dir = tempfile::tempdir().expect("temp dir");
        let skills = Skills::new(dir.path().join("skills"));
        (dir, skills)
    }

    fn with_history(dir: &tempfile::TempDir) -> Skills {
        let root = dir.path().join("skills");
        let history = History {
            dir: history_dir(&root).expect("parent"),
            time: "2026-11-20T09:00:00+09:00".to_owned(),
            task: Some("task-1".to_owned()),
            origin: Some("claude".to_owned()),
        };
        Skills::new(root).with_history(history)
    }

    fn save(
        skills: &Skills,
        name: &str,
        description: &str,
        content: &str,
    ) -> Result<String, String> {
        skills.execute(&json!({
            "command": "save", "name": name, "description": description, "content": content
        }))
    }

    fn view(skills: &Skills, name: &str) -> Result<String, String> {
        skills.execute(&json!({"command": "view", "name": name}))
    }

    #[test]
    fn save_view_and_delete_round_trip() {
        let (dir, skills) = setup();
        save(
            &skills,
            "export-pdf",
            "Export a doc to PDF. Use when asked for a PDF.",
            "1. Open it\n2. Export",
        )
        .expect("save");
        let text = view(&skills, "export-pdf").expect("view");
        assert!(text.starts_with("---\nname: export-pdf\ndescription: Export a doc to PDF."));
        let (name, description, body) = parse(&text).expect("frontmatter");
        assert_eq!(name, "export-pdf");
        assert_eq!(description, "Export a doc to PDF. Use when asked for a PDF.");
        assert_eq!(body, "1. Open it\n2. Export");
        assert!(dir.path().join("skills/export-pdf/SKILL.md").is_file());

        save(&skills, "export-pdf", "Better.", "new steps").expect("replace");
        assert!(view(&skills, "export-pdf").expect("view").contains("new steps"));

        skills.execute(&json!({"command": "delete", "name": "export-pdf"})).expect("delete");
        assert!(!dir.path().join("skills/export-pdf").exists());
        assert!(view(&skills, "export-pdf").expect_err("gone").contains("no skill named"));
        assert!(
            skills.execute(&json!({"command": "delete", "name": "export-pdf"})).is_err(),
            "deleting twice fails"
        );
    }

    #[test]
    fn rejects_bad_names_and_traversal() {
        let (dir, skills) = setup();
        for name in [
            "",
            "Upper",
            "has space",
            "a/b",
            "..",
            "../x",
            "a\\b",
            "-lead",
            "trail-",
            "under_score",
            "한글",
            &"a".repeat(65),
        ] {
            assert!(save(&skills, name, "d", "c").is_err(), "saved {name:?}");
            assert!(view(&skills, name).is_err(), "viewed {name:?}");
            assert!(skills.execute(&json!({"command": "delete", "name": name})).is_err());
        }
        assert!(save(&skills, &"a".repeat(64), "d", "c").is_ok());
        assert!(!dir.path().join("x").exists());
        assert!(skills.execute(&json!({"command": "view"})).is_err());
        assert!(skills.execute(&json!({"command": "rename", "name": "a"})).is_err());
    }

    #[test]
    fn enforces_field_limits() {
        let (_dir, skills) = setup();
        assert!(save(&skills, "a", "", "c").is_err());
        assert!(save(&skills, "a", "two\nlines", "c").is_err());
        assert!(save(&skills, "a", &"d".repeat(301), "c").is_err());
        assert!(save(&skills, "a", &"d".repeat(300), "c").is_ok());
        assert!(save(&skills, "b", "d", "  \n").is_err());
        assert!(save(&skills, "b", "d", &"x".repeat(MAX_BODY_BYTES + 1)).is_err());
        assert!(save(&skills, "b", "d", &"x".repeat(MAX_BODY_BYTES)).is_ok());
        assert!(skills.list().iter().all(|s| s.name != "c"));
    }

    #[test]
    fn symlinked_skill_folders_are_refused() {
        #[cfg(unix)]
        {
            let (dir, skills) = setup();
            let outside = dir.path().join("outside");
            fs::create_dir_all(&outside).expect("outside");
            fs::write(outside.join("SKILL.md"), "secret").expect("file");
            fs::create_dir_all(dir.path().join("skills")).expect("root");
            std::os::unix::fs::symlink(&outside, dir.path().join("skills/link")).expect("link");
            assert!(view(&skills, "link").is_err());
            assert!(save(&skills, "link", "d", "c").is_err());
            assert!(skills.list().is_empty());
        }
    }

    #[test]
    fn lists_newest_first_and_skips_strays() {
        let (dir, skills) = setup();
        save(&skills, "older", "First one", "a").expect("save");
        save(&skills, "newer", "Second one", "b").expect("save");
        let root = dir.path().join("skills");
        let set = |name: &str, secs: u64| {
            let file = fs::File::options()
                .write(true)
                .open(root.join(name).join("SKILL.md"))
                .expect("open");
            file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                .expect("mtime");
        };
        set("older", 1_000);
        set("newer", 2_000);
        fs::create_dir_all(root.join("Bad Name")).expect("stray");
        fs::write(root.join("Bad Name/SKILL.md"), "x").expect("stray file");
        fs::create_dir_all(root.join("empty")).expect("empty");
        fs::write(root.join("note.txt"), "x").expect("file");

        let listed = skills.list();
        let names: Vec<&str> = listed.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["newer", "older"]);
        assert_eq!(listed[0].description, "Second one");
        assert!(Skills::new(dir.path().join("missing")).list().is_empty());
    }

    #[test]
    fn hand_written_files_are_listed_and_viewed() {
        let (dir, skills) = setup();
        let folder = dir.path().join("skills/manual");
        fs::create_dir_all(&folder).expect("dir");
        fs::write(
            folder.join("SKILL.md"),
            "---\r\nname: manual\r\ndescription: By hand\r\n---\r\nSteps\r\n",
        )
        .expect("file");
        assert_eq!(skills.list()[0].description, "By hand");
        assert!(view(&skills, "manual").expect("view").contains("Steps"));
    }

    #[test]
    fn changes_are_logged_and_previous_versions_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let skills = with_history(&dir);
        save(&skills, "report", "Make the report", "v1").expect("create");
        save(&skills, "report", "Make the report", "v2").expect("replace");
        view(&skills, "report").expect("view");
        skills.execute(&json!({"command": "delete", "name": "report"})).expect("delete");
        assert!(save(&skills, "Bad", "d", "c").is_err());

        let versions = dir.path().join("skills-history/versions");
        let mut kept: Vec<(String, String)> = fs::read_dir(&versions)
            .expect("versions")
            .filter_map(Result::ok)
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read_to_string(e.path()).expect("read"),
                )
            })
            .collect();
        kept.sort();
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!(kept[0].0.ends_with("-report") && kept[0].1.contains("v1"));
        assert!(kept[1].1.contains("v2"));

        let log = fs::read_to_string(dir.path().join("skills-history/log.jsonl")).expect("log");
        let lines: Vec<Value> =
            log.lines().map(|l| serde_json::from_str(l).expect("json")).collect();
        let commands: Vec<&str> = lines.iter().filter_map(|e| e["command"].as_str()).collect();
        assert_eq!(commands, ["save", "save", "delete"], "view and failures are not logged");
        assert_eq!(lines[0]["task"], "task-1");
        assert_eq!(lines[0]["name"], "report");
        assert!(lines[0]["previous"].is_null());
        assert_eq!(lines[1]["previous"], format!("versions/{}", kept[0].0));
        assert_eq!(lines[2]["previous"], format!("versions/{}", kept[1].0));
    }

    fn incoming(name: &str, files: &[(&str, &str)]) -> Incoming {
        Incoming {
            name: name.to_owned(),
            description: "Imported skill".to_owned(),
            body: "1. Do it".to_owned(),
            files: files.iter().map(|(p, t)| ((*p).to_owned(), (*t).to_owned())).collect(),
        }
    }

    #[test]
    fn installed_skills_keep_supporting_files_that_view_can_list_and_read() {
        let dir = tempfile::tempdir().expect("temp dir");
        let skills = with_history(&dir);
        skills
            .install(&incoming("ref", &[("refs/api.md", "# API"), ("notes.txt", "n")]), false)
            .expect("install");
        let listed = view(&skills, "ref").expect("view");
        assert!(listed.contains("1. Do it"));
        assert!(
            listed.contains("- notes.txt (1 bytes)") && listed.contains("- refs/api.md (5 bytes)")
        );
        let read = skills
            .execute(&json!({"command": "view", "name": "ref", "path": "refs/api.md"}))
            .expect("support file");
        assert_eq!(read, "# API");
        // The plain read the UI uses is not cluttered by the listing.
        let (description, body) = skills.read("ref").expect("read");
        assert_eq!(description, "Imported skill");
        assert_eq!(body, "1. Do it");
        assert_eq!(skills.list().len(), 1);

        // Saving again keeps the files; replacing needs the flag and drops the old ones.
        save(&skills, "ref", "Edited", "new").expect("save keeps files");
        assert_eq!(skills.support_files("ref").expect("files").len(), 2);
        assert!(
            skills
                .install(&incoming("ref", &[]), false)
                .expect_err("exists")
                .contains("already exists")
        );
        skills.install(&incoming("ref", &[("other.md", "o")]), true).expect("replace");
        let files: Vec<String> =
            skills.support_files("ref").expect("files").into_iter().map(|f| f.path).collect();
        assert_eq!(files, ["other.md"]);

        let log = fs::read_to_string(dir.path().join("skills-history/log.jsonl")).expect("log");
        let commands: Vec<String> = log
            .lines()
            .map(|l| {
                serde_json::from_str::<Value>(l).expect("json")["command"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect();
        assert_eq!(commands, ["import", "save", "import"]);
        assert!(
            dir.path()
                .join("skills")
                .read_dir()
                .expect("dir")
                .all(|e| { !e.expect("entry").file_name().to_string_lossy().starts_with('.') }),
            "no staging folders are left behind"
        );
    }

    #[test]
    fn supporting_file_paths_are_checked_when_read_and_installed() {
        let (dir, skills) = setup();
        skills.install(&incoming("safe", &[("a.md", "x")]), false).expect("install");
        fs::write(dir.path().join("secret.md"), "secret").expect("secret");
        for path in [
            "../secret.md",
            "../../secret.md",
            "/etc/passwd",
            "C:\\x.md",
            "a/../a.md",
            "./a.md",
            "SKILL.md",
            "skill.md",
            ".hidden.md",
            "run.sh",
            "tool.exe",
            "noextension",
            "a/b/c/d.md",
            "sp ace.md",
        ] {
            assert!(
                skills.execute(&json!({"command": "view", "name": "safe", "path": path})).is_err(),
                "read {path:?}"
            );
            assert!(
                skills.install(&incoming("bad", &[(path, "x")]), false).is_err(),
                "installed {path:?}"
            );
        }
        assert!(skills.list().iter().all(|s| s.name != "bad"));
        assert!(
            skills
                .execute(&json!({"command": "view", "name": "safe", "path": "missing.md"}))
                .is_err()
        );
        assert!(
            skills.execute(&json!({"command": "view", "name": "../x", "path": "a.md"})).is_err()
        );
    }

    #[test]
    fn install_enforces_the_limits_before_writing() {
        let (dir, skills) = setup();
        let big = "x".repeat(MAX_SUPPORT_FILE_BYTES + 1);
        assert!(skills.install(&incoming("big", &[("a.md", &big)]), false).is_err());
        let many: Vec<(String, String)> =
            (0..=MAX_SUPPORT_FILES).map(|i| (format!("f{i}.md"), "x".to_owned())).collect();
        let refs: Vec<(&str, &str)> = many.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
        assert!(skills.install(&incoming("many", &refs), false).is_err());
        let half = "x".repeat(MAX_SUPPORT_FILE_BYTES);
        let over: Vec<(String, String)> =
            (0..5).map(|i| (format!("f{i}.md"), half.clone())).collect();
        let refs: Vec<(&str, &str)> = over.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
        assert!(skills.install(&incoming("total", &refs), false).is_err());
        let mut bad = incoming("Bad Name", &[]);
        assert!(skills.install(&bad, false).is_err());
        bad.name = "ok-name".to_owned();
        bad.description = "two\nlines".to_owned();
        assert!(skills.install(&bad, false).is_err());
        bad.description = "fine".to_owned();
        bad.body = "x".repeat(MAX_BODY_BYTES + 1);
        assert!(skills.install(&bad, false).is_err());
        assert!(!dir.path().join("skills").exists() || skills.list().is_empty());
    }

    #[test]
    fn headers_written_by_other_tools_are_read_leniently() {
        let folded = "---\r\nname: pdf-tools\r\ndescription: >\r\n  Work with PDF files.\r\n  Use when asked.\r\nlicense: MIT\r\nallowed-tools: Bash\r\nmetadata:\r\n  author: me\r\n---\r\n\r\n# Steps\r\n1. Go\r\n";
        let header = parse_header(folded).expect("header");
        assert_eq!(header.name.as_deref(), Some("pdf-tools"));
        assert_eq!(header.description.as_deref(), Some("Work with PDF files. Use when asked."));
        assert_eq!(header.other_keys, ["license", "allowed-tools", "metadata"]);
        assert_eq!(header.body, "# Steps\n1. Go");

        let quoted = "\u{feff}---\nname: \"quoted\"\ndescription: 'It''s quoted: yes'\n---\nBody";
        let header = parse_header(quoted).expect("header");
        assert_eq!(header.name.as_deref(), Some("quoted"));
        assert_eq!(header.description.as_deref(), Some("It's quoted: yes"));

        assert!(parse_header("no header").is_err());
        assert!(parse_header("---\nname: x\nstill open").is_err());
        let missing = parse_header("---\nname: x\n---\nb").expect("header");
        assert_eq!(missing.description, None);
    }

    #[test]
    fn copy_support_carries_files_to_a_renamed_skill() {
        let (_dir, skills) = setup();
        skills.install(&incoming("old", &[("refs/a.md", "a")]), false).expect("install");
        save(&skills, "new", "d", "c").expect("save");
        skills.copy_support("old", "new").expect("copy");
        assert_eq!(
            skills
                .execute(&json!({"command": "view", "name": "new", "path": "refs/a.md"}))
                .expect("read"),
            "a"
        );
    }

    #[test]
    fn previews_describe_changes_only() {
        let save_input = json!({
            "command": "save", "name": "a", "description": "Does a", "content": "x".repeat(50)
        });
        let preview = write_preview(&save_input, 10).expect("preview");
        assert!(preview.starts_with("save skill `a`\ndescription: Does a\nxxxxxxxxxx…"));
        assert!(preview.contains("40 more characters"));
        assert_eq!(
            write_preview(&json!({"command": "delete", "name": "a"}), 10).as_deref(),
            Some("delete skill `a`")
        );
        assert!(write_preview(&json!({"command": "view", "name": "a"}), 10).is_none());
        assert!(write_preview(&json!({"command": "save", "name": "a"}), 10).is_none());
        assert!(is_write(&save_input) && !is_write(&json!({"command": "view"})));
    }
}
