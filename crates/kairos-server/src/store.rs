//! How runs are kept on disk.
//!
//! A job lives in `workspaces/<id>/`: `job.json` holds its summary, plan, waiting messages
//! and what it needs to resume (rewritten, small), and `events.jsonl` its log (appended at
//! each milestone; streamed text is written once it is complete). A conversation of an
//! earlier version has a `task.json` instead; it loads read only, as 기록.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use kairos_core::{agent::Transcript, rules::RuleSpec, task_lock::TaskLock};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::{
    activity::Activity,
    events::{PlanStep, QueuedMessage, Status, TaskEvent, TaskKind, TaskSnapshot, TaskSummary},
};

const EVENT_BUFFER: usize = 4096;
/// How many stored runs are loaded at startup, newest first.
const MAX_LOADED: usize = 500;
pub const LEGACY_FILE: &str = "task.json";
pub const JOB_FILE: &str = "job.json";
pub const EVENTS_FILE: &str = "events.jsonl";

/// What a job needs to be resumed, besides its transcript.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobState {
    /// Words for the next run, in order: his answers, his corrections, the harness's notes.
    #[serde(default)]
    pub follow_ups: Vec<FollowUp>,
    /// The total cost at which the next run stops to ask (USD).
    #[serde(default)]
    pub checkpoint_usd: Option<f64>,
    /// Kinds of action he allowed for the rest of the job.
    #[serde(default)]
    pub session_rules: Vec<RuleSpec>,
    /// When it joined the line (RFC 3339); the line is in this order.
    #[serde(default)]
    pub queued_at: Option<String>,
    /// The job has not run yet: it starts from its opener.
    #[serde(default)]
    pub fresh: bool,
    /// Opened while the owner was not asking (a promise came due, a watched place changed): it
    /// never uses the screen.
    #[serde(default)]
    pub unattended: bool,
}

/// One message for a job's next run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowUp {
    pub text: String,
    /// The owner's own words, which are shown in the job's log.
    #[serde(default)]
    pub owner: bool,
}

#[derive(Serialize, Deserialize)]
struct JobFile {
    task: TaskSummary,
    #[serde(default)]
    plan: Vec<PlanStep>,
    #[serde(default)]
    queued: Vec<QueuedMessage>,
    #[serde(default)]
    job: JobState,
}

pub(crate) struct TaskState {
    pub summary: TaskSummary,
    pub log: Vec<TaskEvent>,
    pub plan: Vec<PlanStep>,
    pub queued: Vec<QueuedMessage>,
    pub job: JobState,
    pub abort: Option<tokio::task::AbortHandle>,
    /// Held while the job runs; released as soon as it ends or is aborted.
    pub run_lock: Option<TaskLock>,
    /// Counts runs and stops, so a run that was stopped cannot report late into a later one.
    pub run: u64,
    /// Events not written to `events.jsonl` yet (streamed text that is still growing).
    unsaved: Vec<TaskEvent>,
    /// The last tool the job started: its name and summary, for the live state.
    pub step: Option<(String, String)>,
    /// The newest screenshot of the job.
    pub screen: Option<String>,
    /// The owner asked to pause it: the run stops at its next step.
    pub pause: bool,
}

pub(crate) struct TaskEntry {
    state: Mutex<TaskState>,
    pub events: broadcast::Sender<TaskEvent>,
    pub next_message: AtomicU64,
    /// The run's directory under `workspaces`.
    pub dir: PathBuf,
    save_lock: Mutex<()>,
    activity: Arc<Activity>,
}

