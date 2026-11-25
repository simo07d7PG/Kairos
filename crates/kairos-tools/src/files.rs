//! The file tools: move, rename, copy, make a folder, and hold (the delete that can be taken
//! back). Each change is recorded in the run's undo record before the call returns, so the
//! owner can reverse a report's changes. None of them ever overwrites: a target that exists
//! is refused, and the model is told to choose another name or hold the old one first.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{
    held::HeldStore,
    undo::{self, Change, Journal},
};

pub const MOVE_TOOL: &str = "file_move";
pub const RENAME_TOOL: &str = "file_rename";
pub const COPY_TOOL: &str = "file_copy";
pub const MKDIR_TOOL: &str = "file_mkdir";
pub const HOLD_TOOL: &str = "file_hold";
/// Every file tool.
pub const TOOLS: [&str; 5] = [COPY_TOOL, HOLD_TOOL, MKDIR_TOOL, MOVE_TOOL, RENAME_TOOL];
/// Most items one call may move, copy or hold.
pub const MAX_ITEMS: usize = 200;

pub fn is_file_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

const UNDO_NOTE: &str = "The owner can undo this from your report.";

pub fn definitions() -> Vec<Value> {
    let path = |what: &str| json!({"type": "string", "description": what});
    vec![
        json!({
            "name": MOVE_TOOL,
            "description": format!(
                "Move files or folders. Use it to tidy folders and to put files where they belong. \
                 Paths are absolute or relative to the working folder. When `to` is an existing folder the \
                 item moves into it under its own name; otherwise `to` is the new path (missing folders are \
                 made). It never overwrites: an item whose target exists is not moved; choose another name or \
                 put the old one aside with {HOLD_TOOL} first. Up to {MAX_ITEMS} moves per call. It runs \
                 without asking and is recorded so the owner can undo it."
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "moves": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {"from": path("What to move."), "to": path("Where to.")},
                            "required": ["from", "to"],
                        },
                    },
                },
                "required": ["moves"],
            },
        }),
        json!({
            "name": RENAME_TOOL,
            "description": "Rename one file or folder in place. `new_name` is a name only, without a folder. \
                It never overwrites. It runs without asking and is recorded so the owner can undo it.",
            "input_schema": {
                "type": "object",
                "properties": {"path": path("The file or folder."), "new_name": path("The new name.")},
                "required": ["path", "new_name"],
            },
        }),
        json!({
            "name": COPY_TOOL,
            "description": "Copy a file or a folder with everything in it. When `to` is an existing folder the \
                copy goes into it under its own name. It never overwrites. It runs without asking and is \
                recorded so the owner can undo it.",
            "input_schema": {
                "type": "object",
                "properties": {"from": path("What to copy."), "to": path("Where to.")},
                "required": ["from", "to"],
            },
        }),
        json!({
            "name": MKDIR_TOOL,
            "description": "Make a folder (and the folders above it that are missing). It runs without asking \
                and is recorded so the owner can undo it.",
            "input_schema": {
                "type": "object",
                "properties": {"path": path("The folder to make.")},
                "required": ["path"],
            },
        }),
        json!({
            "name": HOLD_TOOL,
            "description": format!(
                "Put files or folders aside instead of deleting them: they move to Kairos's held store, \
                 where the owner can restore them for 30 days. This is how you delete: there is no permanent \
                 delete, and shell commands that delete are refused. Up to {MAX_ITEMS} paths per call. It runs \
                 without asking and is recorded so the owner can undo it."
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "What to put aside."},
                    "why": {"type": "string", "description": "One short line the owner sees, in his language."},
                },
                "required": ["paths"],
            },
        }),
    ]
}

/// What the file tools act within.
pub struct Places<'a> {
    pub workdir: &'a Path,
    pub held: &'a HeldStore,
    /// The run's undo record; without one, nothing is recorded (a plain `kairos run`).
    pub journal: Option<&'a Journal>,
    /// Who acts: the job id or the desk wake, for the held store.
    pub by: &'a str,
    /// Places the tools never touch: Kairos's own state.
    pub protected: &'a [PathBuf],
}

