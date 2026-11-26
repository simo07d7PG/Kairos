//! What Kairos keeps about the owner, as the server serves it: the profile and notes with their
//! provenance (`kairos_core::memory`), the journal (`kairos_core::journal`), the recall the desk
//! gets for every message of his, the lines drawn in the thread when something is kept, and the
//! API of the 기억 screen. His own corrections need no approval: they are his words. Each one is
//! kept in the same history, and the desk takes note of it without a turn.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path as UrlPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use kairos_core::{
    journal,
    memory::{Line, MAX_PROFILE_TOKENS, MemoryStore, Provenance},
    proactive::{StoreError, followups::FollowUp},
    recall,
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState, error,
    events::{Status, TaskEvent},
    jobs::{TaskManager, clip},
    store::TaskEntry,
    thread::Speaker,
    wake::WakeKind,
};

impl TaskManager {
    /// The profile and notes of this data directory (whether or not memory is on for runs).
    pub(crate) fn memory(&self) -> MemoryStore {
        MemoryStore::new(&self.dirs().root, &self.dirs().memories)
    }

    /// Runs read and write the profile and notes.
    pub(crate) fn memory_on(&self) -> bool {
        self.toolbox().memory.is_some()
    }

    /// The provenance of a change Kairos itself makes now (`by`: `kairos`, `consolidation`, ...).
    pub(crate) fn provenance(&self, by: &str) -> Provenance {
        Provenance {
            at: self.toolbox().clock.now().to_rfc3339(),
            by: by.to_owned(),
            seq: self.thread().last_owner_seq(),
            job: None,
        }
    }

    /// Draws a kept line into the thread as it is now.
    pub(crate) fn draw_remembered(
        &self,
        from: Speaker,
        job: Option<&str>,
        id: &str,
        action: &str,
        before: Option<String>,
    ) {
        let Some(line) = self.memory().get(id) else { return };
        let before = before.or_else(|| {
            (action == "replaced")
                .then(|| self.memory().history(id).pop()?.before.map(|line| line.text))
                .flatten()
        });
        self.thread().append(from, job, remembered_event(&line, action, before));
        self.state_changed();
    }

    /// Adds an entry to the journal.
    pub(crate) fn journal(&self, entry: &journal::Entry) {
        journal::record(&self.dirs().root, entry);
    }

    /// A promise in the journal.
    pub(crate) fn journal_promise(&self, item: &FollowUp, action: &str) {
        let mut entry =
            journal::Entry::new(&self.toolbox().clock.now().to_rfc3339(), "promise", &item.what);
        entry.status = Some(action.to_owned());
        entry.id = Some(item.label());
        self.journal(&entry);
    }

    /// A job that ended, in the journal: its report and the files it made or changed.
    pub(crate) fn journal_job(&self, entry: &Arc<TaskEntry>, finished: &TaskEvent) {
        let TaskEvent::Finished { status, message, report, answer, .. } = finished else { return };
        let (id, title, workdir, changed) = {
            let state = entry.lock();
            let changed: Vec<String> = state
                .log
                .iter()
                .filter_map(|event| match event {
                    TaskEvent::FilesChanged { files } => {
                        Some(files.iter().map(|file| file.path.clone()).collect::<Vec<_>>())
                    }
                    _ => None,
                })
                .flatten()
                .collect();
            (
                state.summary.id.clone(),
                state.summary.title.clone(),
                state.summary.workdir.clone(),
                changed,
            )
        };
        let mut record =
            journal::Entry::new(&self.toolbox().clock.now().to_rfc3339(), "job", &title);
        record.status = Some(status_code(*status).to_owned());
        record.job = Some(id);
        record.did = report
            .as_ref()
            .map(|report| report.did.clone())
            .or_else(|| answer.clone())
            .or_else(|| Some(message.clone()));
        let mut files: Vec<String> = Vec::new();
        let absolute = |path: &str| {
            let path = std::path::Path::new(path);
            if path.is_absolute() {
                path.display().to_string()
            } else {
                std::path::Path::new(&workdir).join(path).display().to_string()
            }
        };
        for path in report.iter().flat_map(|r| r.files.iter()).chain(changed.iter()) {
            let path = absolute(path);
            if !files.contains(&path) {
                files.push(path);
            }
        }
        record.files = files;
        if let Some(report) = report {
            record.evidence = report.evidence.clone();
            record.not_verified = report.not_verified.clone();
            record.pending = report.pending.clone();
        }
        self.journal(&record);
    }

