//! The API of what Kairos does with its hands: grants (권한), undo records (되돌리기) and the
//! held store (보관함).

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use kairos_core::grants::{Grant, HistoryLine};
use kairos_tools::{
    held::{self, Manifest},
    undo,
};
use serde::{Deserialize, Serialize};

use crate::{AppState, error, events::UndoView, rules_api::RuleView, task_error};

/// A grant, for 권한.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct GrantView {
    /// `G-3`.
    pub id: String,
    pub rule: RuleView,
    pub created_at: String,
    /// None: a rule carried over from an earlier version, which had no expiry.
    pub expires_at: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub uses: u64,
    pub last_used_at: Option<String>,
    /// The card it was given on.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub decision: Option<u64>,
}

impl From<Grant> for GrantView {
    fn from(grant: Grant) -> Self {
        Self {
            id: grant.id,
            rule: (&grant.spec).into(),
            created_at: grant.created_at,
            expires_at: grant.expires_at,
            uses: grant.uses,
            last_used_at: grant.last_used_at,
            decision: grant.decision,
        }
    }
}

/// One change of the grants.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct GrantChange {
    pub at: String,
    /// `granted`, `revoked`, `expired`, `migrated` or `dropped`.
    pub action: String,
    pub rule: RuleView,
    pub id: Option<String>,
    pub note: Option<String>,
}

impl From<HistoryLine> for GrantChange {
    fn from(line: HistoryLine) -> Self {
        Self {
            at: line.at,
            action: line.action,
            rule: (&line.spec).into(),
            id: line.id,
            note: line.note,
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct GrantsView {
    pub grants: Vec<GrantView>,
    /// Newest first.
    pub history: Vec<GrantChange>,
}

pub async fn grants(State(state): State<AppState>) -> Json<GrantsView> {
    let store = state.tasks().grants();
    let mut history: Vec<GrantChange> =
        store.history().into_iter().map(GrantChange::from).collect();
    history.reverse();
    Json(GrantsView { grants: store.list().into_iter().map(GrantView::from).collect(), history })
}

pub async fn revoke(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().grants().revoke(&id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "그런 허락이 없어요."),
        Err(failure) => {
            tracing::warn!(error = %failure, "cannot revoke a grant");
            error(StatusCode::INTERNAL_SERVER_ERROR, "허락을 거두지 못했어요.")
        }
    }
}

/// One change of a report, for the undo view.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct UndoEntryView {
    #[cfg_attr(test, ts(type = "number"))]
    pub seq: u64,
    /// `moved`, `copied`, `made`, `held`, `written` or `unrecorded`.
    pub kind: String,
    /// The path it concerns, or the command.
    pub path: String,
    /// Where it went (a move).
    pub to: Option<String>,
    /// Already undone (or tried).
    pub done: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct UndoEntries {
    pub key: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub reversible: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub unrecorded: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub undone: usize,
    pub entries: Vec<UndoEntryView>,
}

pub async fn undo_view(State(state): State<AppState>, UrlPath(key): UrlPath<String>) -> Response {
    let (summary, entries) = match state.tasks().undo_entries(&key) {
        Ok(found) => found,
        Err(failure) => return task_error(failure),
    };
    let done = undo::read(&kairos_tools::undo::path_for(state.tasks().data_dir(), &key)).1;
    let entries = entries
        .into_iter()
        .map(|entry| {
            let (kind, path, to) = match entry.change {
                undo::Change::Moved { from, to, .. } => ("moved", from, Some(to)),
                undo::Change::Copied { to, .. } => ("copied", to, None),
                undo::Change::Made { path } => ("made", path, None),
                undo::Change::Held { items, .. } => ("held", items.join(", "), None),
                undo::Change::Written { path, .. } => ("written", path, None),
                undo::Change::Unrecorded { what, .. } => ("unrecorded", what, None),
            };
            UndoEntryView {
                seq: entry.seq,
                kind: kind.to_owned(),
                path,
                to,
                done: done.contains_key(&entry.seq),
            }
        })
        .collect();
    Json(UndoEntries {
        key,
        reversible: summary.reversible,
        unrecorded: summary.unrecorded,
        undone: summary.undone,
        entries,
    })
    .into_response()
}

pub async fn undo(State(state): State<AppState>, UrlPath(key): UrlPath<String>) -> Response {
    let tasks = state.tasks_arc();
    match tokio::task::spawn_blocking(move || tasks.undo(&key)).await {
        Ok(Ok(view)) => Json::<UndoView>(view).into_response(),
        Ok(Err(failure)) => task_error(failure),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "되돌리지 못했어요."),
    }
}

/// One held item.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct HeldItemView {
    pub original: String,
    pub dir: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    /// Already back where it was.
    pub restored: bool,
}

/// One hold, for 보관함.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct HeldView {
    pub id: String,
    pub at: String,
    /// The job (or desk turn) that held it.
    pub by: String,
    /// The job's title, when it is a job.
    pub by_title: Option<String>,
    pub why: String,
    pub items: Vec<HeldItemView>,
    /// Bytes still held.
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub age_days: i64,
    /// Kept 30 days or more: he is offered to empty it.
    pub due: bool,
}

fn held_view(state: &AppState, manifest: Manifest) -> HeldView {
    let age_days = held::age_days(&manifest, chrono::Local::now().fixed_offset());
    let by_title = state.tasks().snapshot(&manifest.by).ok().map(|snapshot| snapshot.task.title);
    HeldView {
        size: manifest.kept().map(|item| item.size).sum(),
        items: manifest
            .items
            .iter()
            .map(|item| HeldItemView {
                original: item.original.clone(),
                dir: item.dir,
                size: item.size,
                restored: item.restored_at.is_some(),
            })
            .collect(),
        id: manifest.id,
        at: manifest.at,
        by: manifest.by,
        by_title,
        why: manifest.why,
        age_days,
        due: age_days >= held::KEEP_DAYS,
    }
}

pub async fn held_list(State(state): State<AppState>) -> Json<Vec<HeldView>> {
    let list = state.tasks().held().list();
    Json(
        list.into_iter()
            .filter(|manifest| manifest.kept().next().is_some())
            .map(|manifest| held_view(&state, manifest))
            .collect(),
    )
}

/// How each item fared.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoredView {
    pub path: String,
    /// Why it stayed held: `occupied` (something is there now), `missing`, `failed`.
    pub skipped: Option<String>,
}

pub async fn held_restore(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let tasks = state.tasks_arc();
    match tokio::task::spawn_blocking(move || tasks.held().restore(&id, None)).await {
        Ok(Ok(items)) => Json(
            items
                .into_iter()
                .map(|item| RestoredView { path: item.path, skipped: item.skipped })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Ok(Err(_)) => error(StatusCode::NOT_FOUND, "그런 보관 묶음이 없어요."),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "되돌려 놓지 못했어요."),
    }
}

/// Deletes a hold for good: his own decision on the 보관함 page, never the model's.
pub async fn held_empty(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let tasks = state.tasks_arc();
    match tokio::task::spawn_blocking(move || tasks.held().empty(&id)).await {
        Ok(Ok(bytes)) => {
            tracing::info!(bytes, "a hold was emptied by the owner");
            Json(serde_json::json!({ "freed": bytes })).into_response()
        }
        Ok(Err(_)) => error(StatusCode::NOT_FOUND, "그런 보관 묶음이 없어요."),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "비우지 못했어요."),
    }
}
