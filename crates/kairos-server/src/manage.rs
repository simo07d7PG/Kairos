//! Managing what Kairos remembers and learned, and what it spent: memory
//! files, skills (with their change history and restore), the spending
//! ledger and the stored "always allow" rules.
//!
//! The user's edits need no approval. They go through the same stores as
//! Claude's tools, so paths are checked the same way and nothing outside the
//! memory and skills folders can be reached, and each change is logged in the
//! same history with the origin `user`.

use std::time::SystemTime;

use axum::{
    Json,
    body::Body,
    extract::{Path as UrlPath, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use kairos_tools::{
    history::{self, Entry},
    memory::{self, History, Memory},
    skills::{self, Skills},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{AppState, error, rules_api::RuleItem, skill_exchange};

fn rfc3339(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339()
}

/// Records user edits in the history next to the store.
fn user_history(dir: std::path::PathBuf) -> History {
    History {
        dir,
        time: chrono::Local::now().to_rfc3339(),
        task: None,
        origin: Some("user".to_owned()),
    }
}

fn memory_store(state: &AppState) -> Memory {
    let root = state.tasks().dirs().memories.clone();
    let store = Memory::new(root.clone());
    match memory::history_dir(&root) {
        Some(dir) => store.with_history(user_history(dir)),
        None => store,
    }
}

fn skill_store(state: &AppState) -> Skills {
    let root = state.tasks().dirs().skills.clone();
    let store = Skills::new(root.clone());
    match skills::history_dir(&root) {
        Some(dir) => store.with_history(user_history(dir)),
        None => store,
    }
}

fn log_of(history_dir: Option<std::path::PathBuf>) -> (std::path::PathBuf, Vec<Entry>) {
    let dir = history_dir.unwrap_or_default();
    let entries = history::read_log(&dir);
    (dir, entries)
}

// ----- shared shapes -----

/// An item that was deleted and can be brought back.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DeletedItem {
    /// The memory path, or the skill name.
    pub path: String,
    /// When it was deleted (RFC 3339).
    pub time: String,
    /// `user` or `claude`.
    pub origin: String,
}

/// One entry of an item's change history.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct HistoryItem {
    pub time: String,
    pub origin: String,
    pub task: Option<String>,
    /// `create`, `str_replace`, `insert`, `delete`, `rename` or `save`.
    pub command: String,
    /// For a rename: the other name.
    pub new_path: Option<String>,
    /// Id of the earlier content this change replaced, to preview or restore.
    pub version: Option<String>,
    pub restorable: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct VersionText {
    pub text: String,
}

fn history_items(dir: &std::path::Path, entries: Vec<&Entry>) -> Vec<HistoryItem> {
    // Newest first.
    entries
        .into_iter()
        .rev()
        .map(|entry| {
            let restorable = entry
                .version
                .as_deref()
                .is_some_and(|version| history::version_text(dir, version).is_some());
            HistoryItem {
                time: entry.time.clone(),
                origin: entry.origin.clone(),
                task: entry.task.clone(),
                command: entry.command.clone(),
                new_path: entry.new_path.as_deref().map(|p| memory::relative_path(p).to_owned()),
                version: entry.version.clone(),
                restorable,
            }
        })
        .collect()
}

/// Items whose last logged change is a delete that kept a readable copy and
/// that do not exist now. `key` turns a logged path into the item's name.
fn deleted_items(
    dir: &std::path::Path,
    entries: &[Entry],
    key: impl Fn(&str) -> String,
    exists: impl Fn(&str) -> bool,
) -> Vec<DeletedItem> {
    let mut last: Vec<(String, &Entry)> = Vec::new();
    for entry in entries {
        let Some(path) = entry.path.as_deref() else { continue };
        let name = key(path);
        match last.iter_mut().find(|(known, _)| *known == name) {
            Some(slot) => slot.1 = entry,
            None => last.push((name, entry)),
        }
    }
    let mut deleted: Vec<DeletedItem> = last
        .into_iter()
        .filter(|(name, entry)| {
            entry.command == "delete"
                && !exists(name)
                && entry.version.as_deref().is_some_and(|v| history::version_text(dir, v).is_some())
        })
        .map(|(name, entry)| DeletedItem {
            path: name,
            time: entry.time.clone(),
            origin: entry.origin.clone(),
        })
        .collect();
    deleted.sort_by(|a, b| b.time.cmp(&a.time));
    deleted
}

fn bad(message: impl AsRef<str>) -> Response {
    error(StatusCode::BAD_REQUEST, message.as_ref())
}

fn not_found(message: &str) -> Response {
    error(StatusCode::NOT_FOUND, message)
}

fn io_failure(failure: &str) -> Response {
    tracing::warn!(error = failure, "managing memory or skills failed");
    error(StatusCode::INTERNAL_SERVER_ERROR, "저장하지 못했습니다. 로그를 확인하세요.")
}

// ----- memory -----

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct MemoryFile {
    /// Relative to the memory folder, with `/`.
    pub path: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    pub updated: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct MemoryList {
    pub files: Vec<MemoryFile>,
    pub deleted: Vec<DeletedItem>,
}

pub async fn memory_list(State(state): State<AppState>) -> Json<MemoryList> {
    let store = memory_store(&state);
    let files = store
        .files()
        .into_iter()
        .map(|file| MemoryFile {
            path: file.path,
            size: file.size,
            updated: file.modified.map(rfc3339),
        })
        .collect();
    let (dir, entries) = log_of(memory::history_dir(&state.tasks().dirs().memories));
    let deleted = deleted_items(
        &dir,
        &entries,
        |path| memory::relative_path(path).to_owned(),
        |name| store.read_text(name).is_ok() || store.files().iter().any(|f| f.path == name),
    );
    Json(MemoryList { files, deleted })
}

#[derive(Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    version: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct FileText {
    pub path: String,
    pub text: String,
}

fn clean_path(path: &str) -> Result<String, Box<Response>> {
    let path = path.trim().trim_start_matches('/').to_owned();
    if path.is_empty() || path.ends_with('/') || path.chars().count() > 240 {
        return Err(Box::new(bad(
            "파일 경로를 입력하세요. 폴더는 `폴더/파일.md`처럼 파일 이름 앞에 씁니다.",
        )));
    }
    Ok(path)
}

/// Korean text for an error from the memory store.
fn memory_failure(error_text: &str) -> Response {
    if error_text.contains("not inside") {
        bad("경로가 올바르지 않습니다. 기억 폴더 안의 파일만 다룰 수 있습니다.")
    } else if error_text.contains("is a directory") {
        bad("같은 이름의 폴더가 있습니다.")
    } else if error_text.contains("already exists") {
        error(StatusCode::CONFLICT, "같은 이름의 파일이나 폴더가 이미 있습니다.")
    } else if error_text.contains("does not exist") || error_text.contains("not a file") {
        not_found("해당 파일이 없습니다.")
    } else if error_text.contains("not a text file") {
        bad("글 파일이 아니어서 열 수 없습니다.")
    } else if error_text.contains("limited to") {
        bad(format!("기억 파일은 {}KB까지 저장할 수 있습니다.", memory::MAX_FILE_BYTES / 1024))
    } else {
        io_failure(error_text)
    }
}

pub async fn memory_read(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Response {
    let path = match clean_path(&query.path) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    match memory_store(&state).read_text(&path) {
        Ok(text) => Json(FileText { path, text }).into_response(),
        Err(failure) => memory_failure(&failure),
    }
}

#[derive(Deserialize)]
pub struct WriteFile {
    path: String,
    text: String,
    /// Refuse to replace a file that exists.
    #[serde(default)]
    create: bool,
}

pub async fn memory_write(State(state): State<AppState>, Json(body): Json<WriteFile>) -> Response {
    let path = match clean_path(&body.path) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    if body.text.len() > memory::MAX_FILE_BYTES {
        return bad(format!(
            "기억 파일은 {}KB까지 저장할 수 있습니다. 글이 {}KB입니다.",
            memory::MAX_FILE_BYTES / 1024,
            body.text.len().div_ceil(1024)
        ));
    }
    let store = memory_store(&state);
    if body.create && store.files().iter().any(|file| file.path == path) {
        return error(StatusCode::CONFLICT, "같은 이름의 파일이 이미 있습니다.");
    }
    let input =
        json!({"command": "create", "path": memory::virtual_path(&path), "file_text": body.text});
    match store.execute(&input) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => memory_failure(&failure),
    }
}

pub async fn memory_delete(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Response {
    let path = match clean_path(&query.path) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    let input = json!({"command": "delete", "path": memory::virtual_path(&path)});
    match memory_store(&state).execute(&input) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => memory_failure(&failure),
    }
}

#[derive(Deserialize)]
pub struct RenameFile {
    from: String,
    to: String,
}

pub async fn memory_rename(
    State(state): State<AppState>,
    Json(body): Json<RenameFile>,
) -> Response {
    let (from, to) = match (clean_path(&body.from), clean_path(&body.to)) {
        (Ok(from), Ok(to)) => (from, to),
        (Err(response), _) | (_, Err(response)) => return *response,
    };
    let input = json!({
        "command": "rename",
        "old_path": memory::virtual_path(&from),
        "new_path": memory::virtual_path(&to),
    });
    match memory_store(&state).execute(&input) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => memory_failure(&failure),
    }
}

pub async fn memory_history(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Response {
    let path = match clean_path(&query.path) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    let (dir, entries) = log_of(memory::history_dir(&state.tasks().dirs().memories));
    let mine: Vec<&Entry> = entries
        .iter()
        .filter(|entry| {
            let hits = |logged: &Option<String>| {
                logged.as_deref().is_some_and(|p| memory::relative_path(p) == path)
            };
            hits(&entry.path) || hits(&entry.new_path)
        })
        .collect();
    Json(history_items(&dir, mine)).into_response()
}

/// The earlier content a history entry of `path` kept.
fn kept_version(
    entries: &[Entry],
    dir: &std::path::Path,
    path: &str,
    version: &str,
    relative: bool,
) -> Option<String> {
    entries
        .iter()
        .find(|entry| {
            entry.version.as_deref() == Some(version)
                && entry.path.as_deref().is_some_and(|logged| {
                    if relative { memory::relative_path(logged) == path } else { logged == path }
                })
        })
        .and_then(|entry| history::version_text(dir, entry.version.as_deref()?))
}

pub async fn memory_version(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Response {
    let path = match clean_path(&query.path) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    let (dir, entries) = log_of(memory::history_dir(&state.tasks().dirs().memories));
    match kept_version(&entries, &dir, &path, &query.version, true) {
        Some(text) => Json(VersionText { text }).into_response(),
        None => not_found("해당 버전이 없습니다."),
    }
}

#[derive(Deserialize)]
pub struct RestoreFile {
    path: String,
    version: String,
}

pub async fn memory_restore(
    State(state): State<AppState>,
    Json(body): Json<RestoreFile>,
) -> Response {
    let path = match clean_path(&body.path) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    let (dir, entries) = log_of(memory::history_dir(&state.tasks().dirs().memories));
    let Some(text) = kept_version(&entries, &dir, &path, &body.version, true) else {
        return not_found("해당 버전이 없습니다.");
    };
    // Writing it back keeps what is there now as a version of its own.
    let input =
        json!({"command": "create", "path": memory::virtual_path(&path), "file_text": text});
    match memory_store(&state).execute(&input) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => memory_failure(&failure),
    }
}

// ----- skills -----

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct SkillDetail {
    pub name: String,
    pub description: String,
    /// Markdown instructions, without the header.
    pub content: String,
    pub updated: Option<String>,
    /// Plain-text files saved next to `SKILL.md`, which Claude can read with the skill.
    pub files: Vec<SkillFile>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct SkillFile {
    pub path: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DeletedSkills {
    pub deleted: Vec<DeletedItem>,
}

fn skill_failure(error_text: &str) -> Response {
    if error_text.contains("invalid skill name") || error_text.contains("not a valid skill") {
        bad(format!(
            "스킬 이름은 영문 소문자, 숫자, 하이픈(-)으로 {}자까지 쓸 수 있고 하이픈으로 시작하거나 끝날 수 없습니다.",
            skills::MAX_NAME_CHARS
        ))
    } else if error_text.contains("no skill named") {
        not_found("해당 스킬이 없습니다.")
    } else if error_text.contains("`description` must not be empty") {
        bad("설명을 입력하세요.")
    } else if error_text.contains("single line") {
        bad("설명은 줄 바꿈 없이 한 줄로 쓰세요.")
    } else if error_text.contains("`description` is limited") {
        bad(format!("설명은 {}자까지 쓸 수 있습니다.", skills::MAX_DESCRIPTION_CHARS))
    } else if error_text.contains("`content` must not be empty") {
        bad("절차 내용을 입력하세요.")
    } else if error_text.contains("limited to") {
        bad(format!("스킬 내용은 {}KB까지 저장할 수 있습니다.", skills::MAX_BODY_BYTES / 1024))
    } else {
        io_failure(error_text)
    }
}

pub async fn skill_read(State(state): State<AppState>, UrlPath(name): UrlPath<String>) -> Response {
    let store = skill_store(&state);
    match store.read(&name) {
        Ok((description, content)) => {
            let updated =
                store.list().into_iter().find(|s| s.name == name).map(|s| rfc3339(s.updated));
            let files = store
                .support_files(&name)
                .unwrap_or_default()
                .into_iter()
                .map(|file| SkillFile { path: file.path, size: file.size })
                .collect();
            Json(SkillDetail { name, description, content, updated, files }).into_response()
        }
        Err(failure) => skill_failure(&failure),
    }
}

/// One supporting file's text, read-only.
pub async fn skill_file(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Query(query): Query<PathQuery>,
) -> Response {
    match skill_store(&state).read_support(&name, &query.path) {
        Ok(text) => Json(FileText { path: query.path, text }).into_response(),
        Err(failure) if failure.contains("has no file") || failure.contains("not a file") => {
            not_found("해당 파일이 없습니다.")
        }
        Err(failure) if failure.contains("invalid file path") => {
            bad("파일 경로가 올바르지 않습니다.")
        }
        Err(failure) => skill_failure(&failure),
    }
}

#[derive(Deserialize)]
pub struct SkillBody {
    description: String,
    content: String,
    /// Refuse to replace a skill that exists.
    #[serde(default)]
    create: bool,
}

fn save_skill(
    state: &AppState,
    name: &str,
    description: &str,
    content: &str,
) -> Result<(), Box<Response>> {
    let input =
        json!({"command": "save", "name": name, "description": description, "content": content});
    skill_store(state)
        .execute(&input)
        .map(|_| ())
        .map_err(|failure| Box::new(skill_failure(&failure)))
}

pub async fn skill_write(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Json(body): Json<SkillBody>,
) -> Response {
    if body.create && skill_store(&state).list().iter().any(|skill| skill.name == name) {
        return error(StatusCode::CONFLICT, "같은 이름의 스킬이 이미 있습니다.");
    }
    match save_skill(&state, &name, &body.description, &body.content) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => *response,
    }
}

pub async fn skill_delete(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let input = json!({"command": "delete", "name": name});
    match skill_store(&state).execute(&input) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => skill_failure(&failure),
    }
}

#[derive(Deserialize)]
pub struct RenameSkill {
    to: String,
}

pub async fn skill_rename(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Json(body): Json<RenameSkill>,
) -> Response {
    let store = skill_store(&state);
    let to = body.to.trim().to_owned();
    if let Err(failure) = skills::check_name(&to) {
        return skill_failure(&failure);
    }
    if store.list().iter().any(|skill| skill.name == to) {
        return error(StatusCode::CONFLICT, "같은 이름의 스킬이 이미 있습니다.");
    }
    let (description, content) = match store.read(&name) {
        Ok(found) => found,
        Err(failure) => return skill_failure(&failure),
    };
    if let Err(response) = save_skill(&state, &to, &description, &content) {
        return *response;
    }
    // Supporting files move with the skill.
    if let Err(failure) = store.copy_support(&name, &to) {
        let _ = store.execute(&json!({"command": "delete", "name": to}));
        return skill_failure(&failure);
    }
    match store.execute(&json!({"command": "delete", "name": name})) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => skill_failure(&failure),
    }
}

pub async fn skill_history(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let (dir, entries) = log_of(skills::history_dir(&state.tasks().dirs().skills));
    let mine: Vec<&Entry> =
        entries.iter().filter(|entry| entry.path.as_deref() == Some(name.as_str())).collect();
    Json(history_items(&dir, mine)).into_response()
}

pub async fn skill_version(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Query(query): Query<PathQuery>,
) -> Response {
    let (dir, entries) = log_of(skills::history_dir(&state.tasks().dirs().skills));
    match kept_version(&entries, &dir, &name, &query.version, false) {
        Some(text) => Json(VersionText { text }).into_response(),
        None => not_found("해당 버전이 없습니다."),
    }
}

#[derive(Deserialize)]
pub struct RestoreSkill {
    version: String,
}

pub async fn skill_restore(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Json(body): Json<RestoreSkill>,
) -> Response {
    let (dir, entries) = log_of(skills::history_dir(&state.tasks().dirs().skills));
    let Some(text) = kept_version(&entries, &dir, &name, &body.version, false) else {
        return not_found("해당 버전이 없습니다.");
    };
    let Some((_, description, content)) = skills::parse(&text) else {
        return bad("이 버전은 읽을 수 없는 형식이라 되돌릴 수 없습니다.");
    };
    match save_skill(&state, &name, &description, &content) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => *response,
    }
}

