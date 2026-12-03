//! Managing what Kairos learned and what it spent: skills (with their change
//! history and restore) and the spending ledger. The profile and notes are
//! `memory_api.rs`.
//!
//! The user's edits need no approval. They go through the same stores as
//! Claude's tools, so paths are checked the same way and nothing outside the
//! memory and skills folders can be reached, and each change is logged in the
//! same history with the origin `user`.

use std::time::SystemTime;

use axum::{
    Json,
    extract::{Path as UrlPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use kairos_tools::{
    history::{self, Entry},
    memory::{self, History},
    skills::{self, Skills},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{AppState, error};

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
    error(StatusCode::INTERNAL_SERVER_ERROR, "저장하지 못했어요. 로그를 확인해 주세요.")
}

// ----- shared by the skill pages -----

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

/// The earlier content a history entry of `path` kept.
fn kept_version(
    entries: &[Entry],
    dir: &std::path::Path,
    path: &str,
    version: &str,
) -> Option<String> {
    entries
        .iter()
        .find(|entry| {
            entry.version.as_deref() == Some(version) && entry.path.as_deref() == Some(path)
        })
        .and_then(|entry| history::version_text(dir, entry.version.as_deref()?))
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
            "배운 방법의 이름은 영문 소문자, 숫자, 하이픈(-)으로 {}자까지 쓸 수 있고 하이픈으로 시작하거나 끝날 수 없어요.",
            skills::MAX_NAME_CHARS
        ))
    } else if error_text.contains("no skill named") {
        not_found("그런 배운 방법이 없어요.")
    } else if error_text.contains("`description` must not be empty") {
        bad("설명을 넣어 주세요.")
    } else if error_text.contains("single line") {
        bad("설명은 줄 바꿈 없이 한 줄로 써 주세요.")
    } else if error_text.contains("`description` is limited") {
        bad(format!("설명은 {}자까지 쓸 수 있어요.", skills::MAX_DESCRIPTION_CHARS))
    } else if error_text.contains("`content` must not be empty") {
        bad("절차 내용을 넣어 주세요.")
    } else if error_text.contains("limited to") {
        bad(format!("배운 방법의 내용은 {}KB까지 저장할 수 있어요.", skills::MAX_BODY_BYTES / 1024))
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
            not_found("그런 파일이 없어요.")
        }
        Err(failure) if failure.contains("invalid file path") => {
            bad("파일 경로가 올바르지 않아요.")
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
        return error(StatusCode::CONFLICT, "같은 이름의 배운 방법이 이미 있어요.");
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
        return error(StatusCode::CONFLICT, "같은 이름의 배운 방법이 이미 있어요.");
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
    match kept_version(&entries, &dir, &name, &query.version) {
        Some(text) => Json(VersionText { text }).into_response(),
        None => not_found("그런 버전이 없어요."),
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
    let Some(text) = kept_version(&entries, &dir, &name, &body.version) else {
        return not_found("그런 버전이 없어요.");
    };
    let Some((_, description, content)) = skills::parse(&text) else {
        return bad("이 버전은 읽을 수 없는 형식이라 되돌릴 수 없어요.");
    };
    match save_skill(&state, &name, &description, &content) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => *response,
    }
}

// ----- deleted skills -----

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

/// Estimated spend split by what it paid for, in US dollars. The parts add up to the whole.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct SpendParts {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
    /// Web searches, billed per search.
    pub search: f64,
    /// Spend recorded before the ledger kept the split (or without one).
    pub unsplit: f64,
}

impl SpendParts {
    fn of(day: &kairos_core::usage::Day) -> Self {
        let parts = &day.parts;
        Self {
            input: parts.input,
            output: parts.output,
            cache_write: parts.cache_write,
            cache_read: parts.cache_read,
            search: parts.search,
            unsplit: day.unsplit(),
        }
    }

    fn add(&mut self, other: &Self) {
        self.input += other.input;
        self.output += other.output;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
        self.search += other.search;
        self.unsplit += other.unsplit;
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct UsageDay {
    /// Local date, `YYYY-MM-DD`.
    pub date: String,
    pub cost_usd: f64,
    /// Per model, for the part of the day's spend that recorded one.
    pub models: Vec<ModelCost>,
    /// The day's spend by kind.
    pub parts: SpendParts,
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
    /// The most expensive jobs (and old conversations) that began in that period.
    pub top_tasks: Vec<UsageTask>,
    /// This calendar month so far.
    pub month_usd: f64,
    /// `month_usd` by kind.
    pub month_parts: SpendParts,
    /// `today_usd` by kind.
    pub today_parts: SpendParts,
    /// The rate the amounts in won use.
    pub won_per_usd: f64,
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
            parts: SpendParts::of(&day),
            date: day.date,
            cost_usd: day.cost_usd,
            models: day
                .models
                .into_iter()
                .map(|(model, cost_usd)| ModelCost { model, cost_usd })
                .collect(),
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
    let month = chrono::Local::now().format("%Y-%m").to_string();
    let month_days: Vec<kairos_core::usage::Day> =
        ledger.days(31).into_iter().filter(|day| day.date.starts_with(&month)).collect();
    let month_usd = month_days.iter().map(|day| day.cost_usd).sum();
    let mut month_parts = SpendParts::default();
    for day in &month_days {
        month_parts.add(&SpendParts::of(day));
    }
    // The last of the month's days is today, read once with the rest.
    let today = month_days.last();
    Json(Usage {
        month_usd,
        month_parts,
        today_parts: today.map(SpendParts::of).unwrap_or_default(),
        won_per_usd: settings.won_per_usd,
        today_usd: today.map_or(0.0, |day| day.cost_usd),
        daily_limit_usd: settings.daily_usd,
        per_task_usd: settings.per_task_usd,
        days: days_list,
        total_usd,
        top_tasks: top,
    })
}
