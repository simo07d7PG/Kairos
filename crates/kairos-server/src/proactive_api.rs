//! HTTP shapes and handlers for schedules, the backlog, watchers and the
//! heartbeat status.

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use kairos_core::proactive::{
    Origin, StoreError,
    backlog::{Item, ItemPatch, Kind, NewItem, Status as ItemStatus},
    heartbeat::TickRecord,
    schedule::Rule,
    schedules::{RunOptions, Schedule, SchedulePatch, ScheduleSpec},
    watchers::{WatchKind, Watcher, WatcherPatch, WatcherSpec},
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState, error,
    tasks::{TaskError, TaskOptions, TaskSummary},
};

/// Korean text for the English messages of the stores.
fn korean(message: &str) -> String {
    const KNOWN: &[(&str, &str)] = &[
        ("prompt must not be empty", "프롬프트를 입력하세요."),
        ("the prompt is over", "프롬프트가 너무 깁니다."),
        ("at least 15 minutes", "반복 간격은 15분 이상이어야 합니다."),
        ("at most 30 days", "반복 간격은 30일 이하여야 합니다."),
        ("already passed", "이미 지난 시각입니다. 앞으로의 시각을 고르세요."),
        ("at least one weekday", "요일을 하나 이상 고르세요."),
        ("time must look like", "시각은 09:30 형식이어야 합니다."),
        ("date and time must look like", "날짜와 시각 형식이 올바르지 않습니다."),
        ("title must not be empty", "제목을 입력하세요."),
        ("name must not be empty", "이름을 입력하세요."),
        ("choose a folder", "감시할 폴더를 입력하세요."),
        ("answer must not be empty", "답변을 입력하세요."),
        ("only questions", "질문에만 답할 수 있습니다."),
        ("kind cannot change", "감시 종류는 바꿀 수 없습니다."),
        ("at most 50 schedules", "예약은 50개까지 만들 수 있습니다."),
        ("at most 20 watchers", "감시는 20개까지 만들 수 있습니다."),
        ("open items", "열려 있는 할 일이 너무 많습니다. 일부를 끝내거나 지우세요."),
        ("waiting for the user", "결정을 기다리는 제안이 너무 많습니다. 먼저 정리하세요."),
        ("folder path is too long", "폴더 경로가 너무 깁니다."),
        ("file pattern is too long", "파일 패턴이 너무 깁니다."),
    ];
    KNOWN.iter().find(|(english, _)| message.contains(english)).map_or_else(
        || format!("입력값이 올바르지 않습니다 ({message})."),
        |(_, ko)| (*ko).to_owned(),
    )
}

fn reply(failure: StoreError) -> Response {
    match failure {
        StoreError::NotFound => error(StatusCode::NOT_FOUND, "해당 항목이 없습니다."),
        StoreError::Invalid(message) => error(StatusCode::BAD_REQUEST, &korean(&message)),
        StoreError::Limit(message) => error(StatusCode::CONFLICT, &korean(&message)),
        StoreError::Io(message) => {
            tracing::warn!(%message, "cannot save");
            error(StatusCode::SERVICE_UNAVAILABLE, "저장하지 못했습니다. 로그를 확인하세요.")
        }
    }
}

fn task_reply(failure: TaskError) -> Response {
    crate::task_error(failure)
}

// ----- shared -----