// ----- exchange: skills as files -----

#[derive(Deserialize)]
pub struct ExportQuery {
    /// Comma-separated skill names.
    #[serde(default)]
    names: String,
    /// Every skill.
    #[serde(default)]
    all: bool,
}

/// A `.zip` with the chosen skills, one folder each.
pub async fn skills_export(
    State(state): State<AppState>,
    Query(query): Query<ExportQuery>,
) -> Response {
    let store = skill_store(&state);
    let available: Vec<String> = store.list().into_iter().map(|skill| skill.name).collect();
    let names: Vec<String> = if query.all {
        available.clone()
    } else {
        query.names.split(',').map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned).collect()
    };
    if names.is_empty() {
        return bad("내보낼 스킬이 없습니다.");
    }
    if let Some(unknown) = names.iter().find(|name| !available.contains(name)) {
        tracing::debug!(skill = %unknown, "export of an unknown skill");
        return not_found("해당 스킬이 없습니다.");
    }
    let file =
        if names.len() == 1 { format!("{}.zip", names[0]) } else { "kairos-skills.zip".to_owned() };
    let names_for_zip = names.clone();
    let built = tokio::task::spawn_blocking(move || {
        skill_exchange::export(&Skills::new(state.tasks().dirs().skills.clone()), &names_for_zip)
    })
    .await;
    match built {
        Ok(Ok(bytes)) => {
            tracing::info!(count = names.len(), "skills exported by the user");
            (
                [
                    (header::CONTENT_TYPE, "application/zip".to_owned()),
                    (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\"")),
                ],
                bytes,
            )
                .into_response()
        }
        Ok(Err(failure)) => skill_failure(&failure),
        Err(_) => io_failure("export task failed"),
    }
}