    /// What the records say about one message of his (thread entry `current`), as lines for the
    /// desk's now-block: at most three hits that cover enough of it, from before the session
    /// (`before`: the session's first thread entry). Facts from outside are left out here;
    /// `recall` finds them.
    pub(crate) fn recall_for(
        &self,
        text: &str,
        before: Option<u64>,
        current: Option<u64>,
    ) -> Vec<String> {
        if !self.memory_on() || !recall::worth_recalling(text) {
            return Vec::new();
        }
        // The thread is indexed once per entry; the journal and the notes are read afresh.
        let mut docs = self.thread().indexed(before);
        docs.retain(|indexed| current.is_none() || indexed.doc.seq != current);
        docs.extend(
            recall::records(&self.dirs().root, Some(&self.dirs().memories))
                .into_iter()
                .filter(|doc| !doc.outside)
                .map(|doc| std::sync::Arc::new(recall::Indexed::new(doc))),
        );
        let toolbox = self.toolbox();
        let hits = recall::search_indexed(
            docs.iter().map(|indexed| indexed.as_ref()),
            text,
            toolbox.clock.now(),
            recall::AUTO,
            None,
        );
        if hits.is_empty() {
            return Vec::new();
        }
        let mut lines = vec![
            "Recall: what the records hold about his message (they may not be relevant; say where \
             a fact is from when you use it):"
                .to_owned(),
        ];
        lines.extend(
            recall::render(&hits, &toolbox.clock.zone(), recall::AUTO.max_chars)
                .into_iter()
                .map(|line| format!("- {line}")),
        );
        lines
    }

    /// His change to what Kairos keeps: drawn in the thread and noted in the desk's session.
    fn owner_changed(&self, id: &str, action: &str, line: &Line, before: Option<String>) {
        self.thread().append(Speaker::Owner, None, remembered_event(line, action, before));
        let words = match action {
            "edited" => format!("corrected {id}; it now says \"{}\"", clip(&line.text, 300)),
            "forgotten" => format!("removed {id} (\"{}\"); do not use it", clip(&line.text, 300)),
            "cancelled" => format!("took back the last change of {id}"),
            other => format!("{other} {id}"),
        };
        self.wakes().push(WakeKind::Noted {
            text: format!("[Kairos event] On the 기억 screen the owner {words}."),
        });
        self.state_changed();
    }
}

/// The thread's line for a kept line.
pub(crate) fn remembered_event(line: &Line, action: &str, before: Option<String>) -> TaskEvent {
    TaskEvent::Remembered {
        id: line.id.clone(),
        action: action.to_owned(),
        text: line.text.clone(),
        before,
        source: line.source.as_str().to_owned(),
        section: line.section.map(|s| s.as_str().to_owned()),
        topic: line.topic.clone(),
    }
}

fn status_code(status: Status) -> &'static str {
    match status {
        Status::Completed => "done",
        Status::Partial => "partial",
        Status::Blocked => "blocked",
        Status::NeedsConfirmation => "needs_check",
        Status::Failed => "failed",
        Status::Stopped => "stopped",
        Status::Refused => "refused",
        Status::Interrupted => "interrupted",
        Status::BudgetExceeded => "budget",
        Status::TurnLimit => "turn_limit",
        _ => "ended",
    }
}

// ----- the API ------------------------------------------------------------------------------

/// A kept line as the 기억 screen shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct LineView {
    pub id: String,
    pub text: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub section: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub topic: Option<String>,
    pub source: String,
    pub at: String,
    pub by: String,
    #[cfg_attr(test, ts(optional = nullable, type = "number"))]
    pub seq: Option<u64>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub job: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub mutes: Option<String>,
}