/// The last result in Korean, for the schedule and watcher lists.
fn result_ko(
    last: Option<&(TaskSummary, Option<String>)>,
    task_id: Option<&str>,
    error: Option<&str>,
) -> String {
    use crate::tasks::Status;
    if let Some((task, answer)) = last {
        let status = match task.status {
            Status::Running => "진행 중",
            Status::WaitingApproval => "승인을 기다리는 중",
            Status::WaitingAnswer => "답변을 기다리는 중",
            Status::Completed => "완료",
            Status::Partial => "일부 완료",
            Status::Blocked => "막힘",
            Status::NeedsConfirmation => "확인 필요",
            Status::Refused => "거절됨",
            Status::BudgetExceeded => "예산 한도에서 멈춤",
            Status::TurnLimit => "반복 한도에서 멈춤",
            Status::Failed => "실패",
            Status::Stopped => "중단됨",
            Status::Interrupted => "끊김",
        };
        let preview = answer.as_deref().map(str::trim).filter(|a| !a.is_empty());
        return match preview {
            Some(text) => format!("{status} · {}", kairos_core::proactive::one_line(text, 90)),
            None => status.to_owned(),
        };
    }
    match (task_id, error) {
        (_, Some(error)) => {
            format!("시작하지 못함 · {}", kairos_core::proactive::one_line(error, 100))
        }
        (Some(_), None) => "대화가 삭제되었습니다".to_owned(),
        (None, None) => "아직 실행하지 않음".to_owned(),
    }
}

/// A conversation a schedule or watcher started.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct LastTask {
    pub id: String,
    pub title: String,
    pub status: crate::tasks::Status,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuleBody {
    Once { at: String },
    Daily { time: String },
    Weekly { days: Vec<u8>, time: String },
    Interval { minutes: u32 },
}

impl From<RuleBody> for Rule {
    fn from(rule: RuleBody) -> Self {
        match rule {
            RuleBody::Once { at } => Self::Once { at },
            RuleBody::Daily { time } => Self::Daily { time },
            RuleBody::Weekly { days, time } => Self::Weekly { days, time },
            RuleBody::Interval { minutes } => Self::Interval { minutes, anchor: None },
        }
    }
}

impl From<&Rule> for RuleBody {
    fn from(rule: &Rule) -> Self {
        match rule {
            Rule::Once { at } => Self::Once { at: at.clone() },
            Rule::Daily { time } => Self::Daily { time: time.clone() },
            Rule::Weekly { days, time } => Self::Weekly { days: days.clone(), time: time.clone() },
            Rule::Interval { minutes, .. } => Self::Interval { minutes: *minutes },
        }
    }
}

fn run_options(options: Option<TaskOptions>) -> RunOptions {
    let options = options.unwrap_or_default();
    RunOptions {
        model: options.model.filter(|m| !m.trim().is_empty()),
        effort: options.effort.filter(|e| !e.trim().is_empty()),
        web: options.web,
        desktop: options.desktop,
        memory: options.memory,
        skills: options.skills,
    }
}

fn task_options(options: &RunOptions) -> TaskOptions {
    TaskOptions {
        model: options.model.clone(),
        effort: options.effort.clone(),
        web: options.web,
        desktop: options.desktop,
        memory: options.memory,
        skills: options.skills,
    }
}

// ----- schedules -----

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ScheduleView {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub project_id: Option<String>,
    pub workdir: Option<String>,
    pub options: TaskOptions,
    pub rule: RuleBody,
    pub enabled: bool,
    pub catch_up: bool,
    pub briefing: bool,
    pub created_at: String,
    /// When it fires next (RFC 3339), if it is on and has a next time.
    pub next_run: Option<String>,
    pub last_fired_at: Option<String>,
    /// The conversation of the last run, if it still exists.
    pub last_task: Option<LastTask>,
    /// A short description of the last result.
    pub last_result: String,
    pub last_error: Option<String>,
    /// A missed firing was skipped (catch-up is off).
    pub last_skipped_at: Option<String>,
    /// A firing waits for a free place among the running tasks.
    pub pending: bool,
}