#[derive(Deserialize)]
pub struct ImportQuery {
    #[serde(default)]
    name: String,
}

/// Reads an uploaded `.zip` or `SKILL.md` and answers with what it holds. Writes nothing.
pub async fn skills_import_preview(
    State(state): State<AppState>,
    Query(query): Query<ImportQuery>,
    body: Body,
) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, skill_exchange::MAX_UPLOAD_BYTES).await else {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "파일이 너무 큽니다 (5MB까지).");
    };
    let imports = state.imports();
    let skills_dir = state.tasks().dirs().skills.clone();
    let source = query.name;
    let checked = tokio::task::spawn_blocking(move || {
        skill_exchange::preview(&imports, &Skills::new(skills_dir), &source, &bytes)
    })
    .await;
    match checked {
        Ok(Ok(preview)) => Json(preview).into_response(),
        Ok(Err(skill_exchange::Refused(message))) => bad(message),
        Err(_) => io_failure("preview task failed"),
    }
}

/// Saves the skills the user chose from a preview.
pub async fn skills_import(
    State(state): State<AppState>,
    Json(body): Json<skill_exchange::ImportBody>,
) -> Response {
    let store = skill_store(&state);
    let imports = state.imports();
    let done =
        tokio::task::spawn_blocking(move || skill_exchange::import(&imports, &store, &body)).await;
    match done {
        Ok(Ok(result)) => Json(result).into_response(),
        Ok(Err(skill_exchange::Refused(message))) => error(StatusCode::GONE, &message),
        Err(_) => io_failure("import task failed"),
    }
}

