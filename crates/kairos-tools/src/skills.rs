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
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        let command = field("command").ok_or("Error: missing `command`")?;
        let name = field("name").ok_or("Error: missing `name`")?;
        match command {
            "view" => self.view(name),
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

    fn dir(&self, name: &str) -> Result<PathBuf, String> {
        check_name(name)?;
        let dir = self.root.join(name);
        // A symlinked skill folder could point anywhere.
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("Error: `{name}` is not a valid skill folder"));
        }
        Ok(dir)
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