fn schedule_view(state: &AppState, schedule: &Schedule) -> ScheduleView {
    let tasks = state.tasks();
    let last = tasks.last_run(schedule.last_task_id.as_deref());
    let result =
        result_ko(last.as_ref(), schedule.last_task_id.as_deref(), schedule.last_error.as_deref());
    let task = last.map(|(task, _)| task);
    ScheduleView {
        id: schedule.id.clone(),
        name: schedule.name.clone(),
        prompt: schedule.prompt.clone(),
        project_id: schedule.project_id.clone(),
        workdir: schedule.workdir.clone(),
        options: task_options(&schedule.options),
        rule: RuleBody::from(&schedule.rule),
        enabled: schedule.enabled,
        catch_up: schedule.catch_up,
        briefing: schedule.briefing,
        created_at: schedule.created_at.clone(),
        next_run: schedule.next_run(&chrono::Local).map(|t| t.to_rfc3339()),
        last_fired_at: schedule.last_fired_at.clone(),
        last_task: task.map(|t| LastTask { id: t.id, title: t.title, status: t.status }),
        last_result: result,
        last_error: schedule.last_error.clone(),
        last_skipped_at: schedule.last_skipped_at.clone(),
        pending: schedule.pending,
    }
}

/// Fields of a schedule to create or change. A new schedule needs `prompt` and `rule`.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Default, Deserialize)]
pub struct ScheduleBody {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub name: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub prompt: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub project_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub workdir: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub options: Option<TaskOptions>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub rule: Option<RuleBody>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub enabled: Option<bool>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub catch_up: Option<bool>,
}

pub async fn list_schedules(State(state): State<AppState>) -> Json<Vec<ScheduleView>> {
    let list = state.tasks().schedules().list();
    Json(list.iter().map(|s| schedule_view(&state, s)).collect())
}

pub async fn create_schedule(
    State(state): State<AppState>,
    Json(body): Json<ScheduleBody>,
) -> Response {
    let Some(rule) = body.rule else {
        return error(StatusCode::BAD_REQUEST, "반복 규칙을 고르세요.");
    };
    let mut spec = ScheduleSpec::new(
        body.name.as_deref().unwrap_or(""),
        body.prompt.as_deref().unwrap_or(""),
        rule.into(),
    );
    spec.project_id = body.project_id;
    spec.workdir = body.workdir;
    spec.options = run_options(body.options);
    spec.enabled = body.enabled.unwrap_or(true);
    spec.catch_up = body.catch_up.unwrap_or(true);
    match state.tasks().schedules().create(spec, &Origin::user(), Utc::now(), &chrono::Local) {
        Ok(schedule) => {
            (StatusCode::CREATED, Json(schedule_view(&state, &schedule))).into_response()
        }
        Err(failure) => reply(failure),
    }
}

