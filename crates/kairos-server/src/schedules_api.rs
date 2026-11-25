//! The promises the stored schedules keep, for 오늘's 약속. Until the follow-ups of WP5 replace
//! them, a schedule is made by the model (with his approval) and when it comes due it wakes the
//! desk in the thread; here he can see, pause and remove them.

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use kairos_core::proactive::{
    Origin, StoreError,
    schedules::{Schedule, SchedulePatch, ScheduleStore},
};
use serde::{Deserialize, Serialize};

use crate::{AppState, error};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ScheduleView {
    pub id: String,
    pub name: String,
    pub prompt: String,
    /// The rule in words.
    pub rule: String,
    pub enabled: bool,
    /// When it comes due next (RFC 3339), if it is on and has a next time.
    pub next_run: Option<String>,
    pub last_fired_at: Option<String>,
    /// A firing waits to be handled.
    pub pending: bool,
}

fn view(schedule: &Schedule) -> ScheduleView {
    ScheduleView {
        id: schedule.id.clone(),
        name: schedule.name.clone(),
        prompt: schedule.prompt.clone(),
        rule: schedule.rule.describe(),
        enabled: schedule.enabled,
        next_run: schedule.next_run(&chrono::Local).map(|t| t.to_rfc3339()),
        last_fired_at: schedule.last_fired_at.clone(),
        pending: schedule.pending,
    }
}

fn store(state: &AppState) -> ScheduleStore {
    ScheduleStore::new(&state.tasks().dirs().root)
}

fn reply(failure: StoreError) -> Response {
    match failure {
        StoreError::NotFound => error(StatusCode::NOT_FOUND, "해당 약속이 없어요."),
        StoreError::Invalid(message) | StoreError::Limit(message) => {
            error(StatusCode::BAD_REQUEST, &format!("바꿀 수 없어요 ({message})."))
        }
        StoreError::Io(message) => {
            tracing::warn!(%message, "cannot save");
            error(StatusCode::SERVICE_UNAVAILABLE, "저장하지 못했어요. 로그를 확인해 주세요.")
        }
    }
}

pub async fn list(State(state): State<AppState>) -> Json<Vec<ScheduleView>> {
    Json(store(&state).list().iter().map(view).collect())
}

/// Pauses or resumes a promise.
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "ScheduleBody"))]
#[derive(Debug, Default, Deserialize)]
pub struct Body {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub enabled: Option<bool>,
}

pub async fn update(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<Body>,
) -> Response {
    let patch = SchedulePatch { enabled: body.enabled, ..SchedulePatch::default() };
    match store(&state).update(&id, patch, &Origin::user(), Utc::now(), &chrono::Local) {
        Ok(schedule) => Json(view(&schedule)).into_response(),
        Err(failure) => reply(failure),
    }
}

pub async fn delete(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match store(&state).delete(&id, &Origin::user()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => reply(failure),
    }
}