impl TaskEntry {
    pub fn new(
        snapshot: TaskSnapshot,
        job: JobState,
        dir: PathBuf,
        activity: Arc<Activity>,
    ) -> Arc<Self> {
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let last_message = snapshot.queued.iter().map(|m| m.id).max().unwrap_or(0);
        Arc::new(Self {
            state: Mutex::new(TaskState {
                summary: snapshot.task,
                log: snapshot.events,
                plan: snapshot.plan,
                queued: snapshot.queued,
                job,
                abort: None,
                run_lock: None,
                run: 0,
                unsaved: Vec::new(),
                step: None,
                screen: None,
                pause: false,
            }),
            events,
            next_message: AtomicU64::new(last_message),
            dir,
            save_lock: Mutex::new(()),
            activity,
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, TaskState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn id(&self) -> String {
        self.lock().summary.id.clone()
    }

    pub fn is_job(&self) -> bool {
        self.lock().summary.kind == TaskKind::Job
    }

    /// Tells the activity tracker the run's current status.
    pub fn report_status(&self) {
        let (id, status) = {
            let state = self.lock();
            (state.summary.id.clone(), state.summary.status)
        };
        self.activity.set_status(&id, status);
    }

    /// Writes `job.json` and what the log gained. An old conversation is never written.
    pub fn save(&self) {
        let _order = self.save_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let (file, unsaved) = {
            let mut state = self.lock();
            if state.summary.kind != TaskKind::Job {
                return;
            }
            let file = JobFile {
                task: state.summary.clone(),
                plan: state.plan.clone(),
                queued: state.queued.clone(),
                job: state.job.clone(),
            };
            (file, std::mem::take(&mut state.unsaved))
        };
        if !unsaved.is_empty() {
            let mut text = String::new();
            for event in &unsaved {
                if let Ok(line) = serde_json::to_string(event) {
                    text.push_str(&line);
                    text.push('\n');
                }
            }
            let appended = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.dir.join(EVENTS_FILE))
                .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_data()));
            if let Err(error) = appended {
                tracing::warn!(%error, dir = %self.dir.display(), "cannot append to the job's log");
            }
        }
        if let Err(error) = write_atomic(&self.dir.join(JOB_FILE), &file) {
            tracing::warn!(%error, dir = %self.dir.display(), "cannot save the job");
        }
    }

    /// Records an event, updates the summary and tells the followers. Returns whether the run
    /// was still going (nothing is recorded after it ended).
    pub fn push(&self, event: TaskEvent) -> bool {
        let milestone = !matches!(
            event,
            TaskEvent::Text { .. }
                | TaskEvent::Thinking { .. }
                | TaskEvent::BlockStarted { .. }
                | TaskEvent::Retrying { .. }
        );
        {
            let mut state = self.lock();
            if !state.summary.status.is_active() {
                return false;
            }
            apply(&mut state, &event);
            match &event {
                TaskEvent::ToolStarted { name, summary } => {
                    state.step = Some((name.clone(), summary.clone()));
                }
                TaskEvent::Screenshot { file } => state.screen = Some(file.clone()),
                _ => {}
            }
            if !matches!(event, TaskEvent::BlockStarted { .. } | TaskEvent::Retrying { .. }) {
                merge_into(&mut state.unsaved, &event);
            }
        }
        if milestone {
            self.report_status();
        }
        let _ = self.events.send(event);
        if milestone {
            self.save();
        }
        true
    }

    /// Adds an event to the log of a run that may have ended (a decision about a change can
    /// come long after the run).
    pub fn push_late(&self, event: TaskEvent) {
        {
            let mut state = self.lock();
            state.log.push(event.clone());
            state.unsaved.push(event.clone());
        }
        let _ = self.events.send(event);
        self.save();
    }

    /// Sends an event that is not part of the saved log, and saves the job.
    pub fn live(&self, event: TaskEvent) {
        let _ = self.events.send(event);
        self.save();
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        let state = self.lock();
        TaskSnapshot {
            task: state.summary.clone(),
            events: state.log.clone(),
            plan: state.plan.clone(),
            queued: state.queued.clone(),
        }
    }

    /// The snapshot and a receiver for later events, with nothing lost or repeated.
    pub fn subscribe(&self) -> (TaskSnapshot, broadcast::Receiver<TaskEvent>) {
        let state = self.lock();
        let snapshot = TaskSnapshot {
            task: state.summary.clone(),
            events: state.log.clone(),
            plan: state.plan.clone(),
            queued: state.queued.clone(),
        };
        let receiver = self.events.subscribe();
        drop(state);
        (snapshot, receiver)
    }
}

/// Applies an event to the summary, plan and log the way the screens expect.
fn apply(state: &mut TaskState, event: &TaskEvent) {
    let summary = &mut state.summary;
    match event {
        TaskEvent::TurnStarted { turn } => summary.turns = *turn,
        TaskEvent::TurnFinished { cost_usd } => summary.cost_usd = *cost_usd,
        TaskEvent::Resumed => summary.status = Status::Running,
        TaskEvent::UserMessage { steered, .. } => {
            if !*steered {
                state.plan.clear(); // A new instruction starts a new plan.
            }
        }
        TaskEvent::Finished { status, .. } => summary.status = *status,
        _ => {}
    }
    if let TaskEvent::Plan { steps } = event {
        state.plan = steps.clone();
    }
    push_to_log(&mut state.log, event);
}