pub async fn update_schedule(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<ScheduleBody>,
) -> Response {
    let patch = SchedulePatch {
        name: body.name,
        prompt: body.prompt,
        project_id: body.project_id,
        workdir: body.workdir,
        options: body.options.map(|o| run_options(Some(o))),
        rule: body.rule.map(Into::into),
        enabled: body.enabled,
        catch_up: body.catch_up,
    };
    match state.tasks().schedules().update(&id, patch, &Origin::user(), Utc::now(), &chrono::Local)
    {
        Ok(schedule) => Json(schedule_view(&state, &schedule)).into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn delete_schedule(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match state.tasks().schedules().delete(&id, &Origin::user()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn run_schedule(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().run_schedule_now(&id) {
        Ok(task) => (StatusCode::CREATED, Json(task)).into_response(),
        Err(error) => task_reply(error),
    }
}

// ----- backlog -----

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct BacklogItem {
    pub id: String,
    pub title: String,
    pub detail: String,
    #[cfg_attr(test, ts(type = "\"user\" | \"claude\" | \"heartbeat\" | \"watcher\""))]
    pub source: String,
    #[cfg_attr(test, ts(type = "\"task\" | \"question\" | \"note\""))]
    pub kind: String,
    #[cfg_attr(
        test,
        ts(type = "\"suggested\" | \"todo\" | \"in_progress\" | \"done\" | \"dismissed\"")
    )]
    pub status: String,
    pub task_id: Option<String>,
    pub answer: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn name_of<T: Serialize>(value: T) -> String {
    serde_json::to_value(value).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn backlog_item(item: Item) -> BacklogItem {
    BacklogItem {
        id: item.id,
        title: item.title,
        detail: item.detail,
        source: name_of(item.source),
        kind: name_of(item.kind),
        status: name_of(item.status),
        task_id: item.task_id,
        answer: item.answer,
        created_at: item.created_at,
        updated_at: item.updated_at,
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Default, Deserialize)]
pub struct BacklogBody {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub title: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub detail: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub status: Option<String>,
}

fn parse_status(text: &str) -> Option<ItemStatus> {
    serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
}

pub async fn list_backlog(State(state): State<AppState>) -> Json<Vec<BacklogItem>> {
    state.tasks().sync_backlog();
    Json(state.tasks().backlog().list().into_iter().map(backlog_item).collect())
}

pub async fn create_backlog(
    State(state): State<AppState>,
    Json(body): Json<BacklogBody>,
) -> Response {
    let new =
        NewItem::user(body.title.as_deref().unwrap_or(""), body.detail.as_deref().unwrap_or(""));
    match state.tasks().backlog().add(new, &Origin::user(), Utc::now()) {
        Ok(item) => (StatusCode::CREATED, Json(backlog_item(item))).into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn update_backlog(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    caller: Option<axum::Extension<crate::remote::RemoteCaller>>,
    Json(body): Json<BacklogBody>,
) -> Response {
    // A paired device may only clear a card away: dismiss it or mark it done.
    let only_clearing = body.title.is_none()
        && body.detail.is_none()
        && matches!(body.status.as_deref(), Some("dismissed" | "done"));
    if caller.is_some() && !only_clearing {
        return crate::remote::pc_only_response();
    }
    let status = match body.status.as_deref() {
        Some(text) => match parse_status(text) {
            Some(status) => Some(status),
            None => return error(StatusCode::BAD_REQUEST, "알 수 없는 상태입니다."),
        },
        None => None,
    };
    let patch = ItemPatch { title: body.title, detail: body.detail, status, task_id: None };
    match state.tasks().backlog().update(&id, patch, &Origin::user(), Utc::now()) {
        Ok(item) => Json(backlog_item(item)).into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn delete_backlog(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match state.tasks().backlog().delete(&id, &Origin::user()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => reply(failure),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct MoveBody {
    /// Put the item just before this one; null puts it last.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub before: Option<String>,
}

pub async fn move_backlog(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<MoveBody>,
) -> Response {
    match state.tasks().backlog().move_before(&id, body.before.as_deref()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => reply(failure),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct AnswerItemBody {
    pub answer: String,
}

pub async fn answer_backlog(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<AnswerItemBody>,
) -> Response {
    match state.tasks().backlog().answer(&id, &body.answer, Utc::now()) {
        Ok(item) => Json(backlog_item(item)).into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn start_backlog(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match state.tasks().start_backlog_item(&id) {
        Ok(task) => (StatusCode::CREATED, Json::<TaskSummary>(task)).into_response(),
        Err(error) => task_reply(error),
    }
}

// ----- watchers -----

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct WatcherView {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[cfg_attr(test, ts(type = "\"folder\" | \"check\""))]
    pub kind: String,
    pub path: Option<String>,
    pub glob: Option<String>,
    pub prompt: Option<String>,
    pub every_minutes: Option<u32>,
    pub keep_runs: u32,
    pub next_run: Option<String>,
    pub last_run_at: Option<String>,
    pub last_scan_at: Option<String>,
    pub last_error: Option<String>,
    /// The last folder scan saw only part of the folder.
    pub partial: bool,
    pub last_task: Option<LastTask>,
    /// Quiet runs kept in the watcher's history.
    pub quiet_runs: usize,
    /// Runs that said something and so appear in the conversation list.
    pub loud_runs: usize,
}

fn watcher_view(state: &AppState, watcher: &Watcher) -> WatcherView {
    let tasks = state.tasks();
    let (task, _) = tasks.result_of(watcher.last_task_id.as_deref(), watcher.last_error.as_deref());
    let runs = tasks.watcher_runs(&watcher.id);
    let (path, glob, prompt, every) = match &watcher.watch {
        WatchKind::Folder { path, glob } => (Some(path.clone()), glob.clone(), None, None),
        WatchKind::Check { prompt, every_minutes, .. } => {
            (None, None, Some(prompt.clone()), Some(*every_minutes))
        }
    };
    WatcherView {
        id: watcher.id.clone(),
        name: watcher.name.clone(),
        enabled: watcher.enabled,
        kind: if path.is_some() { "folder" } else { "check" }.to_owned(),
        path,
        glob,
        prompt,
        every_minutes: every,
        keep_runs: watcher.keep_runs,
        next_run: watcher.next_run(&chrono::Local).map(|t| t.to_rfc3339()),
        last_run_at: watcher.last_run_at.clone(),
        last_scan_at: watcher.last_scan_at.clone(),
        last_error: watcher.last_error.clone(),
        partial: watcher.partial,
        last_task: task.map(|t| LastTask { id: t.id, title: t.title, status: t.status }),
        quiet_runs: runs.iter().filter(|r| r.quiet).count(),
        loud_runs: runs.iter().filter(|r| !r.quiet).count(),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Default, Deserialize)]
pub struct WatcherBody {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub name: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub enabled: Option<bool>,
    /// `folder` or `check` (required to create).
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub kind: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub path: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub glob: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub prompt: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub every_minutes: Option<u32>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub keep_runs: Option<u32>,
}

fn watch_of(body: &WatcherBody, kind: &str) -> Option<WatchKind> {
    match kind {
        "folder" => Some(WatchKind::Folder {
            path: body.path.clone().unwrap_or_default(),
            glob: body.glob.clone(),
        }),
        "check" => Some(WatchKind::Check {
            prompt: body.prompt.clone().unwrap_or_default(),
            every_minutes: body.every_minutes.unwrap_or(0),
            anchor: None,
            project_id: None,
            workdir: None,
        }),
        _ => None,
    }
}

pub async fn list_watchers(State(state): State<AppState>) -> Json<Vec<WatcherView>> {
    let list = state.tasks().watchers().list();
    Json(list.iter().map(|w| watcher_view(&state, w)).collect())
}

pub async fn create_watcher(
    State(state): State<AppState>,
    Json(body): Json<WatcherBody>,
) -> Response {
    let Some(watch) = watch_of(&body, body.kind.as_deref().unwrap_or("")) else {
        return error(StatusCode::BAD_REQUEST, "감시 종류를 고르세요.");
    };
    let spec = WatcherSpec {
        name: body.name.clone().unwrap_or_default(),
        enabled: body.enabled.unwrap_or(true),
        watch,
        keep_runs: body.keep_runs,
    };
    match state.tasks().watchers().create(spec, &Origin::user(), Utc::now()) {
        Ok(watcher) => (StatusCode::CREATED, Json(watcher_view(&state, &watcher))).into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn update_watcher(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<WatcherBody>,
) -> Response {
    let store = state.tasks().watchers();
    let Some(current) = store.get(&id) else {
        return error(StatusCode::NOT_FOUND, "해당 항목이 없습니다.");
    };
    let touches_watch = body.path.is_some()
        || body.glob.is_some()
        || body.prompt.is_some()
        || body.every_minutes.is_some();
    let watch = if touches_watch {
        let kind =
            if matches!(current.watch, WatchKind::Folder { .. }) { "folder" } else { "check" };
        // Fields not sent keep their current value.
        let merged = match &current.watch {
            WatchKind::Folder { path, glob } => WatcherBody {
                path: body.path.clone().or_else(|| Some(path.clone())),
                glob: body.glob.clone().or_else(|| glob.clone()),
                ..WatcherBody::default()
            },
            WatchKind::Check { prompt, every_minutes, .. } => WatcherBody {
                prompt: body.prompt.clone().or_else(|| Some(prompt.clone())),
                every_minutes: body.every_minutes.or(Some(*every_minutes)),
                ..WatcherBody::default()
            },
        };
        match watch_of(&merged, kind) {
            Some(mut watch) => {
                // The interval keeps counting from its anchor unless it changed.
                if let (
                    WatchKind::Check { anchor, every_minutes, .. },
                    WatchKind::Check { anchor: old, every_minutes: old_minutes, .. },
                ) = (&mut watch, &current.watch)
                    && every_minutes == old_minutes
                {
                    anchor.clone_from(old);
                }
                Some(watch)
            }
            None => return error(StatusCode::BAD_REQUEST, "감시 종류를 고르세요."),
        }
    } else {
        None
    };
    let patch =
        WatcherPatch { name: body.name, enabled: body.enabled, watch, keep_runs: body.keep_runs };
    match store.update(&id, patch, &Origin::user(), Utc::now()) {
        Ok(watcher) => Json(watcher_view(&state, &watcher)).into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn delete_watcher(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match state.tasks().watchers().delete(&id, &Origin::user()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn run_watcher(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().run_check_now(&id) {
        Ok(task) => (StatusCode::CREATED, Json(task)).into_response(),
        Err(error) => task_reply(error),
    }
}

pub async fn watcher_runs(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    if state.tasks().watchers().get(&id).is_none() {
        return error(StatusCode::NOT_FOUND, "해당 항목이 없습니다.");
    }
    Json(state.tasks().watcher_runs(&id)).into_response()
}

// ----- heartbeat status -----

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct TickView {
    pub at: String,
    #[cfg_attr(
        test,
        ts(
            type = "\"nothing\" | \"suggested\" | \"asked\" | \"started\" | \"skipped\" | \"failed\""
        )
    )]
    pub outcome: String,
    pub reason: Option<String>,
    pub suggestions: u32,
    pub message: Option<String>,
    pub started_task: Option<String>,
    pub cost_usd: f64,
    pub model_called: bool,
    pub manual: bool,
}

impl From<TickRecord> for TickView {
    fn from(tick: TickRecord) -> Self {
        Self {
            at: tick.at,
            outcome: tick.outcome,
            reason: tick.reason,
            suggestions: tick.suggestions,
            message: tick.message,
            started_task: tick.started_task,
            cost_usd: tick.cost_usd,
            model_called: tick.model_called,
            manual: tick.manual,
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ProactiveStatus {
    #[cfg_attr(test, ts(type = "\"off\" | \"suggest\" | \"act\""))]
    pub mode: String,
    pub interval_minutes: u32,
    pub last_tick: Option<TickView>,
    /// When the next check is due (RFC 3339); null when it is off.
    pub next_tick_at: Option<String>,
    /// What the heartbeat spent today, in dollars.
    pub spent_today_usd: f64,
    pub daily_cap_usd: f64,
    pub proposals_today: u32,
    pub max_per_day: u32,
    pub starts_today: u32,
    pub act_max_per_day: u32,
    pub suggested: usize,
    pub open: usize,
    /// Quiet hours are on right now.
    pub quiet_now: bool,
    /// `""` not offered yet, `declined` or `accepted`.
    pub briefing_offer: String,
    /// The id of the briefing schedule, if one exists.
    pub briefing_schedule: Option<String>,
}

pub fn status(state: &AppState) -> ProactiveStatus {
    let tasks = state.tasks();
    let config = tasks.proactive_config();
    let heartbeat = tasks.heartbeat_state().load();
    let ledger = kairos_core::usage::Ledger::new(tasks.dirs().usage.clone());
    let items = tasks.backlog().list();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let counted = heartbeat.day == today;
    let next_tick_at = (config.mode != kairos_core::config::ProactiveMode::Off).then(|| {
        let last = heartbeat
            .last_tick_at
            .as_deref()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map_or_else(Utc::now, |at| at.with_timezone(&Utc));
        (last + chrono::Duration::minutes(i64::from(config.interval_minutes))).to_rfc3339()
    });
    let briefing = tasks.schedules().list().into_iter().find(|s| s.briefing).map(|s| s.id);
    ProactiveStatus {
        mode: config.mode.as_str().to_owned(),
        interval_minutes: config.interval_minutes,
        last_tick: heartbeat.last_tick.map(TickView::from),
        next_tick_at,
        spent_today_usd: ledger.heartbeat_today(),
        daily_cap_usd: config.daily_usd,
        proposals_today: if counted { heartbeat.proposals_today } else { 0 },
        max_per_day: config.max_per_day,
        starts_today: if counted { heartbeat.starts_today } else { 0 },
        act_max_per_day: config.act_max_per_day,
        suggested: items.iter().filter(|i| i.status == ItemStatus::Suggested).count(),
        open: items.iter().filter(|i| i.status.is_open() && i.kind != Kind::Note).count(),
        quiet_now: tasks.quiet_now_local(),
        briefing_offer: heartbeat.briefing_offer,
        briefing_schedule: briefing,
    }
}

pub async fn get_status(State(state): State<AppState>) -> Json<ProactiveStatus> {
    Json(status(&state))
}

/// "지금 점검": one tick now.
pub async fn tick_now(State(state): State<AppState>) -> Response {
    let tasks = state.tasks();
    if tasks.proactive_config().mode == kairos_core::config::ProactiveMode::Off {
        return error(
            StatusCode::CONFLICT,
            "능동성이 꺼져 있습니다. 설정의 능동성에서 '제안' 이상으로 바꾸세요.",
        );
    }
    let record = tasks.heartbeat_tick(Utc::now(), &chrono::Local, true).await;
    Json(TickView::from(record)).into_response()
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct BriefingBody {
    /// Turn the morning briefing on (true) or decline the offer (false).
    pub accept: bool,
}

const BRIEFING_PROMPT: &str = "Write a short morning briefing for the user in Korean: what is open on their list, \
what finished or failed since yesterday, anything waiting for their answer, and at most three things worth doing today. \
Use only the data below, keep it under 150 words, and do not start any other work.";

/// Answers the one-time offer of a morning briefing.
pub async fn briefing_offer(
    State(state): State<AppState>,
    Json(body): Json<BriefingBody>,
) -> Response {
    let tasks = state.tasks();
    let store = tasks.heartbeat_state();
    if body.accept {
        let mut spec = ScheduleSpec::new(
            "하루 시작 브리핑",
            BRIEFING_PROMPT,
            Rule::Daily { time: "08:30".to_owned() },
        );
        spec.briefing = true;
        // A short summary does not need the main model.
        spec.options.model = Some(tasks.settings().small_model.clone());
        spec.options.effort = Some("low".to_owned());
        let created =
            match tasks.schedules().create(spec, &Origin::user(), Utc::now(), &chrono::Local) {
                Ok(schedule) => schedule,
                Err(failure) => return reply(failure),
            };
        let _ = store.modify(|s| s.briefing_offer = "accepted".to_owned());
        return (StatusCode::CREATED, Json(schedule_view(&state, &created))).into_response();
    }
    let _ = store.modify(|s| s.briefing_offer = "declined".to_owned());
    StatusCode::NO_CONTENT.into_response()
}

/// The newest entries of the change history of one kind of stored state.
pub async fn history(State(state): State<AppState>, UrlPath(kind): UrlPath<String>) -> Response {
    let tasks = state.tasks();
    let entries = match kind.as_str() {
        "schedules" => tasks.schedules().journal().read(100),
        "watchers" => tasks.watchers().journal().read(100),
        "backlog" => tasks.backlog().journal().read(100),
        _ => return error(StatusCode::NOT_FOUND, "알 수 없는 기록입니다."),
    };
    Json(entries).into_response()
}
