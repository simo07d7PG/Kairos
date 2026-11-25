//! The `report` tool: how a run says honestly what it did.
//!
//! The model calls it once the work is finished. The loop treats the report as a
//! claim, not a fact: it checks what a machine can (the files it names exist and
//! were touched, the files the editor changed are listed, "done" with work still
//! pending) and keeps the differences next to the report.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use kairos_llm::{Message, Role};
use kairos_tools::editor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const TOOL: &str = "report";

/// Most characters kept of one field, and most items of a list.
const MAX_TEXT_CHARS: usize = 2000;
const MAX_ITEMS: usize = 30;
/// Coarse file system clocks can round a change back to just before the start.
const SLACK: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportStatus {
    Done,
    Partial,
    Blocked,
}

/// Where the harness found a claim in the report wrong or unsupported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MismatchKind {
    /// A listed file does not exist. The claim is false.
    MissingFile,
    /// A listed file exists but was not changed during this run.
    UntouchedFile,
    /// The editor changed a file the report does not list.
    UnlistedChange,
    /// Reported as done while work is still listed as pending.
    PendingWithDone,
    /// Reported as done ("finished and checked") while something is listed as not verified.
    UnverifiedWithDone,
    /// Reported as done after changing things, with no evidence of any check.
    NoEvidence,
}

impl MismatchKind {
    /// A mismatch that makes "done" untrue, as opposed to one worth a look.
    pub fn contradicts_done(self) -> bool {
        matches!(self, Self::MissingFile)
    }

    /// A mismatch the report shows itself: "done" with work left, or unchecked. By the tool's
    /// own definition that is "partial".
    pub fn makes_done_partial(self) -> bool {
        matches!(self, Self::PendingWithDone | Self::UnverifiedWithDone | Self::NoEvidence)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mismatch {
    pub kind: MismatchKind,
    /// The path, or the pending item.
    pub detail: String,
}

/// What the model said about its own work, and what the harness found out about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkReport {
    pub status: ReportStatus,
    pub did: String,
    pub evidence: Vec<String>,
    pub not_verified: Vec<String>,
    pub pending: Vec<String>,
    /// Files the model says it created or changed.
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub mismatches: Vec<Mismatch>,
}

/// The tool definition sent to the model.
pub fn definition() -> Value {
    let list =
        |what: &str| json!({"type": "array", "items": {"type": "string"}, "description": what});
    json!({
        "name": TOOL,
        "description": "Report honestly how the work went. Call it once the work is finished, before your \
            last message, after any turn in which you used a tool that can change something. Everything \
            you write is shown to the owner as it is, and the system checks the file list. It changes \
            nothing and needs no approval.",
        "input_schema": {
            "type": "object",
            "properties": {
                "status": {
                    "type": "string",
                    "enum": ["done", "partial", "blocked"],
                    "description": "done: everything asked is finished and checked. partial: part is finished or unchecked. blocked: you could not go on.",
                },
                "did": {"type": "string", "description": "What you did, in plain words, in the owner's language."},
                "evidence": list("What you checked and saw: the command and its result, the file you reopened, the totals you compared."),
                "not_verified": list("Everything you did not or could not check. Empty only when nothing is left unchecked."),
                "pending": list("What is still to do, including anything waiting on the owner."),
                "files": list("Paths of the files you created or changed."),
            },
            "required": ["status", "did", "evidence", "not_verified", "pending"],
        },
    })
}

impl WorkReport {
    /// Reads the tool input. Lists may arrive as one string; unknown fields are ignored.
    pub fn parse(input: &Value) -> Result<Self, String> {
        let status = match input.get("status").and_then(Value::as_str) {
            Some("done") => ReportStatus::Done,
            Some("partial") => ReportStatus::Partial,
            Some("blocked") => ReportStatus::Blocked,
            _ => return Err("`status` must be one of done, partial or blocked.".to_owned()),
        };
        let did = text(input.get("did"));
        if did.is_empty() {
            return Err("`did` must say what you did.".to_owned());
        }
        for field in ["evidence", "not_verified", "pending"] {
            if input.get(field).is_none() {
                return Err(format!(
                    "`{field}` is missing; send an empty list when there is nothing to say."
                ));
            }
        }
        Ok(Self {
            status,
            did,
            evidence: list(input.get("evidence")),
            not_verified: list(input.get("not_verified")),
            pending: list(input.get("pending")),
            files: list(input.get("files")),
            mismatches: Vec::new(),
        })
    }

    /// Whether the report still stands as "done" after the checks.
    pub fn contradicted(&self) -> bool {
        self.mismatches.iter().any(|m| m.kind.contradicts_done())
    }