/// Adds `event` to a log: streamed pieces join the text before them, and a plan keeps one
/// entry per run, where it first appeared.
fn push_to_log(log: &mut Vec<TaskEvent>, event: &TaskEvent) {
    match (log.last_mut(), event) {
        (Some(TaskEvent::Text { text }), TaskEvent::Text { text: more })
        | (Some(TaskEvent::Thinking { text }), TaskEvent::Thinking { text: more }) => {
            text.push_str(more)
        }
        _ if matches!(event, TaskEvent::Plan { .. }) => {
            let run_start = log
                .iter()
                .rposition(|e| matches!(e, TaskEvent::UserMessage { steered: false, .. }))
                .map_or(0, |at| at + 1);
            match log[run_start..].iter().position(|e| matches!(e, TaskEvent::Plan { .. })) {
                Some(at) => log[run_start + at] = event.clone(),
                None => log.push(event.clone()),
            }
        }
        _ => log.push(event.clone()),
    }
}

/// Adds `event` to the events still to be written, joining streamed text.
fn merge_into(unsaved: &mut Vec<TaskEvent>, event: &TaskEvent) {
    match (unsaved.last_mut(), event) {
        (Some(TaskEvent::Text { text }), TaskEvent::Text { text: more })
        | (Some(TaskEvent::Thinking { text }), TaskEvent::Thinking { text: more }) => {
            text.push_str(more)
        }
        _ => unsaved.push(event.clone()),
    }
}

/// Writes JSON through a temporary file so a crash never leaves half a file.
pub(crate) fn write_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)
}

pub(crate) fn transcript_path(dir: &Path) -> Option<String> {
    let path = dir.join(Transcript::FILE);
    path.exists().then(|| path.display().to_string())
}

/// Default title of a run: the first line of what was asked.
pub(crate) fn default_title(prompt: &str) -> String {
    let line = prompt.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
    let title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 { format!("{title}…") } else { title }
}

/// A stored run, as it loads.
pub(crate) struct Loaded {
    pub snapshot: TaskSnapshot,
    pub job: JobState,
    pub dir: PathBuf,
}

/// Loads the stored runs, oldest first: jobs from `job.json` and `events.jsonl`, and the
/// conversations of earlier versions from `task.json` (read only).
pub(crate) fn load_saved(workspaces: &Path) -> Vec<Loaded> {
    let Ok(dirs) = fs::read_dir(workspaces) else {
        return Vec::new();
    };
    let mut loaded: Vec<Loaded> = dirs.flatten().filter_map(|dir| load_one(&dir.path())).collect();
    loaded.sort_by(|a, b| a.snapshot.task.created_at.cmp(&b.snapshot.task.created_at));
    let skip = loaded.len().saturating_sub(MAX_LOADED);
    loaded.drain(..skip);
    loaded
}

pub(crate) fn load_one(dir: &Path) -> Option<Loaded> {
    if let Ok(text) = fs::read_to_string(dir.join(JOB_FILE)) {
        let file = match serde_json::from_str::<JobFile>(&text) {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(%error, dir = %dir.display(), "skipping an unreadable job");
                return None;
            }
        };
        let mut log = Vec::new();
        if let Ok(text) = fs::read_to_string(dir.join(EVENTS_FILE)) {
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                if let Ok(event) = serde_json::from_str::<TaskEvent>(line) {
                    push_to_log(&mut log, &event);
                }
            }
        }
        let snapshot =
            TaskSnapshot { task: file.task, events: log, plan: file.plan, queued: file.queued };
        return Some(Loaded { snapshot, job: file.job, dir: dir.to_path_buf() });
    }
    let text = fs::read_to_string(dir.join(LEGACY_FILE)).ok()?;
    match serde_json::from_str::<TaskSnapshot>(&text) {
        Ok(mut snapshot) => {
            snapshot.task.kind = TaskKind::Conversation;
            if snapshot.task.title.trim().is_empty() {
                snapshot.task.title = default_title(&snapshot.task.prompt);
            }
            // An old conversation that was running when the old version stopped: shown as
            // interrupted, never resumed, nothing written.
            if snapshot.task.status.is_active() {
                snapshot.task.status = Status::Interrupted;
            }
            Some(Loaded { snapshot, job: JobState::default(), dir: dir.to_path_buf() })
        }
        Err(error) => {
            tracing::warn!(%error, dir = %dir.display(), "skipping an unreadable conversation");
            None
        }
    }
}

/// Removes the `\\?\` prefix `canonicalize` adds on Windows.
pub(crate) fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}

/// Gives the next id for a message waiting for a job.
pub(crate) fn next_message_id(entry: &TaskEntry) -> u64 {
    entry.next_message.fetch_add(1, Ordering::Relaxed) + 1
}