impl From<&Line> for LineView {
    fn from(line: &Line) -> Self {
        Self {
            id: line.id.clone(),
            text: line.text.clone(),
            section: line.section.map(|s| s.as_str().to_owned()),
            topic: line.topic.clone(),
            source: line.source.as_str().to_owned(),
            at: line.at.clone(),
            by: line.by.clone(),
            seq: line.seq,
            job: line.job.clone(),
            mutes: line.mutes.map(|m| m.as_str().to_owned()),
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct JournalDay {
    pub day: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: usize,
}

/// Everything the 기억 screen shows.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct MemoryView {
    /// Runs read and write the profile and notes.
    pub on: bool,
    pub profile: Vec<LineView>,
    #[cfg_attr(test, ts(type = "number"))]
    pub tokens: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_tokens: usize,
    pub notes: Vec<LineView>,
    /// Lines the daily consolidation proposed that wait for his word.
    pub proposals: Vec<crate::consolidate::ProposalView>,
    /// Days with journal entries, newest first.
    pub days: Vec<JournalDay>,
}

/// One earlier version of a line.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct VersionView {
    /// Its index, for restoring it.
    #[cfg_attr(test, ts(type = "number"))]
    pub version: usize,
    pub at: String,
    /// `earlier` (the text from before the log), `added`, `replaced`, `edited`, `forgotten`,
    /// `restored`, `cancelled` or `imported`.
    pub action: String,
    pub by: String,
    /// The text that version had (none for a line that was forgotten).
    #[cfg_attr(test, ts(optional = nullable))]
    pub text: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub source: Option<String>,
}

/// One journal entry as the 기억 screen shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct JournalEntryView {
    pub at: String,
    pub kind: String,
    pub title: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub status: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub did: Option<String>,
    pub files: Vec<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub job: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub id: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
pub struct EditLineBody {
    pub text: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
pub struct RestoreLineBody {
    #[cfg_attr(test, ts(type = "number"))]
    pub version: usize,
}

#[derive(Deserialize)]
pub struct DayQuery {
    #[serde(default)]
    day: String,
}

fn memory_error(failure: &StoreError) -> Response {
    match failure {
        StoreError::NotFound => error(StatusCode::NOT_FOUND, "그 기억이 없어요."),
        StoreError::Limit(_) => error(
            StatusCode::BAD_REQUEST,
            "프로필이 꽉 찼어요. 다른 줄을 줄이거나 지운 뒤 다시 해 주세요.",
        ),
        StoreError::Invalid(message) if message.contains("empty") => {
            error(StatusCode::BAD_REQUEST, "내용을 적어 주세요.")
        }
        StoreError::Invalid(message) if message.contains("changed again") => {
            error(StatusCode::CONFLICT, "그 뒤로 또 바뀐 기억이라 되돌리지 않았어요.")
        }
        StoreError::Invalid(_) => error(StatusCode::BAD_REQUEST, "그렇게 바꿀 수 없는 기억이에요."),
        StoreError::Io(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "기억을 저장하지 못했어요. 로그를 확인해 주세요.",
        ),
    }
}

pub async fn overview(State(state): State<AppState>) -> Json<MemoryView> {
    let tasks = state.tasks();
    let store = tasks.memory();
    let profile = store.profile();
    let mut notes = store.notes();
    notes.sort_by(|a, b| b.at.cmp(&a.at));
    Json(MemoryView {
        on: tasks.memory_on(),
        tokens: store.profile_tokens(),
        max_tokens: MAX_PROFILE_TOKENS,
        profile: profile.iter().map(LineView::from).collect(),
        notes: notes.iter().map(LineView::from).collect(),
        proposals: tasks.pending_proposals(),
        days: journal::days(&tasks.dirs().root)
            .into_iter()
            .map(|(day, count)| JournalDay { day, count })
            .collect(),
    })
}

pub async fn edit_line(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<EditLineBody>,
) -> Response {
    let tasks = state.tasks();
    let before = tasks.memory().get(&id).map(|line| line.text);
    match tasks.memory().edit(&id, &body.text, &tasks.provenance("owner")) {
        Ok(line) => {
            tasks.owner_changed(&id, "edited", &line, before);
            Json(LineView::from(&line)).into_response()
        }
        Err(failure) => memory_error(&failure),
    }
}

pub async fn forget_line(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let tasks = state.tasks();
    match tasks.memory().forget(&id, &tasks.provenance("owner")) {
        Ok(line) => {
            tasks.owner_changed(&id, "forgotten", &line, None);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(failure) => memory_error(&failure),
    }
}

/// The 취소 on "기억해 둘게요": takes back the newest change of that line.
pub async fn cancel_line(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let tasks = state.tasks();
    let now = tasks.memory().get(&id);
    match tasks.memory().cancel(&id, &tasks.provenance("owner")) {
        Ok(after) => {
            let shown = after.clone().or(now);
            if let Some(line) = shown {
                tasks.owner_changed(&id, "cancelled", &line, None);
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(failure) => memory_error(&failure),
    }
}

pub async fn line_history(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let versions = state.tasks().memory().versions(&id);
    if versions.is_empty() {
        return memory_error(&StoreError::NotFound);
    }
    let versions: Vec<VersionView> = versions
        .into_iter()
        .enumerate()
        .map(|(version, v)| {
            let shown = v.line.as_ref().or(v.gone.as_ref());
            VersionView {
                version,
                at: v.at,
                action: v.action,
                by: v.by,
                text: v.line.as_ref().map(|line| line.text.clone()),
                source: shown.map(|line| line.source.as_str().to_owned()),
            }
        })
        .collect();
    Json(versions).into_response()
}

pub async fn restore_line(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<RestoreLineBody>,
) -> Response {
    let tasks = state.tasks();
    let before = tasks.memory().get(&id).map(|line| line.text);
    match tasks.memory().restore(&id, body.version, &tasks.provenance("owner")) {
        Ok(line) => {
            tasks.owner_changed(&id, "edited", &line, before);
            Json(LineView::from(&line)).into_response()
        }
        Err(failure) => memory_error(&failure),
    }
}

/// The journal of one day.
pub async fn journal_day(
    State(state): State<AppState>,
    Query(query): Query<DayQuery>,
) -> Json<Vec<JournalEntryView>> {
    let entries = journal::of_day(&state.tasks().dirs().root, query.day.trim());
    Json(
        entries
            .into_iter()
            .map(|entry| JournalEntryView {
                at: entry.at,
                kind: entry.kind,
                title: entry.title,
                status: entry.status,
                did: entry.did,
                files: entry.files,
                job: entry.job,
                id: entry.id,
            })
            .collect(),
    )
}
