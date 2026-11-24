//! What the settings screen shows about Kairos's own protection, and the
//! user's decisions about changes nobody announced.

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use kairos_core::{
    config::{ClassifierMode, IsolationMode, IsolationNetwork},
    security::{self, LogEntry},
};
use kairos_tools::{
    isolation::IsolationStatus,
    trust::{self, Resolution},
};
use serde::{Deserialize, Serialize};

use crate::{AppState, TaskEvent, error};

/// The kind of protected file, in Korean.
pub(crate) fn kind_label(kind: &str) -> &'static str {
    match kind {
        "rules" => "승인 규칙",
        "schedules" => "예약",
        "watchers" => "감시",
        "config" => "설정 파일",
        "skills" => "스킬",
        "memory" => "기억",
        "remote" => "원격 접속",
        _ => "보호된 파일",
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct IsolationInfo {
    /// `auto` or `off` (the setting).
    #[cfg_attr(test, ts(type = "\"auto\" | \"off\""))]
    pub mode: &'static str,
    /// Commands run isolated right now.
    pub active: bool,
    /// `available`, `unavailable`, `timed_out` or `off`.
    #[cfg_attr(test, ts(type = "\"available\" | \"unavailable\" | \"timed_out\" | \"off\""))]
    pub status: &'static str,
    /// Why, in plain Korean.
    pub detail: String,
    /// `allow`, `listed` or `deny`.
    #[cfg_attr(test, ts(type = "\"allow\" | \"listed\" | \"deny\""))]
    pub network: &'static str,
    pub hosts: Vec<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct TokenInfo {
    /// `memory`: made at launch and never written down; `file`: kept in a file for the printed link.
    #[cfg_attr(test, ts(type = "\"memory\" | \"file\""))]
    pub mode: &'static str,
    /// Approvals and other changes also need a secret that is never written to disk.
    pub guard: bool,
    /// The token came from `KAIROS_APP_TOKEN` (tests and CI).
    pub env_override: bool,
}

/// The short version, sent with `/api/info`.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct SecurityInfo {
    pub isolation: IsolationInfo,
    pub token: TokenInfo,
    /// `extended` or `basic`.
    #[cfg_attr(test, ts(type = "\"extended\" | \"basic\""))]
    pub classifier: &'static str,
    pub protect_state: bool,
    pub tamper_check: bool,
    /// Changes waiting for the user's decision.
    #[cfg_attr(test, ts(type = "number"))]
    pub open_changes: usize,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct Location {
    pub label: String,
    pub path: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct SecurityEvent {
    /// RFC 3339.
    pub time: String,
    /// `tamper`, `kept`, `restored` or `edited`.
    pub event: String,
    pub kind: String,
    pub kind_label: String,
    pub files: Vec<String>,
    pub task: Option<String>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub id: Option<u64>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct OpenChange {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    pub kind: String,
    pub kind_label: String,
    pub files: Vec<String>,
    pub can_restore: bool,
    pub task: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct SecurityView {
    pub info: SecurityInfo,
    pub locations: Vec<Location>,
    pub events: Vec<SecurityEvent>,
    pub open: Vec<OpenChange>,
}

fn isolation_info(state: &AppState) -> IsolationInfo {
    let settings = state.tasks().settings();
    let toolbox = state.tasks().toolbox();
    let status = toolbox.isolation.status();
    let mode = settings.security.isolation;
    let (label, active, detail) = match (&status, mode) {
        (_, IsolationMode::Off) => {
            ("off", false, "설정에서 꺼져 있습니다. 명령은 보호막 없이 실행됩니다.".to_owned())
        }
        (IsolationStatus::Available { detail }, IsolationMode::Auto) => (
            "available",
            true,
            format!(
                "켜져 있습니다({detail}). 명령은 작업 폴더에만 쓸 수 있고, Kairos 데이터 폴더는 읽을 수 없습니다. 작업 폴더 밖을 바꿔야 하는 명령은 승인을 받은 뒤 격리 밖에서 실행됩니다."
            ),
        ),
        (IsolationStatus::Unavailable { reason }, IsolationMode::Auto) => (
            "unavailable",
            false,
            format!(
                "이 PC에서는 쓸 수 없습니다({reason}). 명령은 격리 없이 실행되므로 승인과 변경 감지만 보호합니다."
            ),
        ),
        (IsolationStatus::TimedOut, IsolationMode::Auto) => (
            "timed_out",
            false,
            "시작할 때 확인이 제때 끝나지 않아 쓰지 않습니다. 명령은 격리 없이 실행됩니다."
                .to_owned(),
        ),
    };
    let (network, hosts) = match settings.security.isolation_network {
        IsolationNetwork::Allow => ("allow", Vec::new()),
        IsolationNetwork::Listed => ("listed", settings.security.isolation_hosts.clone()),
        IsolationNetwork::Deny => ("deny", Vec::new()),
    };
    IsolationInfo {
        mode: if mode == IsolationMode::Auto { "auto" } else { "off" },
        active,
        status: label,
        detail,
        network,
        hosts,
    }
}

fn watched_paths(state: &AppState) -> Vec<std::path::PathBuf> {
    let file = state.tasks().config_state().map(|c| c.path).or_else(security::config_file);
    security::register(state.tasks().dirs(), file.as_deref())
}

pub(crate) fn info(state: &AppState) -> SecurityInfo {
    let settings = state.tasks().settings();
    SecurityInfo {
        isolation: isolation_info(state),
        token: TokenInfo {
            mode: state.token_mode.as_str(),
            guard: state.guard.is_some(),
            env_override: state.token_mode.env_override(),
        },
        classifier: match settings.security.classifier {
            ClassifierMode::Extended => "extended",
            ClassifierMode::Basic => "basic",
        },
        protect_state: settings.security.protect_state,
        tamper_check: settings.security.tamper_check,
        open_changes: trust::open_changes(&watched_paths(state)).len(),
    }
}

fn task_of(root: &std::path::Path, id: u64) -> Option<String> {
    security::recent(root, 500)
        .into_iter()
        .find(|entry| entry.id == Some(id) && entry.event == "tamper")
        .and_then(|entry| entry.task)
}

pub(crate) async fn view(State(state): State<AppState>) -> Json<SecurityView> {
    let root = state.tasks().data_dir().to_path_buf();
    let watched = watched_paths(&state);
    // With nothing running, a change since the last look is the user's own edit.
    if !trust::task_running() {
        for report in trust::scan(&watched) {
            if let trust::Report::Adopted(change) = report {
                security::record(
                    &root,
                    &LogEntry::new("edited", change.kind, &change.files, None, None),
                );
            }
        }
    }
    let mut locations = vec![Location {
        label: "Kairos 데이터 폴더".to_owned(),
        path: root.display().to_string(),
    }];
    if let Some(file) = state.tasks().config_state().map(|c| c.path).or_else(security::config_file)
    {
        locations
            .push(Location { label: "설정 파일".to_owned(), path: file.display().to_string() });
    }
    locations.push(match state.token_mode {
        crate::TokenMode::File => Location {
            label: "접근 토큰 파일".to_owned(),
            path: root.join("server-token").display().to_string(),
        },
        crate::TokenMode::Memory { .. } => Location {
            label: "접근 토큰".to_owned(),
            path: "(파일 없음, 실행하는 동안 메모리에만 있음)".to_owned(),
        },
    });
    if let Some(addr) = state.listen_addr() {
        locations.push(Location { label: "로컬 API 주소".to_owned(), path: addr.to_string() });
    }
    let events = security::recent(&root, 30)
        .into_iter()
        .map(|entry| SecurityEvent {
            kind_label: kind_label(&entry.kind).to_owned(),
            time: entry.time,
            event: entry.event,
            kind: entry.kind,
            files: entry.files,
            task: entry.task,
            id: entry.id,
        })
        .collect();
    let open: Vec<OpenChange> = trust::open_changes(&watched)
        .into_iter()
        .map(|change| OpenChange {
            task: task_of(&root, change.id),
            kind_label: kind_label(change.kind.as_str()).to_owned(),
            kind: change.kind.as_str().to_owned(),
            id: change.id,
            files: change.files,
            can_restore: change.can_restore,
        })
        .collect();
    Json(SecurityView { info: info(&state), locations, events, open })
}

/// What changed, as text (`-` lines were removed, `+` lines added).
pub(crate) async fn change_diff(
    State(_state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
) -> Response {
    match trust::diff_text(id) {
        Some(text) => Json(serde_json::json!({ "text": text })).into_response(),
        None => error(
            StatusCode::NOT_FOUND,
            "이 변경은 이미 처리되었거나 앱을 다시 시작해 더는 비교할 수 없습니다.",
        ),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct ResolveBody {
    /// `keep` or `restore`.
    pub action: String,
}

pub(crate) async fn resolve(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<ResolveBody>,
) -> Response {
    let how = match body.action.as_str() {
        "keep" => Resolution::Keep,
        "restore" => Resolution::Restore,
        _ => return error(StatusCode::BAD_REQUEST, "keep 또는 restore여야 합니다."),
    };
    let root = state.tasks().data_dir().to_path_buf();
    let task = task_of(&root, id);
    let change = match trust::resolve(id, how) {
        Ok(change) => change,
        Err(message) if message == "no such change" => {
            return error(
                StatusCode::NOT_FOUND,
                "이 변경은 이미 처리되었거나 앱을 다시 시작해 더는 되돌릴 수 없습니다.",
            );
        }
        Err(message) => {
            tracing::warn!(%message, "cannot restore a protected file");
            return error(
                StatusCode::CONFLICT,
                "이전 내용을 다시 쓰지 못했습니다. 파일이 너무 크거나 열려 있을 수 있습니다.",
            );
        }
    };
    let outcome = if how == Resolution::Keep { "kept" } else { "restored" };
    security::record(
        &root,
        &LogEntry::new(outcome, change.kind, &change.files, task.as_deref(), Some(id)),
    );
    if let Some(task) = task {
        state
            .tasks()
            .push_event(&task, TaskEvent::TamperResolved { id, outcome: outcome.to_owned() });
    }
    StatusCode::NO_CONTENT.into_response()
}