pub async fn skills_deleted(State(state): State<AppState>) -> Json<DeletedSkills> {
    let store = skill_store(&state);
    let (dir, entries) = log_of(skills::history_dir(&state.tasks().dirs().skills));
    let deleted = deleted_items(&dir, &entries, str::to_owned, |name| {
        store.list().iter().any(|skill| skill.name == name)
    });
    Json(DeletedSkills { deleted })
}

// ----- usage -----

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct ModelCost {
    pub model: String,
    pub cost_usd: f64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct UsageDay {
    /// Local date, `YYYY-MM-DD`.
    pub date: String,
    pub cost_usd: f64,
    /// Per model, for the part of the day's spend that recorded one.
    pub models: Vec<ModelCost>,
    /// The part of `cost_usd` the heartbeat spent.
    pub heartbeat_usd: f64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct UsageTask {
    pub id: String,
    pub title: String,
    pub cost_usd: f64,
    pub created_at: String,
    pub turns: u32,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct Usage {
    pub today_usd: f64,
    pub daily_limit_usd: f64,
    pub per_task_usd: f64,
    /// The last N days, oldest first, ending today.
    pub days: Vec<UsageDay>,
    pub total_usd: f64,
    /// The most expensive conversations that began in that period.
    pub top_tasks: Vec<UsageTask>,
    /// What the heartbeat spent today and in the period, and its own daily cap.
    pub heartbeat_today_usd: f64,
    pub heartbeat_total_usd: f64,
    pub heartbeat_daily_cap_usd: f64,
}

#[derive(Deserialize)]
pub struct UsageQuery {
    #[serde(default)]
    days: Option<usize>,
}

const MAX_USAGE_DAYS: usize = 366;
const TOP_TASKS: usize = 8;

pub async fn usage(State(state): State<AppState>, Query(query): Query<UsageQuery>) -> Json<Usage> {
    let days = query.days.unwrap_or(30).clamp(1, MAX_USAGE_DAYS);
    let tasks = state.tasks();
    let ledger = kairos_core::usage::Ledger::new(tasks.dirs().usage.clone());
    let days_list: Vec<UsageDay> = ledger
        .days(days)
        .into_iter()
        .map(|day| UsageDay {
            date: day.date,
            cost_usd: day.cost_usd,
            models: day
                .models
                .into_iter()
                .map(|(model, cost_usd)| ModelCost { model, cost_usd })
                .collect(),
            heartbeat_usd: day.heartbeat_usd,
        })
        .collect();
    let first = days_list.first().map(|day| day.date.clone()).unwrap_or_default();
    let mut top: Vec<UsageTask> = tasks
        .list()
        .into_iter()
        .filter(|task| task.cost_usd > 0.0)
        // Local dates compare as text; a creation time starts with its date.
        .filter(|task| {
            chrono::DateTime::parse_from_rfc3339(&task.created_at).is_ok_and(|created| {
                created.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string() >= first
            })
        })
        .map(|task| UsageTask {
            id: task.id,
            title: task.title,
            cost_usd: task.cost_usd,
            created_at: task.created_at,
            turns: task.turns,
        })
        .collect();
    top.sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd));
    top.truncate(TOP_TASKS);
    let settings = tasks.settings();
    let total_usd = days_list.iter().map(|day| day.cost_usd).sum();
    let heartbeat_total_usd = days_list.iter().map(|day| day.heartbeat_usd).sum();
    Json(Usage {
        heartbeat_today_usd: ledger.heartbeat_today(),
        heartbeat_total_usd,
        heartbeat_daily_cap_usd: tasks.proactive_config().daily_usd,
        today_usd: ledger.today(),
        daily_limit_usd: settings.daily_usd,
        per_task_usd: settings.per_task_usd,
        days: days_list,
        total_usd,
        top_tasks: top,
    })
}

// ----- rules -----

pub async fn rules_list(State(state): State<AppState>) -> Json<Vec<RuleItem>> {
    Json(state.tasks().rules().list().into_iter().map(RuleItem::from).collect())
}

pub async fn rules_delete(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().rules().delete(&id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found("해당 규칙이 없습니다."),
        Err(failure) => io_failure(&failure.to_string()),
    }
}