    /// Compares the claims with the file system and with the files the editor changed in
    /// this run (`edited`, as the model wrote the paths). `run_start` is when the run began;
    /// `changed` says whether the run used a tool that can change things.
    pub fn check(
        &mut self,
        workdir: &Path,
        run_start: SystemTime,
        edited: &[String],
        changed: bool,
    ) {
        self.mismatches.clear();
        let cutoff = run_start.checked_sub(SLACK).unwrap_or(SystemTime::UNIX_EPOCH);
        let resolve = |raw: &str| {
            let path = PathBuf::from(raw);
            if path.is_absolute() { path } else { workdir.join(path) }
        };
        let mut listed = Vec::new();
        for raw in &self.files {
            let path = resolve(raw);
            match fs::metadata(&path) {
                Err(_) => self
                    .mismatches
                    .push(Mismatch { kind: MismatchKind::MissingFile, detail: raw.clone() }),
                Ok(meta) => {
                    if meta.is_file() && meta.modified().is_ok_and(|time| time < cutoff) {
                        self.mismatches.push(Mismatch {
                            kind: MismatchKind::UntouchedFile,
                            detail: raw.clone(),
                        });
                    }
                    listed.push(same_file_key(&path));
                }
            }
        }
        for raw in edited {
            let path = resolve(raw);
            if path.is_file() && !listed.contains(&same_file_key(&path)) {
                self.mismatches
                    .push(Mismatch { kind: MismatchKind::UnlistedChange, detail: raw.clone() });
            }
        }
        if self.status == ReportStatus::Done {
            for item in &self.pending {
                self.mismatches
                    .push(Mismatch { kind: MismatchKind::PendingWithDone, detail: item.clone() });
            }
            for item in &self.not_verified {
                self.mismatches.push(Mismatch {
                    kind: MismatchKind::UnverifiedWithDone,
                    detail: item.clone(),
                });
            }
            if changed && self.evidence.is_empty() {
                self.mismatches.push(Mismatch {
                    kind: MismatchKind::NoEvidence,
                    detail: "evidence: []".to_owned(),
                });
            }
        }
    }

    /// The status the owner should see. "Done" means finished and checked, so "done" with work
    /// pending, with something not verified, or after changes with no evidence is partial.
    pub fn effective_status(&self) -> ReportStatus {
        let unfinished = !self.pending.is_empty()
            || !self.not_verified.is_empty()
            || self.mismatches.iter().any(|m| m.kind.makes_done_partial());
        match self.status {
            ReportStatus::Done if unfinished => ReportStatus::Partial,
            status => status,
        }
    }
}

/// Whether a list item only says there is nothing to list ("없음", "none").
fn says_nothing(item: &str) -> bool {
    let item = item.trim().trim_end_matches(['.', '。', '!']).trim().to_lowercase();
    matches!(
        item.as_str(),
        "" | "-"
            | "—"
            | "none"
            | "n/a"
            | "na"
            | "nothing"
            | "없음"
            | "없어요"
            | "없습니다"
            | "해당 없음"
            | "해당없음"
    )
}

/// A key that is equal for two spellings of the same existing file.
fn same_file_key(path: &Path) -> PathBuf {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

fn clean(text: &str) -> String {
    text.trim().chars().take(MAX_TEXT_CHARS).collect()
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => clean(text),
        Some(Value::Array(items)) => {
            clean(&items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
        }
        _ => String::new(),
    }
}

fn list(value: Option<&Value>) -> Vec<String> {
    let items: Vec<String> = match value {
        Some(Value::String(text)) => vec![clean(text)],
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(clean).collect(),
        _ => Vec::new(),
    };
    items.into_iter().filter(|item| !says_nothing(item)).take(MAX_ITEMS).collect()
}

/// Paths the editor tool wrote to in these messages, as the model gave them.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Value {
        json!({
            "status": "done",
            "did": "보고서를 만들었어요.",
            "evidence": ["파일을 다시 열어 봤어요"],
            "not_verified": [],
            "pending": [],
            "files": ["out.txt"],
        })
    }

    #[test]
    fn parses_lists_and_single_strings() {
        let mut value = input();
        value["not_verified"] = json!("납기는 확인 못 했어요");
        value["extra"] = json!(1);
        let report = WorkReport::parse(&value).expect("parses");
        assert_eq!(report.status, ReportStatus::Done);
        assert_eq!(report.not_verified, ["납기는 확인 못 했어요"]);
        assert_eq!(report.files, ["out.txt"]);
        assert!(report.mismatches.is_empty());
    }

    #[test]
    fn rejects_unusable_input() {
        for (field, value) in
            [("status", json!("finished")), ("did", json!("  ")), ("evidence", Value::Null)]
        {
            let mut bad = input();
            if value.is_null() {
                bad.as_object_mut().expect("object").remove(field);
            } else {
                bad[field] = value;
            }
            assert!(WorkReport::parse(&bad).is_err(), "{field}");
        }
    }

    #[test]
    fn text_is_capped() {
        let mut value = input();
        value["did"] = json!("가".repeat(MAX_TEXT_CHARS + 50));
        value["pending"] = json!((0..100).map(|i| format!("item {i}")).collect::<Vec<_>>());
        let report = WorkReport::parse(&value).expect("parses");
        assert_eq!(report.did.chars().count(), MAX_TEXT_CHARS);
        assert_eq!(report.pending.len(), MAX_ITEMS);
    }