impl Places<'_> {
    fn resolve(&self, raw: &str) -> Result<PathBuf, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("a path is empty".to_owned());
        }
        let path = Path::new(raw);
        let joined = if path.is_absolute() { path.to_path_buf() } else { self.workdir.join(path) };
        Ok(undo::absolute(&joined))
    }

    /// Refuses roots, the home folder itself, Kairos's own state and the held store.
    fn check(&self, path: &Path) -> Result<(), String> {
        if path.parent().is_none() || path.file_name().is_none() {
            return Err(format!("{} is a root folder; it is never moved", path.display()));
        }
        if let Some(home) = home_dir()
            && undo::absolute(&home) == *path
        {
            return Err("the home folder itself is never moved".to_owned());
        }
        if self.held.contains(path) {
            return Err(format!("{} is in the held store; the owner restores it", path.display()));
        }
        for place in self.protected {
            let place = undo::absolute(place);
            if path.starts_with(&place) || place.starts_with(path) {
                return Err(format!(
                    "{} is Kairos's own state; the file tools do not touch it",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    /// Records the folders a call made, outermost first, so undo removes exactly those.
    fn record_made(&self, made: &[PathBuf]) -> Result<(), String> {
        for folder in made {
            self.record(Change::Made { path: folder.display().to_string() })?;
        }
        Ok(())
    }

    fn record(&self, change: Change) -> Result<(), String> {
        match self.journal {
            Some(journal) => journal
                .record(change)
                .map(|_| ())
                .map_err(|e| format!("done, but the undo record could not be written: {e}")),
            None => Ok(()),
        }
    }
}

/// The folders of `path` that do not exist yet, outermost first (`path` itself included).
fn missing_dirs(path: &Path) -> Vec<PathBuf> {
    let mut missing = Vec::new();
    let mut at = Some(path);
    while let Some(dir) = at.filter(|dir| std::fs::symlink_metadata(dir).is_err()) {
        missing.push(dir.to_path_buf());
        at = dir.parent();
    }
    missing.reverse();
    missing
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Runs a file tool. `Err` only when nothing was done.
pub fn run(places: &Places<'_>, name: &str, input: &Value) -> Result<String, String> {
    let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    match name {
        MOVE_TOOL => {
            let moves = input
                .get("moves")
                .and_then(Value::as_array)
                .filter(|m| !m.is_empty())
                .ok_or("`moves` must be a non-empty list of {from, to}.")?;
            if moves.len() > MAX_ITEMS {
                return Err(format!("At most {MAX_ITEMS} moves per call."));
            }
            let pairs: Vec<(String, String)> = moves
                .iter()
                .map(|m| {
                    let text = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
                    (text("from"), text("to"))
                })
                .collect();
            batch(pairs.iter().map(|(from, to)| move_one(places, from, to, false)).collect())
        }
        RENAME_TOOL => {
            let new_name = field("new_name");
            let new_name = new_name.trim();
            if new_name.is_empty()
                || new_name.contains(['/', '\\'])
                || matches!(new_name, "." | "..")
            {
                return Err("`new_name` must be a plain name, without a folder.".to_owned());
            }
            let from = places.resolve(&field("path"))?;
            let to = from.with_file_name(new_name);
            move_one(places, &from.display().to_string(), &to.display().to_string(), true)
                .map(|line| format!("{line}\n{UNDO_NOTE}"))
        }
        COPY_TOOL => copy_one(places, &field("from"), &field("to"))
            .map(|line| format!("{line}\n{UNDO_NOTE}")),
        MKDIR_TOOL => {
            let path = places.resolve(&field("path"))?;
            places.check(&path)?;
            if path.is_dir() {
                return Ok(format!("{} already exists.", path.display()));
            }
            if undo::absolute(&path).exists() {
                return Err(format!("{} exists and is not a folder.", path.display()));
            }
            let missing = missing_dirs(&path);
            std::fs::create_dir_all(&path)
                .map_err(|e| format!("Cannot make {}: {e}", path.display()))?;
            places.record_made(&missing)?;
            Ok(format!("Made {}.\n{UNDO_NOTE}", path.display()))
        }
        HOLD_TOOL => {
            let raw: Vec<String> = input
                .get("paths")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            if raw.is_empty() {
                return Err("`paths` must be a non-empty list.".to_owned());
            }
            if raw.len() > MAX_ITEMS {
                return Err(format!("At most {MAX_ITEMS} paths per call."));
            }
            let mut lines = Vec::new();
            let mut wanted = Vec::new();
            for item in &raw {
                match places.resolve(item).and_then(|p| places.check(&p).map(|()| p)) {
                    Ok(path) if std::fs::symlink_metadata(&path).is_ok() => wanted.push(path),
                    Ok(path) => lines.push(format!("Not held: {} does not exist.", path.display())),
                    Err(error) => lines.push(format!("Not held: {error}.")),
                }
            }
            if wanted.is_empty() {
                return Err(lines.join("\n"));
            }
            let why = field("why");
            let (manifest, failed) = places.held.hold(&wanted, places.by, why.trim())?;
            for (path, error) in &failed {
                lines.push(format!("Not held: {}: {error}.", path.display()));
            }
            if !manifest.items.is_empty() {
                let items: Vec<String> =
                    manifest.items.iter().map(|item| item.original.clone()).collect();
                places.record(Change::Held { held: manifest.id.clone(), items: items.clone() })?;
                lines.insert(
                    0,
                    format!(
                        "Held {} item(s) in the held store ({}): {}. Nothing was deleted; the owner can restore them.",
                        items.len(),
                        manifest.id,
                        items.join(", ")
                    ),
                );
            } else {
                return Err(lines.join("\n"));
            }
            Ok(lines.join("\n"))
        }
        other => Err(format!("Unknown file tool `{other}`.")),
    }
}

/// Joins the lines of a batch; an error only when every item failed.
fn batch(results: Vec<Result<String, String>>) -> Result<String, String> {
    let done = results.iter().filter(|r| r.is_ok()).count();
    let lines: Vec<String> = results
        .into_iter()
        .map(|r| match r {
            Ok(line) => line,
            Err(line) => format!("Not done: {line}"),
        })
        .collect();
    let text = format!("{}\n{UNDO_NOTE}", lines.join("\n"));
    if done == 0 { Err(lines.join("\n")) } else { Ok(text) }
}

/// The target of a move or copy: into `to` when it is a folder that exists.
fn target(places: &Places<'_>, from: &Path, to: &str, rename: bool) -> Result<PathBuf, String> {
    let to = places.resolve(to)?;
    if !rename
        && to.is_dir()
        && let Some(name) = from.file_name()
    {
        return Ok(to.join(name));
    }
    Ok(to)
}

fn move_one(places: &Places<'_>, from: &str, to: &str, rename: bool) -> Result<String, String> {
    let from = places.resolve(from)?;
    places.check(&from)?;
    if std::fs::symlink_metadata(&from).is_err() {
        return Err(format!("{} does not exist", from.display()));
    }
    let to = target(places, &from, to, rename)?;
    places.check(&to)?;
    if to == from {
        return Err(format!("{} is already there", from.display()));
    }
    if to.starts_with(&from) {
        return Err(format!("{} cannot move into itself", from.display()));
    }
    if std::fs::symlink_metadata(&to).is_ok() {
        return Err(format!(
            "{} already exists; choose another name, or put it aside with {HOLD_TOOL} first",
            to.display()
        ));
    }
    let made = to.parent().map(missing_dirs).unwrap_or_default();
    undo::move_path(&from, &to).map_err(|e| format!("cannot move {}: {e}", from.display()))?;
    let after = undo::fingerprint(&to).map_err(|e| format!("moved, but cannot read it: {e}"))?;
    places.record_made(&made)?;
    places.record(Change::Moved {
        from: from.display().to_string(),
        to: to.display().to_string(),
        after,
    })?;
    Ok(format!("Moved {} to {}.", from.display(), to.display()))
}

fn copy_one(places: &Places<'_>, from: &str, to: &str) -> Result<String, String> {
    let from = places.resolve(from)?;
    if std::fs::metadata(&from).is_err() {
        return Err(format!("{} does not exist.", from.display()));
    }
    let to = target(places, &from, to, false)?;
    places.check(&to)?;
    if to.starts_with(&from) {
        return Err(format!("{} cannot be copied into itself.", from.display()));
    }
    if std::fs::symlink_metadata(&to).is_ok() {
        return Err(format!("{} already exists; choose another name.", to.display()));
    }
    let made = to.parent().map(missing_dirs).unwrap_or_default();
    undo::copy_path(&from, &to).map_err(|e| format!("Cannot copy {}: {e}", from.display()))?;
    let after = undo::fingerprint(&to).map_err(|e| format!("Copied, but cannot read it: {e}"))?;
    places.record_made(&made)?;
    places.record(Change::Copied { to: to.display().to_string(), after })?;
    Ok(format!("Copied {} to {}.", from.display(), to.display()))
}

/// The paths a file tool's input names, for describing the call.
pub fn summary(name: &str, input: &Value) -> String {
    let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    match name {
        MOVE_TOOL => {
            let moves = input.get("moves").and_then(Value::as_array).cloned().unwrap_or_default();
            match moves.as_slice() {
                [one] => format!(
                    "{} → {}",
                    one["from"].as_str().unwrap_or(""),
                    one["to"].as_str().unwrap_or("")
                ),
                many => format!("{} items", many.len()),
            }
        }
        RENAME_TOOL => format!("{} → {}", field("path"), field("new_name")),
        COPY_TOOL => format!("{} → {}", field("from"), field("to")),
        MKDIR_TOOL => field("path"),
        HOLD_TOOL => {
            let paths = input.get("paths").and_then(Value::as_array).cloned().unwrap_or_default();
            match paths.as_slice() {
                [one] => one.as_str().unwrap_or("").to_owned(),
                many => format!("{} items", many.len()),
            }
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Setup {
        _temp: tempfile::TempDir,
        work: PathBuf,
        data: PathBuf,
        held: HeldStore,
        journal: Journal,
    }

    fn setup() -> Setup {
        let temp = tempfile::tempdir().expect("temp dir");
        let work = undo::absolute(&temp.path().join("work"));
        let data = undo::absolute(&temp.path().join("data"));
        fs::create_dir_all(&work).expect("work");
        let held = HeldStore::new(&data);
        let journal = Journal::new(undo::path_for(&data, "job-1"));
        Setup { _temp: temp, work, data, held, journal }
    }

    fn places(setup: &Setup) -> Places<'_> {
        Places {
            workdir: &setup.work,
            held: &setup.held,
            journal: Some(&setup.journal),
            by: "job-1",
            protected: std::slice::from_ref(&setup.data),
        }
    }

    #[test]
    fn tidying_a_folder_is_recorded_and_undo_puts_everything_back() {
        let setup = setup();
        let places = places(&setup);
        for name in ["견적서.pdf", "사진.jpg", "setup.exe"] {
            fs::write(setup.work.join(name), name).expect("file");
        }
        run(&places, MKDIR_TOOL, &json!({"path": "문서/2026"})).expect("mkdir");
        run(
            &places,
            MOVE_TOOL,
            &json!({"moves": [
                {"from": "견적서.pdf", "to": "문서/2026"},
                {"from": "사진.jpg", "to": "사진/여름.jpg"},
                {"from": "없는.pdf", "to": "문서"},
            ]}),
        )
        .expect("two of three moved");
        assert!(setup.work.join("문서/2026/견적서.pdf").exists());
        assert!(setup.work.join("사진/여름.jpg").exists());
        let held = run(&places, HOLD_TOOL, &json!({"paths": ["setup.exe"], "why": "설치 파일"}))
            .expect("hold");
        assert!(held.contains("Nothing was deleted"), "{held}");
        assert!(!setup.work.join("setup.exe").exists());
        run(&places, RENAME_TOOL, &json!({"path": "문서", "new_name": "서류"})).expect("rename");
        run(&places, COPY_TOOL, &json!({"from": "서류", "to": "서류 사본"})).expect("copy");

        let report = undo::undo(setup.journal.path(), &setup.held, "owner").expect("undo");
        assert!(report.skipped.is_empty(), "{report:?}");
        let mut names: Vec<String> = fs::read_dir(&setup.work)
            .expect("list")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["setup.exe", "견적서.pdf", "사진.jpg"].map(String::from));
    }

    #[test]
    fn the_tools_never_overwrite_or_touch_kairos_state() {
        let setup = setup();
        let places = places(&setup);
        fs::write(setup.work.join("a.txt"), "a").expect("a");
        fs::write(setup.work.join("b.txt"), "b").expect("b");
        let refused =
            run(&places, MOVE_TOOL, &json!({"moves": [{"from": "a.txt", "to": "b.txt"}]}))
                .expect_err("exists");
        assert!(refused.contains("already exists"), "{refused}");
        assert_eq!(fs::read_to_string(setup.work.join("b.txt")).expect("b"), "b");
        fs::create_dir_all(&setup.data).expect("data");
        let target = setup.data.join("x.txt");
        let refused = run(
            &places,
            MOVE_TOOL,
            &json!({"moves": [{"from": "a.txt", "to": target.display().to_string()}]}),
        )
        .expect_err("protected");
        assert!(refused.contains("Kairos's own state"), "{refused}");
        assert!(run(&places, RENAME_TOOL, &json!({"path": "a.txt", "new_name": "../c"})).is_err());
        assert!(run(&places, HOLD_TOOL, &json!({"paths": ["없음"]})).is_err());
        assert!(undo::read(setup.journal.path()).0.is_empty(), "nothing done, nothing recorded");
    }
}