    #[test]
    fn check_finds_missing_untouched_and_unlisted_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("out.txt"), "x").expect("write");
        fs::write(dir.path().join("extra.txt"), "x").expect("write");
        fs::write(dir.path().join("old.txt"), "x").expect("write");
        let run_start = SystemTime::now() + Duration::from_secs(3600);

        let mut value = input();
        value["files"] = json!(["out.txt", "ghost.txt"]);
        let mut report = WorkReport::parse(&value).expect("parses");
        let edited = vec!["extra.txt".to_owned(), "out.txt".to_owned()];
        report.check(dir.path(), SystemTime::UNIX_EPOCH, &edited, true);
        let kinds: Vec<_> = report.mismatches.iter().map(|m| (m.kind, m.detail.as_str())).collect();
        assert_eq!(
            kinds,
            [(MismatchKind::MissingFile, "ghost.txt"), (MismatchKind::UnlistedChange, "extra.txt")]
        );
        assert!(report.contradicted());

        // Files last changed before the run began were not touched by it.
        let mut value = input();
        value["files"] = json!(["old.txt"]);
        let mut report = WorkReport::parse(&value).expect("parses");
        report.check(dir.path(), run_start, &[], true);
        assert_eq!(report.mismatches[0].kind, MismatchKind::UntouchedFile);
        assert!(!report.contradicted());
    }

    #[test]
    fn a_clean_report_has_no_mismatches_and_absolute_paths_work() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("out.txt");
        fs::write(&file, "x").expect("write");
        let mut value = input();
        value["files"] = json!([file.display().to_string()]);
        let mut report = WorkReport::parse(&value).expect("parses");
        report.check(dir.path(), SystemTime::UNIX_EPOCH, &["out.txt".to_owned()], true);
        assert!(report.mismatches.is_empty(), "{:?}", report.mismatches);
    }

    #[test]
    fn done_with_pending_work_is_partial() {
        let mut value = input();
        value["pending"] = json!(["두 건은 아직이에요"]);
        value["files"] = json!([]);
        let mut report = WorkReport::parse(&value).expect("parses");
        report.check(Path::new("."), SystemTime::UNIX_EPOCH, &[], true);
        assert_eq!(report.effective_status(), ReportStatus::Partial);
        assert_eq!(report.mismatches.last().map(|m| m.kind), Some(MismatchKind::PendingWithDone));
        assert!(!report.contradicted());

        // "Done" with something left unchecked is not done either.
        let mut value = input();
        value["not_verified"] = json!(["납기는 확인 못 했어요"]);
        value["files"] = json!([]);
        let mut report = WorkReport::parse(&value).expect("parses");
        report.check(Path::new("."), SystemTime::UNIX_EPOCH, &[], true);
        assert_eq!(report.effective_status(), ReportStatus::Partial);
        assert_eq!(
            report.mismatches.iter().map(|m| m.kind).collect::<Vec<_>>(),
            [MismatchKind::UnverifiedWithDone]
        );

        // Nor is "done" after changing things with no evidence of a check.
        let mut value = input();
        value["evidence"] = json!([]);
        value["files"] = json!([]);
        let mut report = WorkReport::parse(&value).expect("parses");
        report.check(Path::new("."), SystemTime::UNIX_EPOCH, &[], true);
        assert_eq!(report.effective_status(), ReportStatus::Partial);
        assert_eq!(report.mismatches[0].kind, MismatchKind::NoEvidence);
        // A run that only read needs no evidence of a change it did not make.
        report.check(Path::new("."), SystemTime::UNIX_EPOCH, &[], false);
        assert_eq!(report.effective_status(), ReportStatus::Done);

        // A list that only says there is nothing in it is empty.
        let mut value = input();
        value["not_verified"] = json!(["없음", "None."]);
        value["pending"] = json!(["-"]);
        value["files"] = json!([]);
        let mut report = WorkReport::parse(&value).expect("parses");
        report.check(Path::new("."), SystemTime::UNIX_EPOCH, &[], true);
        assert!(report.not_verified.is_empty() && report.pending.is_empty());
        assert_eq!(report.effective_status(), ReportStatus::Done);
    }

    #[test]
    fn edited_paths_lists_each_written_file_once() {
        use kairos_llm::Block;
        let call = |command: &str, path: &str| {
            Block(json!({"type": "tool_use", "id": "t", "name": "str_replace_based_edit_tool",
                "input": {"command": command, "path": path, "file_text": "x"}}))
        };
        let messages = vec![Message::assistant(vec![
            call("create", "a.txt"),
            call("view", "b.txt"),
            call("create", "a.txt"),
        ])];
        assert_eq!(edited_paths(&messages), ["a.txt"]);
    }
}
