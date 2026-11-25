//! Runs agent tasks in the background for the web UI.
//!
//! Each task keeps a log of its events so a page opened late (or
//! reloaded) can replay everything before following live updates.
//! Approvals and questions wait on a channel until the user answers in the
//! browser or the task is stopped.
//!
//! Every task's summary and log are saved as `task.json` in its directory,
//! so the list survives a restart. Tasks that were running when the server
//! went away come back as interrupted and can be resumed from their
//! transcript.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use kairos_core::{
    Config, DataDirs,
    agent::{
        self, AgentEvent, ApprovalRequest, Decision, HelperEvent, HelperRef, HelperStatus, Host,
        Outcome, Resume, RuleScope, RunMode, Settings, Task, Transcript, UserMessage, title,
    },
    config::{Effort, ShellApproval},
    notify::Kind as NoticeKind,
    rules::{RuleOffer, RuleSpec, RuleStore},
    task_lock::TaskLock,
    toolbox::Toolbox,
    usage::Ledger,
};
use kairos_desktop::Desktop;
use kairos_llm::{Block, Client};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};

use crate::{
    activity::Activity,
    attachments::{self, ATTACHMENTS_DIR, Attached, AttachmentInfo, Staging, Upload, UploadError},
    changes::{self, ChangedFile},
    projects::{Project, ProjectBody, ProjectError, ProjectStore},
    rules_api::{Remember, RuleOfferView, RuleScopeView, RuleView},
    search::{self, Field, Hit},
};

/// Builds a Claude client for a new task, or explains why it cannot.
pub type ClientFactory = Arc<dyn Fn() -> Result<Client, String> + Send + Sync>;

const EVENT_BUFFER: usize = 4096;
const MAX_PROMPT_CHARS: usize = 50_000;
/// How many saved tasks are loaded at startup, newest first.
const MAX_LOADED: usize = 200;
const SNAPSHOT_FILE: &str = "task.json";
/// Messages that may wait in a running task's queue.
const MAX_QUEUED: usize = 10;
const MAX_TITLE_CHARS: usize = 100;
/// Search stops after this many tasks or this long, whichever comes first.
const SEARCH_MAX_TASKS: usize = 300;
const SEARCH_MAX_TIME: Duration = Duration::from_millis(1500);
const SEARCH_MAX_HITS: usize = 30;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    WaitingApproval,
    WaitingAnswer,
    Completed,
    /// Reported part of the work done, or said "done" with work still pending.
    Partial,
    /// Reported that it could not go on.
    Blocked,
    /// Ended in a way that does not show the work was done; the owner has to look.
    NeedsConfirmation,
    Refused,
    BudgetExceeded,
    TurnLimit,
    Failed,
    Stopped,
    /// The server went away while the task was running.
    Interrupted,
}

impl Status {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::WaitingApproval | Self::WaitingAnswer)
    }

    /// Ended before finishing the work, so it can be continued.
    pub fn is_resumable(self) -> bool {
        matches!(
            self,
            Self::Interrupted
                | Self::Stopped
                | Self::TurnLimit
                | Self::BudgetExceeded
                | Self::Failed
        )
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskEvent {
    TurnStarted {
        turn: u32,
    },
    BlockStarted {
        kind: String,
    },
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    Retrying {
        attempt: u32,
    },
    ToolStarted {
        name: String,
        summary: String,
    },
    ToolFinished {
        ok: bool,
        output: String,
    },
    TurnFinished {
        cost_usd: f64,
    },
    ServerTool {
        name: String,
    },
    Waiting {
        reason: String,
    },
    ApprovalRequested {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        action: String,
        reasons: Vec<String>,
        /// What the user may remember with the answer, if anything.
        #[serde(default)]
        offer: Option<RuleOfferView>,
        /// The helper that asks, when it is not the conversation's own run.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        helper: Option<HelperLabel>,
    },
    ApprovalResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        approved: bool,
        /// What the user chose to remember with an approval.
        #[serde(default)]
        remember: Option<Remember>,
        /// The paired device that decided, when it was not the PC.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        via: Option<String>,
    },
    /// An action that needs approval went ahead because a rule covers it.
    AutoApproved {
        action: String,
        rule: RuleView,
        scope: RuleScopeView,
    },
    QuestionAsked {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        question: String,
    },
    QuestionAnswered {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        answer: Option<String>,
        /// The paired device that answered, when it was not the PC.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        via: Option<String>,
    },
    /// The task was continued after it had ended.
    Resumed,
    /// The user sent a new message to a task that had ended.
    UserMessage {
        text: String,
        #[serde(default)]
        attachments: Vec<AttachmentInfo>,
        /// Sent while the task was running and delivered at a safe point.
        #[serde(default)]
        steered: bool,
    },
    /// Live only: the messages waiting to be delivered to the running task.
    Queue {
        messages: Vec<QueuedMessage>,
    },
    /// Live only: the task's summary changed (title, star, project, prompt).
    Summary {
        task: TaskSummary,
    },
    /// Live only: the last turn is being run again; this is the log that remains.
    Rewound {
        events: Vec<TaskEvent>,
    },
    /// Claude added a follow-up to the backlog (`backlog_add`).
    BacklogAdded {
        id: String,
        title: String,
    },
    /// A file that grants power changed during the run without Kairos or the user writing it.
    /// Kairos does not trust it until the user decides.
    Tamper {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        /// `rules`, `schedules`, `watchers`, `config`, `skills` or `memory`.
        kind: String,
        files: Vec<String>,
        /// The earlier copy is kept, so the change can be undone.
        can_restore: bool,
    },
    /// The user decided about a [`TaskEvent::Tamper`]: `kept` or `restored`.
    TamperResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        outcome: String,
    },
    /// Files the run created or changed in the working folder.
    FilesChanged {
        files: Vec<ChangedFile>,
    },
    /// A screenshot Claude took; `file` is its name in the task's screens folder.
    Screenshot {
        file: String,
    },
    /// Older screenshots were deleted to stay within the per-task cap.
    ScreensDropped {
        #[cfg_attr(test, ts(type = "number"))]
        count: usize,
    },
    /// Claude replaced its plan checklist.
    Plan {
        steps: Vec<PlanStep>,
    },
    /// Claude sent the user a note with the `notify` tool (cleaned, length-capped text).
    Notice {
        title: String,
        body: String,
    },
    /// A helper was created by `delegate`. Helper numbers count from 1 within one call, which is
    /// the `delegate` tool call that is open when these events arrive.
    HelperStarted {
        #[cfg_attr(test, ts(type = "number"))]
        helper: u32,
        title: String,
        brief: String,
    },
    /// The helper got a free slot and is working.
    HelperRunning {
        #[cfg_attr(test, ts(type = "number"))]
        helper: u32,
    },
    HelperStep {
        #[cfg_attr(test, ts(type = "number"))]
        helper: u32,
        name: String,
        summary: String,
    },
    HelperStepFinished {
        #[cfg_attr(test, ts(type = "number"))]
        helper: u32,
        ok: bool,
        output: String,
    },
    /// A helper turn finished: its own cost so far.
    HelperCost {
        #[cfg_attr(test, ts(type = "number"))]
        helper: u32,
        cost_usd: f64,
        turns: u32,
        /// What the whole conversation has cost, helpers included.
        total_usd: f64,
    },
    HelperFinished {
        #[cfg_attr(test, ts(type = "number"))]
        helper: u32,
        status: HelperEnd,
        report: String,
        cost_usd: f64,
        turns: u32,
    },
    Finished {
        status: Status,
        message: String,
        answer: Option<String>,
        transcript: Option<String>,
        /// What the run reported about its work, with what the checks found.
        #[serde(default)]
        report: Option<ReportView>,
        /// Why the run needs confirmation (`no_report`, `mismatch`, `question`,
        /// `context_window`, `early_stop`, `empty`).
        #[serde(default)]
        reason: Option<String>,
    },
}

/// How a run said its work went.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportState {
    Done,
    Partial,
    Blocked,
}

/// Where a check found the report wrong or unsupported.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MismatchView {
    /// `missing_file`, `untouched_file`, `unlisted_change`, `pending_with_done`,
    /// `unverified_with_done` or `no_evidence`.
    pub kind: String,
    pub detail: String,
}

/// The `report` of a run: its own account of the work, shown as written.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportView {
    pub status: ReportState,
    pub did: String,
    pub evidence: Vec<String>,
    pub not_verified: Vec<String>,
    pub pending: Vec<String>,
    pub files: Vec<String>,
    pub mismatches: Vec<MismatchView>,
}

impl From<&agent::WorkReport> for ReportView {
    fn from(report: &agent::WorkReport) -> Self {
        Self {
            status: match report.status {
                agent::ReportStatus::Done => ReportState::Done,
                agent::ReportStatus::Partial => ReportState::Partial,
                agent::ReportStatus::Blocked => ReportState::Blocked,
            },
            did: report.did.clone(),
            evidence: report.evidence.clone(),
            not_verified: report.not_verified.clone(),
            pending: report.pending.clone(),
            files: report.files.clone(),
            mismatches: report
                .mismatches
                .iter()
                .map(|m| MismatchView {
                    kind: match m.kind {
                        agent::MismatchKind::MissingFile => "missing_file",
                        agent::MismatchKind::UntouchedFile => "untouched_file",
                        agent::MismatchKind::UnlistedChange => "unlisted_change",
                        agent::MismatchKind::PendingWithDone => "pending_with_done",
                        agent::MismatchKind::UnverifiedWithDone => "unverified_with_done",
                        agent::MismatchKind::NoEvidence => "no_evidence",
                    }
                    .to_owned(),
                    detail: m.detail.clone(),
                })
                .collect(),
        }
    }
}

/// A helper as shown next to an approval request.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperLabel {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u32,
    pub title: String,
}

/// How a helper ended.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperEnd {
    Completed,
    Failed,
    Stopped,
    BudgetExceeded,
    TurnLimit,
    Refused,
}

impl From<HelperStatus> for HelperEnd {
    fn from(status: HelperStatus) -> Self {
        match status {
            HelperStatus::Completed => Self::Completed,
            HelperStatus::Failed => Self::Failed,
            HelperStatus::Stopped => Self::Stopped,
            HelperStatus::BudgetExceeded => Self::BudgetExceeded,
            HelperStatus::TurnLimit => Self::TurnLimit,
            HelperStatus::Refused => Self::Refused,
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
}

/// One line of the plan checklist Claude keeps.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: PlanStatus,
}

impl From<&agent::PlanStep> for PlanStep {
    fn from(step: &agent::PlanStep) -> Self {
        Self {
            text: step.text.clone(),
            status: match step.status {
                agent::PlanStatus::Pending => PlanStatus::Pending,
                agent::PlanStatus::InProgress => PlanStatus::InProgress,
                agent::PlanStatus::Done => PlanStatus::Done,
                agent::PlanStatus::Skipped => PlanStatus::Skipped,
            },
        }
    }
}

/// A message sent to a running task that the agent has not taken yet.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedMessage {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
}

/// Who started a conversation.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOrigin {
    /// The user, in the app.
    #[default]
    User,
    /// A schedule.
    Scheduled,
    /// The heartbeat, on its own (`act` mode).
    SelfStarted,
    /// A watcher's check.
    Watcher,
}

impl TaskOrigin {
    fn mode(self) -> RunMode {
        match self {
            Self::User | Self::Scheduled => RunMode::Normal,
            Self::SelfStarted => RunMode::SelfStarted,
            Self::Watcher => RunMode::ReadOnly,
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: String,
    /// What the user wrote first.
    pub prompt: String,
    /// Shown in lists and the header: the first line of the prompt until a
    /// better one is generated or the user renames the conversation.
    #[serde(default)]
    pub title: String,
    /// The user chose the title, so it is never replaced automatically.
    #[serde(default)]
    pub title_manual: bool,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub project_id: Option<String>,
    pub workdir: String,
    pub status: Status,
    pub created_at: String,
    pub turns: u32,
    pub cost_usd: f64,
    pub ask_every_command: bool,
    /// Files attached to the first prompt.
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
    /// Choices made for this conversation only.
    #[serde(default)]
    pub options: TaskOptions,
    #[serde(default)]
    pub origin: TaskOrigin,
    /// The schedule or watcher that started it.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub origin_ref: Option<String>,
    /// A watcher's check that found nothing: kept out of the conversation list.
    #[serde(default)]
    pub quiet: bool,
}

/// Model, effort and tools chosen for one conversation. Absent fields follow
/// the settings. Used by the next run; a run in progress keeps what it began with.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskOptions {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub model: Option<String>,
    /// `low`, `medium`, `high`, `xhigh` or `max`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub effort: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub web: Option<bool>,
    /// Screen control.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub desktop: Option<bool>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub memory: Option<bool>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub skills: Option<bool>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub task: TaskSummary,
    pub events: Vec<TaskEvent>,
    /// Claude's latest plan checklist for the current run; empty when it made none.
    #[serde(default)]
    pub plan: Vec<PlanStep>,
    /// Messages sent to the task that it has not taken yet.
    #[serde(default)]
    pub queued: Vec<QueuedMessage>,
}

enum PendingKind {
    Approval { sender: oneshot::Sender<Decision>, offer: Option<RuleOffer> },
    Question(oneshot::Sender<Option<String>>),
}

struct Pending {
    id: u64,
    kind: PendingKind,
}

struct TaskState {
    summary: TaskSummary,
    log: Vec<TaskEvent>,
    plan: Vec<PlanStep>,
    queued: Vec<QueuedMessage>,
    /// Approvals and questions waiting for an answer. Helpers can ask at the same time.
    pending: Vec<Pending>,
    abort: Option<tokio::task::AbortHandle>,
    /// Held while the task runs; released as soon as it ends or is aborted.
    run_lock: Option<TaskLock>,
    /// Counts runs and stops, so a run that was stopped cannot report late
    /// into a later run of the same task.
    run: u64,
    /// Kinds of action the user allowed for the rest of the conversation.
    /// Kept in memory only: a restart asks again.
    session_rules: Vec<RuleSpec>,
    /// Which paired device answered a pending request, by request id, until the run reports it.
    answered_via: std::collections::HashMap<u64, String>,
}

struct TaskEntry {
    state: Mutex<TaskState>,
    events: broadcast::Sender<TaskEvent>,
    next_request: AtomicU64,
    next_message: AtomicU64,
    /// The task's directory under `workspaces`.
    dir: PathBuf,
    /// Keeps saves in order.
    save_lock: Mutex<()>,
    /// Told about status changes and things the user should hear about.
    activity: Arc<Activity>,
}

impl TaskEntry {
    fn new(snapshot: TaskSnapshot, dir: PathBuf, activity: Arc<Activity>) -> Arc<Self> {
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let last_message = snapshot.queued.iter().map(|m| m.id).max().unwrap_or(0);
        Arc::new(Self {
            state: Mutex::new(TaskState {
                summary: snapshot.task,
                log: snapshot.events,
                plan: snapshot.plan,
                queued: snapshot.queued,
                pending: Vec::new(),
                abort: None,
                run_lock: None,
                run: 0,
                session_rules: Vec::new(),
                answered_via: std::collections::HashMap::new(),
            }),
            events,
            next_request: AtomicU64::new(0),
            next_message: AtomicU64::new(last_message),
            dir,
            save_lock: Mutex::new(()),
            activity,
        })
    }

    /// Tells the activity tracker the task's current status.
    fn report_status(&self) {
        let (id, status) = {
            let state = self.lock();
            (state.summary.id.clone(), state.summary.status)
        };
        self.activity.set_status(&id, status);
    }

    /// Writes `task.json`; a failure is logged and otherwise ignored.
    fn save(&self) {
        let _order = self.save_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let snapshot = self.snapshot();
        if let Err(error) = write_atomic(&self.dir.join(SNAPSHOT_FILE), &snapshot) {
            tracing::warn!(%error, dir = %self.dir.display(), "cannot save task");
        }
    }

    fn lock(&self) -> MutexGuard<'_, TaskState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records an event, updates the summary and notifies subscribers.
    fn push(&self, event: TaskEvent) {
        let mut state = self.lock();
        // What the task waits for once an answer arrives: another helper may still be asking.
        let after_answer = match state.pending.last().map(|p| &p.kind) {
            Some(PendingKind::Approval { .. }) => Status::WaitingApproval,
            Some(PendingKind::Question(_)) => Status::WaitingAnswer,
            None => Status::Running,
        };
        let summary = &mut state.summary;
        if !summary.status.is_active() {
            return; // Nothing is reported after a task has ended.
        }
        match &event {
            TaskEvent::TurnStarted { turn } => summary.turns = *turn,
            TaskEvent::TurnFinished { cost_usd } => summary.cost_usd = *cost_usd,
            TaskEvent::ApprovalRequested { .. } => summary.status = Status::WaitingApproval,
            TaskEvent::QuestionAsked { .. } => summary.status = Status::WaitingAnswer,
            // Another helper may still be waiting for an answer.
            TaskEvent::ApprovalResolved { .. } | TaskEvent::QuestionAnswered { .. } => {
                summary.status = after_answer
            }
            TaskEvent::Resumed => summary.status = Status::Running,
            TaskEvent::HelperCost { total_usd, .. } => summary.cost_usd = *total_usd,
            TaskEvent::UserMessage { steered, .. } => {
                summary.status = Status::Running;
                if !*steered {
                    state.plan.clear(); // A new instruction starts a new plan.
                }
            }
            TaskEvent::Finished { status, .. } => summary.status = *status,
            // A check that has something to say stops being quiet.
            TaskEvent::Notice { .. } | TaskEvent::BacklogAdded { .. } => summary.quiet = false,
            _ => {}
        }
        if let TaskEvent::Plan { steps } = &event {
            state.plan = steps.clone();
        }

        // Merge streaming deltas so the stored log stays compact.
        match (state.log.last_mut(), &event) {
            (Some(TaskEvent::Text { text }), TaskEvent::Text { text: more })
            | (Some(TaskEvent::Thinking { text }), TaskEvent::Thinking { text: more }) => {
                text.push_str(more)
            }
            // A plan is updated many times per run; the log keeps one entry, where it first appeared.
            _ if matches!(event, TaskEvent::Plan { .. }) => {
                let run_start = state
                    .log
                    .iter()
                    .rposition(|e| matches!(e, TaskEvent::UserMessage { steered: false, .. }))
                    .map_or(0, |at| at + 1);
                match state.log[run_start..]
                    .iter()
                    .position(|e| matches!(e, TaskEvent::Plan { .. }))
                {
                    Some(at) => state.log[run_start + at] = event.clone(),
                    None => state.log.push(event.clone()),
                }
            }
            _ => state.log.push(event.clone()),
        }
        // Streaming pieces are saved with the next milestone.
        let milestone = !matches!(
            event,
            TaskEvent::Text { .. }
                | TaskEvent::Thinking { .. }
                | TaskEvent::BlockStarted { .. }
                | TaskEvent::Retrying { .. }
        );
        let report = milestone.then(|| {
            (
                state.summary.id.clone(),
                state.summary.title.clone(),
                state.summary.status,
                state.summary.quiet,
            )
        });
        drop(state);
        if let Some((id, title, status, quiet)) = report {
            self.activity.set_status(&id, status);
            // A quiet check stays quiet, except that it must still ask for what it needs.
            let needs_user = matches!(
                event,
                TaskEvent::ApprovalRequested { .. }
                    | TaskEvent::QuestionAsked { .. }
                    | TaskEvent::Tamper { .. }
            );
            if !quiet || needs_user {
                announce_event(&self.activity, &id, &title, &event);
            }
        }
        let _ = self.events.send(event);
        if milestone {
            self.save();
        }
    }

    /// Adds an event to the log of a task that may already have ended (the
    /// user's decision about a change can come long after the run).
    fn push_late(&self, event: TaskEvent) {
        self.lock().log.push(event.clone());
        let _ = self.events.send(event);
        self.save();
    }

    /// Sends an event that is not part of the saved log, and saves the task.
    fn live(&self, event: TaskEvent) {
        let _ = self.events.send(event);
        self.save();
    }

    /// Cuts the log back to its first `keep` events and tells watchers what remains.
    fn rewind(&self, keep: usize) {
        let events = {
            let mut state = self.lock();
            state.log.truncate(keep);
            state.plan.clear();
            state.log.clone()
        };
        self.live(TaskEvent::Rewound { events });
    }

    /// Tells watchers the summary changed (rename, star, project) and saves it.
    fn announce(&self) {
        let task = self.lock().summary.clone();
        self.live(TaskEvent::Summary { task });
    }

    fn snapshot(&self) -> TaskSnapshot {
        let state = self.lock();
        TaskSnapshot {
            task: state.summary.clone(),
            events: state.log.clone(),
            plan: state.plan.clone(),
            queued: state.queued.clone(),
        }
    }
}

struct WebHost {
    entry: Arc<TaskEntry>,
}

impl WebHost {
    async fn decide_as(&self, request: &ApprovalRequest, helper: Option<HelperLabel>) -> Decision {
        let id = self.entry.next_request.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, receiver) = oneshot::channel();
        self.entry.lock().pending.push(Pending {
            id,
            kind: PendingKind::Approval { sender, offer: request.offer.clone() },
        });
        self.entry.push(TaskEvent::ApprovalRequested {
            id,
            action: request.action.clone(),
            reasons: request.reasons.clone(),
            offer: request.offer.as_ref().map(RuleOfferView::from),
            helper,
        });
        let decision = receiver.await.unwrap_or(Decision::Deny);
        let remember = match decision {
            Decision::AllowForTask => Some(Remember::Task),
            Decision::AllowAlways => Some(Remember::Always),
            Decision::Deny | Decision::Allow => None,
        };
        let via = self.entry.lock().answered_via.remove(&id);
        self.entry.push(TaskEvent::ApprovalResolved {
            id,
            approved: decision != Decision::Deny,
            remember,
            via,
        });
        decision
    }

    /// What Claude receives for a queued message: its text, then its attachments.
    fn content_of(&self, message: &QueuedMessage) -> Vec<Block> {
        let files = attachments::describe(&self.entry.dir, &message.attachments);
        let mut content = vec![Block::text(&message.text)];
        content.extend(attachments::claude_content(&absolute(&files)));
        content
    }
}

impl Host for WebHost {
    fn event(&self, event: AgentEvent<'_>) {
        let event = match event {
            AgentEvent::TurnStarted { turn } => TaskEvent::TurnStarted { turn },
            AgentEvent::BlockStarted { kind } => TaskEvent::BlockStarted { kind: kind.to_owned() },
            AgentEvent::Text(text) => TaskEvent::Text { text: text.to_owned() },
            AgentEvent::Thinking(text) => TaskEvent::Thinking { text: text.to_owned() },
            AgentEvent::Retrying { attempt } => TaskEvent::Retrying { attempt },
            AgentEvent::ToolStarted { name, summary } => {
                TaskEvent::ToolStarted { name: name.to_owned(), summary: summary.to_owned() }
            }
            AgentEvent::ToolFinished { ok, output } => {
                TaskEvent::ToolFinished { ok, output: output.to_owned() }
            }
            AgentEvent::TurnFinished { cost_usd, .. } => TaskEvent::TurnFinished { cost_usd },
            AgentEvent::ServerTool { name } => TaskEvent::ServerTool { name: name.to_owned() },
            AgentEvent::Waiting { reason } => TaskEvent::Waiting { reason: reason.to_owned() },
            AgentEvent::Screenshot { file, dropped, .. } => {
                self.entry.push(TaskEvent::Screenshot { file: file.to_owned() });
                if dropped > 0 {
                    self.entry.push(TaskEvent::ScreensDropped { count: dropped });
                }
                return;
            }
            AgentEvent::Plan { steps } => {
                TaskEvent::Plan { steps: steps.iter().map(PlanStep::from).collect() }
            }
            AgentEvent::Notice { title, body } => {
                TaskEvent::Notice { title: title.to_owned(), body: body.to_owned() }
            }
            AgentEvent::BacklogAdded { id, title } => {
                TaskEvent::BacklogAdded { id: id.to_owned(), title: title.to_owned() }
            }
            AgentEvent::Tamper { id, kind, files, can_restore } => {
                TaskEvent::Tamper { id, kind: kind.to_owned(), files: files.to_vec(), can_restore }
            }
            AgentEvent::Helper { id, event } => helper_event(id, event),
            AgentEvent::AutoApproved { action, rule, scope } => TaskEvent::AutoApproved {
                action: action.to_owned(),
                rule: rule.into(),
                scope: match scope {
                    RuleScope::Task => RuleScopeView::Task,
                    RuleScope::Saved => RuleScopeView::Saved,
                },
            },
        };
        self.entry.push(event);
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.decide(request).await != Decision::Deny
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        self.decide_as(request, None).await
    }

    async fn decide_for_helper(&self, helper: &HelperRef, request: &ApprovalRequest) -> Decision {
        let label = HelperLabel { id: helper.id, title: helper.title.clone() };
        self.decide_as(request, Some(label)).await
    }

    fn task_rules(&self) -> Vec<RuleSpec> {
        self.entry.lock().session_rules.clone()
    }

    fn remember_for_task(&self, rule: &RuleSpec) {
        let mut state = self.entry.lock();
        if !state.session_rules.contains(rule) {
            state.session_rules.push(rule.clone());
        }
    }

    fn take_user_messages(&self) -> Vec<UserMessage> {
        let taken = std::mem::take(&mut self.entry.lock().queued);
        if taken.is_empty() {
            return Vec::new();
        }
        // The queue empties first, then each message appears in the log at the
        // moment the agent takes it.
        self.entry.live(TaskEvent::Queue { messages: Vec::new() });
        taken
            .iter()
            .map(|message| {
                self.entry.push(TaskEvent::UserMessage {
                    text: message.text.clone(),
                    attachments: message.attachments.clone(),
                    steered: true,
                });
                UserMessage { content: self.content_of(message) }
            })
            .collect()
    }

    fn screen_use(&self, active: bool) {
        self.entry.activity.screen_use(active);
    }

    async fn ask(&self, question: &str) -> Option<String> {
        let id = self.entry.next_request.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, receiver) = oneshot::channel();
        self.entry.lock().pending.push(Pending { id, kind: PendingKind::Question(sender) });
        self.entry.push(TaskEvent::QuestionAsked { id, question: question.to_owned() });
        let answer = receiver.await.unwrap_or(None);
        let via = self.entry.lock().answered_via.remove(&id);
        self.entry.push(TaskEvent::QuestionAnswered { id, answer: answer.clone(), via });
        answer
    }
}

fn helper_event(id: u32, event: HelperEvent<'_>) -> TaskEvent {
    match event {
        HelperEvent::Started { title, brief } => TaskEvent::HelperStarted {
            helper: id,
            title: title.to_owned(),
            brief: brief.to_owned(),
        },
        HelperEvent::Running => TaskEvent::HelperRunning { helper: id },
        HelperEvent::StepStarted { name, summary } => {
            TaskEvent::HelperStep { helper: id, name: name.to_owned(), summary: summary.to_owned() }
        }
        HelperEvent::StepFinished { ok, output } => {
            TaskEvent::HelperStepFinished { helper: id, ok, output: output.to_owned() }
        }
        HelperEvent::Cost { cost_usd, turns, run_usd } => {
            TaskEvent::HelperCost { helper: id, cost_usd, turns, total_usd: run_usd }
        }
        HelperEvent::Finished { status, report, cost_usd, turns } => TaskEvent::HelperFinished {
            helper: id,
            status: status.into(),
            report: report.to_owned(),
            cost_usd,
            turns,
        },
    }
}

/// Tells the activity tracker about an event the user may want to hear about.
fn announce_event(activity: &Activity, id: &str, title: &str, event: &TaskEvent) {
    match event {
        TaskEvent::ApprovalRequested { action, helper, .. } => {
            let text = match helper {
                Some(helper) => format!("[도우미 {}: {}] {action}", helper.id, helper.title),
                None => action.clone(),
            };
            activity.emit(id, title, NoticeKind::Approval, &text);
        }
        TaskEvent::QuestionAsked { question, .. } => {
            activity.emit(id, title, NoticeKind::Question, question);
        }
        TaskEvent::Tamper { kind, .. } => {
            let text = format!(
                "명령이 Kairos의 보호된 파일({})을 바꿨습니다. 확인하기 전까지 그 파일은 신뢰하지 않습니다.",
                crate::security_api::kind_label(kind)
            );
            activity.emit(id, title, NoticeKind::Security, &text);
        }
        TaskEvent::Notice { title: note, body } => {
            let text = if body.is_empty() { note.clone() } else { format!("{note}: {body}") };
            activity.emit(id, title, NoticeKind::Notice, &text);
        }
        TaskEvent::Finished { status, message, answer, .. } => match status {
            Status::Completed => {
                let text = answer.as_deref().filter(|a| !a.trim().is_empty()).unwrap_or(message);
                activity.emit(id, title, NoticeKind::Finished, text);
            }
            Status::Partial => {
                let text = answer.as_deref().filter(|a| !a.trim().is_empty()).unwrap_or(message);
                activity.emit(
                    id,
                    title,
                    NoticeKind::Finished,
                    &format!("일부만 마쳤습니다. {text}"),
                );
            }
            Status::NeedsConfirmation => activity.emit(id, title, NoticeKind::Question, message),
            Status::Failed
            | Status::Blocked
            | Status::Refused
            | Status::BudgetExceeded
            | Status::TurnLimit => activity.emit(id, title, NoticeKind::Failed, message),
            // The user stopped it, or the app is closing.
            Status::Stopped | Status::Interrupted => {}
            Status::Running | Status::WaitingApproval | Status::WaitingAnswer => {}
        },
        _ => {}
    }
}

/// Changes to a task's name, star and project. Absent fields stay as they are.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TaskPatch {
    /// An empty title goes back to the default.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub title: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub starred: Option<bool>,
    /// A project id; an empty string removes the task from its project.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub project_id: Option<String>,
    /// Replaces the conversation's options (used from its next run on).
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub options: Option<TaskOptions>,
}

/// What went wrong with a request about a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    NotFound,
    BadRequest(String),
    /// The request is understood but not allowed.
    Forbidden(String),
    Conflict(String),
    Unavailable(String),
}

pub struct NewTask {
    pub prompt: String,
    pub workdir: Option<PathBuf>,
    pub ask_every_command: bool,
    /// Ids from `upload`, for files to attach.
    pub uploads: Vec<String>,
    /// The project the conversation belongs to.
    pub project_id: Option<String>,
    pub options: TaskOptions,
    pub origin: TaskOrigin,
    pub origin_ref: Option<String>,
    /// A title that is not replaced by a generated one.
    pub title: Option<String>,
    /// Starts out of the conversation list (watcher checks).
    pub quiet: bool,
}

impl NewTask {
    /// A conversation the user starts with just a prompt.
    pub fn user(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            workdir: None,
            ask_every_command: false,
            uploads: Vec::new(),
            project_id: None,
            options: TaskOptions::default(),
            origin: TaskOrigin::User,
            origin_ref: None,
            title: None,
            quiet: false,
        }
    }
}

/// Why a task is started again.
enum Run {
    /// Go on from where it stopped (or send what waited in the queue).
    Resume,
    Message {
        text: String,
        uploads: Vec<String>,
    },
    /// Cut the last user turn off and run it again, possibly with new text.
    Rewind {
        edited: Option<String>,
    },
}

/// Why a message could not be queued.
enum Retry {
    /// The task ended meanwhile, so the message should start a new run.
    Ended,
    Failed(TaskError),
}

/// The config file and what is in effect: `saved` is the file's content,
/// `running` what this process uses (settings that need a restart differ
/// until then).
#[derive(Debug, Clone)]
pub struct ConfigState {
    pub path: PathBuf,
    pub saved: Config,
    pub running: Config,
}

pub struct TaskManager {
    /// Applied to runs that start later; a run keeps the settings it began with.
    settings: RwLock<Arc<Settings>>,
    toolbox: RwLock<Arc<Toolbox>>,
    /// Screen control, when this PC supports it (whether or not it is on).
    desktop_capable: Option<Arc<dyn Desktop>>,
    /// The WSL distro, when there is one (whether or not the setting is on).
    wsl_capable: Option<kairos_tools::wsl::Wsl>,
    dirs: DataDirs,
    default_workdir: PathBuf,
    client: ClientFactory,
    max_running: AtomicUsize,
    config: Mutex<Option<ConfigState>>,
    rules: RuleStore,
    staging: Staging,
    projects: ProjectStore,
    tasks: Mutex<Vec<Arc<TaskEntry>>>,
    /// Lets a finished run start the follow-up for messages left in its queue.
    me: OnceLock<Weak<TaskManager>>,
    activity: Arc<Activity>,
    pub(crate) proactive: crate::proactive::Proactive,
}

impl TaskManager {
    pub fn new(
        settings: Settings,
        toolbox: Toolbox,
        dirs: DataDirs,
        default_workdir: PathBuf,
        client: ClientFactory,
        max_running: usize,
    ) -> Self {
        let activity = Arc::new(Activity::new());
        // Record what the protected files hold now, so a later change can be told from the user's own.
        kairos_core::security::register(&dirs, None);
        let tasks = load_saved(&dirs.workspaces, &activity);
        let staging = Staging::new(dirs.root.join("uploads"));
        staging.sweep();
        let projects = ProjectStore::load(&dirs.root);
        let desktop_capable = toolbox.desktop.clone().or_else(|| {
            Some(kairos_desktop::current())
                .filter(|d| d.support() == kairos_desktop::Support::Ready)
        });
        Self {
            settings: RwLock::new(Arc::new(settings)),
            wsl_capable: toolbox.wsl.clone(),
            toolbox: RwLock::new(Arc::new(toolbox)),
            desktop_capable,
            rules: RuleStore::new(&dirs.root),
            dirs,
            default_workdir,
            client,
            max_running: AtomicUsize::new(max_running),
            config: Mutex::new(None),
            staging,
            projects,
            tasks: Mutex::new(tasks),
            me: OnceLock::new(),
            activity,
            proactive: crate::proactive::Proactive::default(),
        }
    }

    pub(crate) fn client_factory(&self) -> &ClientFactory {
        &self.client
    }

    /// Events worth telling the user about, task counts and screen use, across all tasks.
    pub fn activity(&self) -> &Arc<Activity> {
        &self.activity
    }

    /// Lets runs that end with messages still queued start the follow-up
    /// themselves. Called once, where the manager is put in an `Arc`.
    pub fn bind(self: &Arc<Self>) {
        let _ = self.me.set(Arc::downgrade(self));
    }

    /// Lets the settings screen edit the config file at `path`, which was
    /// loaded as `config`.
    #[must_use]
    pub fn with_config(self, config: Config, path: PathBuf) -> Self {
        kairos_core::security::register(&self.dirs, Some(&path));
        self.proactive.set(&config);
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(ConfigState { path, saved: config.clone(), running: config });
        self
    }

    /// Sets whether this PC can control the screen, and with what, instead of
    /// asking the platform. Tests use it so they do not depend on the host.
    #[must_use]
    pub fn with_desktop_support(mut self, desktop: Option<Arc<dyn Desktop>>) -> Self {
        self.desktop_capable = desktop;
        self
    }

    /// Sets the WSL distro the PC has, which the `tools.wsl` setting then turns on or off.
    #[must_use]
    pub fn with_wsl_support(mut self, wsl: Option<kairos_tools::wsl::Wsl>) -> Self {
        self.wsl_capable = wsl;
        self
    }

    /// The toolbox new runs start from.
    pub fn toolbox(&self) -> Arc<Toolbox> {
        self.toolbox.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The settings new runs start from.
    pub fn settings(&self) -> Arc<Settings> {
        self.settings.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn max_running(&self) -> usize {
        self.max_running.load(Ordering::Relaxed)
    }

    /// Whether this PC can control the screen at all.
    pub fn desktop_supported(&self) -> bool {
        self.desktop_capable.is_some()
    }

    pub fn rules(&self) -> &RuleStore {
        &self.rules
    }

    /// Adds an event to a conversation's log (and tells its viewers). Returns
    /// whether there is such a conversation.
    pub(crate) fn push_event(&self, id: &str, event: TaskEvent) -> bool {
        match self.find(id) {
            Ok(entry) => {
                entry.push_late(event);
                true
            }
            Err(_) => false,
        }
    }

    pub fn dirs(&self) -> &DataDirs {
        &self.dirs
    }

    /// The config file state, or `None` when settings cannot be edited here.
    pub fn config_state(&self) -> Option<ConfigState> {
        self.config.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Runs `change` on the current state; it writes the file and returns the
    /// new content. The part of it that can apply without a restart then
    /// applies to runs that start later. Calls are one at a time.
    pub fn update_config<E>(
        &self,
        change: impl FnOnce(&ConfigState) -> Result<Config, E>,
    ) -> Option<Result<ConfigState, E>> {
        let mut guard = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        let state = guard.as_mut()?;
        let saved = match change(state) {
            Ok(saved) => saved,
            Err(error) => return Some(Err(error)),
        };
        let running = crate::config_api::live_merge(&state.running, &saved);
        *self.settings.write().unwrap_or_else(PoisonError::into_inner) =
            Arc::new(Settings::from_config(&running));
        self.rebuild_toolbox(&running);
        self.max_running.store(running.server.max_running_tasks, Ordering::Relaxed);
        self.activity.set_settings(running.notifications.clone());
        self.proactive.set(&running);
        state.saved = saved;
        state.running = running;
        Some(Ok(state.clone()))
    }

    fn rebuild_toolbox(&self, config: &Config) {
        let mut toolbox = (*self.toolbox()).clone();
        toolbox.web = config.tools.web;
        toolbox.memory = config.tools.memory.then(|| self.dirs.memories.clone());
        toolbox.skills = config.tools.skills.then(|| self.dirs.skills.clone());
        toolbox.desktop = config.tools.desktop.then(|| self.desktop_capable.clone()).flatten();
        toolbox.wsl = match config.tools.wsl {
            kairos_core::config::WslMode::Auto => self.wsl_capable.clone(),
            kairos_core::config::WslMode::Off => None,
        };
        // The connected services follow the config without a restart.
        if let Some(connections) = &toolbox.mcp {
            connections.sync(config);
        }
        *self.toolbox.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(toolbox);
    }

    /// The settings a run of a conversation with these options starts with.
    fn settings_for(
        &self,
        options: &TaskOptions,
        ask_every_command: bool,
        origin: TaskOrigin,
    ) -> Settings {
        let mut settings = (*self.settings()).clone();
        // Runs Kairos starts itself get a smaller budget than the user's own.
        let config = self.proactive.config();
        match origin {
            TaskOrigin::SelfStarted => {
                settings.per_task_usd = settings.per_task_usd.min(config.act_task_usd);
            }
            TaskOrigin::Watcher => {
                settings.per_task_usd = settings.per_task_usd.min(config.check_task_usd);
            }
            TaskOrigin::User | TaskOrigin::Scheduled => {}
        }
        if let Some(model) = &options.model {
            settings.model = model.clone();
        }
        if let Some(effort) = options.effort.as_deref().and_then(|e| e.parse::<Effort>().ok()) {
            settings.effort = effort;
        }
        if ask_every_command {
            settings.shell_approval = ShellApproval::Ask;
        }
        settings
    }

    /// The tools a run of a conversation with these options gets.
    fn toolbox_for(&self, options: &TaskOptions, origin: TaskOrigin) -> Arc<Toolbox> {
        let base = self.toolbox();
        if origin.mode() != RunMode::Normal {
            // The screen is only for runs the user started.
            let mut toolbox = (*self.toolbox_with(&base, options)).clone();
            toolbox.desktop = None;
            return Arc::new(toolbox);
        }
        self.toolbox_with(&base, options)
    }

    fn toolbox_with(&self, base: &Arc<Toolbox>, options: &TaskOptions) -> Arc<Toolbox> {
        let base = base.clone();
        if options.web.is_none()
            && options.desktop.is_none()
            && options.memory.is_none()
            && options.skills.is_none()
        {
            return base;
        }
        let mut toolbox = (*base).clone();
        if let Some(web) = options.web {
            toolbox.web = web;
        }
        if let Some(on) = options.memory {
            toolbox.memory = on.then(|| self.dirs.memories.clone());
        }
        if let Some(on) = options.skills {
            toolbox.skills = on.then(|| self.dirs.skills.clone());
        }
        if let Some(on) = options.desktop {
            toolbox.desktop = on.then(|| self.desktop_capable.clone()).flatten();
        }
        Arc::new(toolbox)
    }

    /// Checks options sent by the UI. Empty text counts as not set.
    fn check_options(&self, options: TaskOptions) -> Result<TaskOptions, TaskError> {
        let model = options.model.map(|m| m.trim().to_owned()).filter(|m| !m.is_empty());
        if let Some(model) = &model
            && (model.chars().count() > 100
                || !model
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '/')))
        {
            return Err(TaskError::BadRequest(
                "모델 이름에는 영문, 숫자, - . _ : 만 쓸 수 있습니다.".to_owned(),
            ));
        }
        let effort = options.effort.map(|e| e.trim().to_owned()).filter(|e| !e.is_empty());
        if let Some(effort) = &effort
            && effort.parse::<Effort>().is_err()
        {
            return Err(TaskError::BadRequest(
                "추론 강도는 low, medium, high, xhigh, max 중 하나여야 합니다.".to_owned(),
            ));
        }
        if options.desktop == Some(true) && self.desktop_capable.is_none() {
            return Err(TaskError::BadRequest(
                "이 PC에서는 화면 조작을 쓸 수 없습니다.".to_owned(),
            ));
        }
        Ok(TaskOptions { model, effort, ..options })
    }

    pub fn data_dir(&self) -> &Path {
        &self.dirs.root
    }

    pub fn default_workdir(&self) -> &PathBuf {
        &self.default_workdir
    }

    /// Stores one uploaded file until a message carries it into a task.
    pub fn upload(&self, name: &str, bytes: &[u8]) -> Result<Upload, TaskError> {
        self.staging.stage(name, bytes).map_err(upload_error)
    }

    /// An image or file attached to a task, if `name` is one.
    pub fn attachment_file(&self, id: &str, name: &str) -> Result<PathBuf, TaskError> {
        let entry = self.find(id)?;
        attachments::attachment_path(&entry.dir, name).ok_or(TaskError::NotFound)
    }

    /// A screenshot saved for a task, if `name` is one of its files.
    pub fn screen_file(&self, id: &str, name: &str) -> Result<PathBuf, TaskError> {
        let entry = self.find(id)?;
        screen_path(&entry.dir, name).ok_or(TaskError::NotFound)
    }

    /// The file or folder to open for a task. Only places inside the task's
    /// working folder or its own directory qualify, after links are resolved.
    pub fn open_target(&self, id: &str, path: Option<&str>) -> Result<PathBuf, TaskError> {
        let entry = self.find(id)?;
        let workdir = PathBuf::from(&entry.lock().summary.workdir);
        let wanted = match path.map(str::trim).filter(|p| !p.is_empty()) {
            Some(path) => workdir.join(path),
            None => workdir.clone(),
        };
        let resolved = wanted.canonicalize().map_err(|_| {
            TaskError::BadRequest(
                "해당 파일이나 폴더가 없습니다. 지워졌거나 옮겨졌을 수 있습니다.".to_owned(),
            )
        })?;
        let allowed = [workdir.canonicalize().ok(), entry.dir.canonicalize().ok()];
        if !allowed.iter().flatten().any(|root| resolved.starts_with(root)) {
            return Err(TaskError::Forbidden(
                "이 업무의 작업 폴더 밖에 있는 파일은 열 수 없습니다.".to_owned(),
            ));
        }
        Ok(crate::tasks::strip_verbatim(resolved))
    }

    /// Whether a client can be built, i.e. an API key is available.
    pub fn client_available(&self) -> bool {
        (self.client)().is_ok()
    }

    fn tasks(&self) -> MutexGuard<'_, Vec<Arc<TaskEntry>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, id: &str) -> Result<Arc<TaskEntry>, TaskError> {
        self.tasks()
            .iter()
            .find(|entry| entry.lock().summary.id == id)
            .cloned()
            .ok_or(TaskError::NotFound)
    }

    /// Newest first.
    pub fn list(&self) -> Vec<TaskSummary> {
        self.tasks()
            .iter()
            .rev()
            .map(|entry| entry.lock().summary.clone())
            .filter(|summary| !summary.quiet)
            .collect()
    }

    /// Every conversation, including the quiet runs of watcher checks.
    pub(crate) fn list_all(&self) -> Vec<TaskSummary> {
        self.tasks().iter().rev().map(|entry| entry.lock().summary.clone()).collect()
    }

    pub fn snapshot(&self, id: &str) -> Result<TaskSnapshot, TaskError> {
        Ok(self.find(id)?.snapshot())
    }

    /// The log so far and a receiver for later events, with nothing lost
    /// or repeated in between.
    pub fn subscribe(
        &self,
        id: &str,
    ) -> Result<(TaskSnapshot, broadcast::Receiver<TaskEvent>), TaskError> {
        let entry = self.find(id)?;
        let state = entry.lock();
        let snapshot = TaskSnapshot {
            task: state.summary.clone(),
            events: state.log.clone(),
            plan: state.plan.clone(),
            queued: state.queued.clone(),
        };
        let receiver = entry.events.subscribe();
        drop(state);
        Ok((snapshot, receiver))
    }

    pub fn start(&self, request: NewTask) -> Result<TaskSummary, TaskError> {
        let prompt = request.prompt.trim().to_owned();
        if prompt.is_empty() {
            return Err(TaskError::BadRequest("업무 내용을 입력하세요.".to_owned()));
        }
        if prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err(TaskError::BadRequest(format!(
                "업무 내용이 {MAX_PROMPT_CHARS}자를 넘습니다."
            )));
        }
        let project =
            match request.project_id.as_deref().filter(|id| !id.is_empty()) {
                Some(id) => Some(self.projects.get(id).ok_or_else(|| {
                    TaskError::BadRequest("해당 프로젝트가 없습니다.".to_owned())
                })?),
                None => None,
            };
        // A check works inside its own task folder, which exists only once the id is known.
        let sandboxed = request.origin == TaskOrigin::Watcher;
        let requested = request.workdir.filter(|dir| !dir.as_os_str().is_empty()).or_else(|| {
            // A project's folder is the default for its conversations.
            project
                .as_ref()
                .and_then(|project| project.workdir.as_deref())
                .map(PathBuf::from)
                .filter(|dir| dir.is_dir())
        });
        let workdir = match requested {
            _ if sandboxed => PathBuf::new(),
            Some(dir) => dir,
            None => {
                std::fs::create_dir_all(&self.default_workdir).map_err(|error| {
                    TaskError::Unavailable(format!(
                        "{} 폴더를 만들 수 없습니다: {error}",
                        self.default_workdir.display()
                    ))
                })?;
                self.default_workdir.clone()
            }
        };
        let workdir = if sandboxed {
            workdir
        } else {
            workdir.canonicalize().ok().filter(|dir| dir.is_dir()).map(strip_verbatim).ok_or_else(
                || TaskError::BadRequest(format!("{} 폴더가 없습니다.", workdir.display())),
            )?
        };
        let options = self.check_options(request.options)?;
        let staged = self.staging.find(&request.uploads).map_err(upload_error)?;
        let client = (self.client)().map_err(TaskError::Unavailable)?;

        let now = chrono::Local::now();
        let mut tasks = self.tasks();
        self.check_capacity(&tasks)?;
        let mut number = tasks.len() + 1;
        let id = loop {
            let id = format!("{}-{number:04}", now.format("%Y%m%d-%H%M%S"));
            let taken = tasks.iter().any(|entry| entry.lock().summary.id == id)
                || self.dirs.workspaces.join(&id).exists();
            if !taken {
                break id;
            }
            number += 1;
        };
        let titled = request.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let summary = TaskSummary {
            id: id.clone(),
            prompt: prompt.clone(),
            title: titled.map_or_else(
                || title::default_title(&prompt),
                |t| t.chars().take(MAX_TITLE_CHARS).collect(),
            ),
            title_manual: titled.is_some(),
            starred: false,
            project_id: project.map(|project| project.id),
            workdir: workdir.display().to_string(),
            status: Status::Running,
            created_at: now.to_rfc3339(),
            turns: 0,
            cost_usd: 0.0,
            ask_every_command: request.ask_every_command,
            attachments: Vec::new(),
            options,
            origin: request.origin,
            origin_ref: request.origin_ref.clone(),
            quiet: request.quiet,
        };
        let dir = self.dirs.workspaces.join(&id);
        fs::create_dir_all(&dir).map_err(|error| {
            TaskError::Unavailable(format!("{} 폴더를 만들 수 없습니다: {error}", dir.display()))
        })?;
        let workdir = if sandboxed {
            let own = dir.join("work");
            fs::create_dir_all(&own).map_err(|error| {
                TaskError::Unavailable(format!(
                    "{} 폴더를 만들 수 없습니다: {error}",
                    own.display()
                ))
            })?;
            own.canonicalize().map(strip_verbatim).unwrap_or(own)
        } else {
            workdir
        };
        let mut summary = summary;
        summary.workdir = workdir.display().to_string();
        let attached = match self.staging.claim(staged, &dir.join(ATTACHMENTS_DIR)) {
            Ok(files) => files,
            Err(error) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(upload_error(error));
            }
        };
        summary.attachments = attached.iter().map(|file| file.info.clone()).collect();
        let lock = acquire_lock(&dir)?;
        let entry = TaskEntry::new(
            TaskSnapshot {
                task: summary.clone(),
                events: Vec::new(),
                plan: Vec::new(),
                queued: Vec::new(),
            },
            dir,
            self.activity.clone(),
        );
        entry.lock().run_lock = Some(lock);
        entry.report_status();
        entry.save();
        tasks.push(entry.clone());
        drop(tasks);

        let extra = attachments::claude_content(&absolute(&attached));
        self.spawn(&entry, client, request.ask_every_command, workdir, None, extra);
        if titled.is_none() {
            self.name_with_small_model(&entry, &prompt);
        }
        tracing::info!(%id, "task started");
        Ok(summary)
    }

    /// Continues a task that ended before finishing, from its transcript.
    pub fn resume(&self, id: &str) -> Result<TaskSummary, TaskError> {
        self.continue_task(id, Run::Resume)
    }

    /// Sends a message to a task. While the task runs it is queued and the
    /// agent takes it at its next safe point; otherwise it starts a new run.
    pub fn send_message(
        &self,
        id: &str,
        text: &str,
        uploads: &[String],
    ) -> Result<TaskSummary, TaskError> {
        let text = checked_message(text)?;
        let entry = self.find(id)?;
        if entry.lock().summary.status.is_active() {
            match self.queue_message(&entry, &text, uploads) {
                Err(Retry::Ended) => {}
                Ok(summary) => return Ok(summary),
                Err(Retry::Failed(error)) => return Err(error),
            }
        }
        self.continue_task(id, Run::Message { text, uploads: uploads.to_vec() })
    }

    fn queue_message(
        &self,
        entry: &Arc<TaskEntry>,
        text: &str,
        uploads: &[String],
    ) -> Result<TaskSummary, Retry> {
        let staged = self.staging.find(uploads).map_err(|e| Retry::Failed(upload_error(e)))?;
        let mut state = entry.lock();
        // Checked under the lock that also decides whether the task has ended,
        // so a message is either queued while the run can still take it or sent
        // as a new run.
        if !state.summary.status.is_active() {
            return Err(Retry::Ended);
        }
        if state.queued.len() >= MAX_QUEUED {
            return Err(Retry::Failed(TaskError::Conflict(format!(
                "대기 중인 메시지는 {MAX_QUEUED}개까지입니다. 일부를 취소하거나 잠시 기다리세요."
            ))));
        }
        let attached = self
            .staging
            .claim(staged, &entry.dir.join(ATTACHMENTS_DIR))
            .map_err(|e| Retry::Failed(upload_error(e)))?;
        let id = entry.next_message.fetch_add(1, Ordering::Relaxed) + 1;
        state.queued.push(QueuedMessage {
            id,
            text: text.to_owned(),
            attachments: attached.iter().map(|file| file.info.clone()).collect(),
        });
        let queued = state.queued.clone();
        let summary = state.summary.clone();
        drop(state);
        entry.live(TaskEvent::Queue { messages: queued });
        Ok(summary)
    }

    /// Takes back a queued message the agent has not taken yet.
    pub fn cancel_queued(&self, id: &str, message: u64) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        let mut state = entry.lock();
        let before = state.queued.len();
        state.queued.retain(|queued| queued.id != message);
        if state.queued.len() == before {
            return Err(TaskError::Conflict("이미 전달되었거나 취소된 메시지입니다.".to_owned()));
        }
        let queued = state.queued.clone();
        drop(state);
        entry.live(TaskEvent::Queue { messages: queued });
        Ok(())
    }

    /// Runs the last answer again.
    pub fn regenerate(&self, id: &str) -> Result<TaskSummary, TaskError> {
        self.continue_task(id, Run::Rewind { edited: None })
    }

    /// Replaces the user's last message and runs from there.
    pub fn edit_last(&self, id: &str, text: &str) -> Result<TaskSummary, TaskError> {
        let text = checked_message(text)?;
        self.continue_task(id, Run::Rewind { edited: Some(text) })
    }

    /// Starts a run for any reason a task can go on: continuing, a new message
    /// (with whatever waited in the queue), or running the last turn again.
    fn continue_task(&self, id: &str, run: Run) -> Result<TaskSummary, TaskError> {
        let entry = self.find(id)?;
        let (summary, queued) = {
            let state = entry.lock();
            (state.summary.clone(), state.queued.clone())
        };
        if summary.status.is_active() {
            return Err(TaskError::Conflict("업무가 아직 진행 중입니다.".to_owned()));
        }
        // Messages left in the queue go out first; they make any ended task continuable.
        let folding = !queued.is_empty() && !matches!(run, Run::Rewind { .. });
        // Without a message only an unfinished task can go on.
        let allowed = match run {
            Run::Resume => summary.status.is_resumable() || folding,
            Run::Message { .. } | Run::Rewind { .. } => true,
        };
        if !allowed {
            return Err(TaskError::Conflict("이어서 진행할 수 없는 업무입니다.".to_owned()));
        }
        let workdir = PathBuf::from(&summary.workdir);
        if !workdir.is_dir() {
            return Err(TaskError::BadRequest(format!(
                "작업 폴더 {}가 없습니다.",
                workdir.display()
            )));
        }
        let (typed, uploads) = match &run {
            Run::Message { text, uploads } => (Some(text.clone()), uploads.clone()),
            _ => (None, Vec::new()),
        };
        let follow_up = if folding {
            let mut parts: Vec<String> = queued.iter().map(|m| m.text.clone()).collect();
            parts.extend(typed.clone());
            Some(parts.join("\n\n"))
        } else {
            typed.clone()
        };
        let queued_files: Vec<AttachmentInfo> = if folding {
            queued.iter().flat_map(|m| m.attachments.clone()).collect()
        } else {
            Vec::new()
        };
        let staged = self.staging.find(&uploads).map_err(upload_error)?;
        // Without a transcript the task never finished a turn; start over.
        let transcript = if entry.dir.join(Transcript::FILE).exists() {
            Some(Transcript::load(&entry.dir).map_err(|error| {
                TaskError::Unavailable(format!("업무 기록을 읽을 수 없습니다: {error}"))
            })?)
        } else {
            None
        };
        let first_prompt = |text: &str, files: &[AttachmentInfo]| Resume {
            messages: Vec::new(),
            system: None,
            turns: 0,
            cost_usd: 0.0,
            started_at: None,
            follow_up: Some(text.to_owned()),
            follow_up_content: attachments::claude_content(&absolute(&attachments::describe(
                &entry.dir, files,
            ))),
        };
        let mut rewound_text = None;
        let resume = match (&run, transcript) {
            (Run::Rewind { edited }, Some(transcript)) => {
                let rewound = transcript.rewind_last_turn(edited.as_deref()).ok_or_else(|| {
                    TaskError::BadRequest("다시 실행할 메시지가 없습니다.".to_owned())
                })?;
                rewound_text = Some((rewound.text, rewound.first));
                Some(rewound.resume)
            }
            (Run::Rewind { edited }, None) => {
                let text = edited.clone().unwrap_or_else(|| summary.prompt.clone());
                rewound_text = Some((summary.prompt.clone(), true));
                Some(first_prompt(&text, &summary.attachments))
            }
            (_, Some(transcript)) => {
                let resume = transcript.into_resume();
                Some(match &follow_up {
                    Some(text) => resume.with_follow_up(text),
                    None => resume,
                })
            }
            // The first prompt is the conversation so far.
            (_, None) => follow_up.as_ref().map(|text| {
                let mut resume = first_prompt(&summary.prompt, &summary.attachments);
                resume.messages = vec![kairos_llm::Message::user(first_message(
                    &summary.prompt,
                    std::mem::take(&mut resume.follow_up_content),
                ))];
                resume.follow_up = None;
                resume.with_follow_up(text)
            }),
        };
        let client = (self.client)().map_err(TaskError::Unavailable)?;
        let attached = {
            // Held so the capacity check and the status change are one step.
            let tasks = self.tasks();
            if !tasks.iter().any(|known| Arc::ptr_eq(known, &entry)) {
                return Err(TaskError::NotFound);
            }
            self.check_capacity(&tasks)?;
            let mut state = entry.lock();
            if state.summary.status.is_active()
                || (matches!(run, Run::Resume) && !folding && !state.summary.status.is_resumable())
            {
                return Err(TaskError::Conflict("이미 다시 시작한 업무입니다.".to_owned()));
            }
            // Last step that can fail, so a refusal above leaves the uploads where they were.
            let lock = acquire_lock(&entry.dir)?;
            let attached = self
                .staging
                .claim(staged, &entry.dir.join(ATTACHMENTS_DIR))
                .map_err(upload_error)?;
            state.run_lock = Some(lock);
            state.summary.status = Status::Running;
            if folding {
                let taken: Vec<u64> = queued.iter().map(|m| m.id).collect();
                state.queued.retain(|m| !taken.contains(&m.id));
            }
            attached
        };
        entry.report_status();
        let attached_content = attachments::claude_content(&absolute(&attached));
        let resume = resume.map(|mut resume| {
            if !matches!(run, Run::Rewind { .. }) {
                let mut content = attachments::claude_content(&absolute(&attachments::describe(
                    &entry.dir,
                    &queued_files,
                )));
                content.extend(attached_content);
                resume.follow_up_content = content;
            }
            resume
        });
        if folding {
            let remaining = entry.lock().queued.clone();
            entry.live(TaskEvent::Queue { messages: remaining });
        }
        let all_files: Vec<AttachmentInfo> =
            queued_files.into_iter().chain(attached.iter().map(|file| file.info.clone())).collect();
        match (&run, follow_up, rewound_text) {
            (Run::Rewind { edited }, _, Some((old, first))) => {
                self.rewind_log(&entry, &old, edited.as_deref(), first);
            }
            (_, Some(text), _) => {
                entry.push(TaskEvent::UserMessage { text, attachments: all_files, steered: false });
            }
            _ => entry.push(TaskEvent::Resumed),
        }
        self.spawn(&entry, client, summary.ask_every_command, workdir, resume, Vec::new());
        tracing::info!(%id, "task resumed");
        Ok(entry.lock().summary.clone())
    }

    /// Drops the superseded turn from the visible log and shows the message
    /// that is being run again. The stored conversation was cut by the caller.
    fn rewind_log(&self, entry: &Arc<TaskEntry>, old: &str, edited: Option<&str>, first: bool) {
        let (keep, attachments) = {
            let state = entry.lock();
            match state.log.iter().rposition(|event| matches!(event, TaskEvent::UserMessage { .. }))
            {
                Some(at) if !first => {
                    let files = match &state.log[at] {
                        TaskEvent::UserMessage { attachments, .. } => attachments.clone(),
                        _ => Vec::new(),
                    };
                    (at, files)
                }
                _ => (0, Vec::new()),
            }
        };
        entry.rewind(keep);
        let text = edited.unwrap_or(old).to_owned();
        if first {
            let mut state = entry.lock();
            // The first prompt is not an event; it is the summary's prompt.
            if state.summary.title == title::default_title(&state.summary.prompt)
                && !state.summary.title_manual
            {
                state.summary.title = title::default_title(&text);
            }
            state.summary.prompt = text;
            drop(state);
            entry.announce();
        } else {
            entry.push(TaskEvent::UserMessage { text, attachments, steered: false });
        }
    }

    /// Starts a run for messages still queued when a run ended, so none is lost.
    fn follow_up_queued(&self, entry: &Arc<TaskEntry>) {
        let (id, waiting) = {
            let state = entry.lock();
            (state.summary.id.clone(), !state.queued.is_empty())
        };
        if waiting && let Err(error) = self.continue_task(&id, Run::Resume) {
            // Stays queued; it goes out with the next message.
            tracing::warn!(?error, %id, "cannot send queued messages as a follow-up");
        }
    }

    /// Names the task with one small request to the cheap model, in the
    /// background. A failure, a spent budget or the config switch leave the
    /// default title; a name the user chose in the meantime is kept.
    fn name_with_small_model(&self, entry: &Arc<TaskEntry>, prompt: &str) {
        let settings = self.settings();
        if !settings.auto_title {
            return;
        }
        let Ok(client) = (self.client)() else {
            return;
        };
        let entry = entry.clone();
        let prompt = prompt.to_owned();
        let model = settings.small_model.clone();
        let ledger = Ledger::new(self.dirs.usage.clone());
        let daily_usd = settings.daily_usd;
        tokio::spawn(async move {
            let Some(generated) =
                title::generate(&client, &model, &prompt, &ledger, daily_usd).await
            else {
                return;
            };
            {
                let mut state = entry.lock();
                if state.summary.title_manual {
                    return;
                }
                state.summary.title = generated;
            }
            entry.announce();
        });
    }

    /// Renames, stars or moves a task. A title the user sets is never replaced
    /// automatically; an empty one goes back to the default.
    pub fn update(&self, id: &str, patch: TaskPatch) -> Result<TaskSummary, TaskError> {
        let entry = self.find(id)?;
        let project = match patch.project_id.as_deref() {
            Some("") | None => None,
            Some(project) => Some(
                self.projects
                    .get(project)
                    .ok_or_else(|| TaskError::BadRequest("해당 프로젝트가 없습니다.".to_owned()))?
                    .id,
            ),
        };
        let options = patch.options.map(|options| self.check_options(options)).transpose()?;
        let mut state = entry.lock();
        if let Some(options) = options {
            state.summary.options = options;
        }
        if let Some(title) = patch.title.as_deref() {
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            if title.chars().count() > MAX_TITLE_CHARS {
                return Err(TaskError::BadRequest(format!(
                    "제목은 {MAX_TITLE_CHARS}자까지 쓸 수 있습니다."
                )));
            }
            if title.is_empty() {
                state.summary.title = title::default_title(&state.summary.prompt);
                state.summary.title_manual = false;
            } else {
                state.summary.title = title;
                state.summary.title_manual = true;
            }
        }
        if let Some(starred) = patch.starred {
            state.summary.starred = starred;
        }
        if let Some(requested) = patch.project_id.as_deref() {
            state.summary.project_id = if requested.is_empty() { None } else { project };
        }
        let summary = state.summary.clone();
        drop(state);
        entry.announce();
        Ok(summary)
    }

    pub fn projects(&self) -> Vec<Project> {
        self.projects.list()
    }

    pub fn create_project(&self, body: ProjectBody) -> Result<Project, TaskError> {
        self.projects.create(body).map_err(project_error)
    }

    pub fn update_project(&self, id: &str, body: ProjectBody) -> Result<Project, TaskError> {
        self.projects.update(id, body).map_err(project_error)
    }

    /// Deletes a project. Its conversations stay, without a project.
    pub fn delete_project(&self, id: &str) -> Result<(), TaskError> {
        self.projects.delete(id).map_err(project_error)?;
        let entries: Vec<Arc<TaskEntry>> = self.tasks().clone();
        for entry in entries {
            let changed = {
                let mut state = entry.lock();
                let owned = state.summary.project_id.as_deref() == Some(id);
                if owned {
                    state.summary.project_id = None;
                }
                owned
            };
            if changed {
                entry.announce();
            }
        }
        Ok(())
    }

    /// Conversations whose title, prompt, messages or answers contain `query`,
    /// newest first, one hit each. Bounded: only the newest tasks are looked at
    /// and the search gives up after a short time.
    pub fn search(&self, query: &str) -> Vec<Hit> {
        let query: String = query.chars().take(search::MAX_QUERY_CHARS).collect();
        let Some(needle) = search::Needle::new(&query) else {
            return Vec::new();
        };
        let started = Instant::now();
        let entries: Vec<Arc<TaskEntry>> = self.tasks().iter().rev().cloned().collect();
        let mut hits = Vec::new();
        for entry in entries.iter().take(SEARCH_MAX_TASKS) {
            if started.elapsed() > SEARCH_MAX_TIME || hits.len() >= SEARCH_MAX_HITS {
                break;
            }
            let state = entry.lock();
            if state.summary.quiet {
                continue;
            }
            let found = needle
                .snippet(&state.summary.title)
                .map(|snippet| (Field::Title, snippet))
                .or_else(|| needle.snippet(&state.summary.prompt).map(|s| (Field::Prompt, s)))
                .or_else(|| {
                    state.log.iter().find_map(|event| match event {
                        TaskEvent::UserMessage { text, .. } => {
                            needle.snippet(text).map(|s| (Field::User, s))
                        }
                        _ => None,
                    })
                })
                .or_else(|| {
                    state.log.iter().find_map(|event| match event {
                        TaskEvent::Text { text } => {
                            needle.snippet(text).map(|s| (Field::Assistant, s))
                        }
                        _ => None,
                    })
                });
            if let Some((field, snippet)) = found {
                hits.push(Hit {
                    task_id: state.summary.id.clone(),
                    title: state.summary.title.clone(),
                    field,
                    snippet,
                });
            }
        }
        hits
    }

    /// Refuses a new run while the most allowed tasks are active.
    fn check_capacity(&self, tasks: &[Arc<TaskEntry>]) -> Result<(), TaskError> {
        let active = tasks.iter().filter(|entry| entry.lock().summary.status.is_active()).count();
        let max_running = self.max_running();
        if active >= max_running {
            return Err(TaskError::Conflict(format!(
                "동시에 실행할 수 있는 업무는 {max_running}개까지입니다. 진행 중인 업무가 끝나거나 중단된 뒤 다시 시도하세요."
            )));
        }
        Ok(())
    }

    fn spawn(
        &self,
        entry: &Arc<TaskEntry>,
        client: Client,
        ask_every_command: bool,
        workdir: PathBuf,
        resume: Option<Resume>,
        extra: Vec<Block>,
    ) {
        let (options, origin) = {
            let state = entry.lock();
            (state.summary.options.clone(), state.summary.origin)
        };
        let settings = self.settings_for(&options, ask_every_command, origin);
        let dirs = self.dirs.clone();
        let toolbox = self.toolbox_for(&options, origin);
        let task_entry = entry.clone();
        let manager = self.me.get().cloned();
        let (id, run, prompt, instructions) = {
            let mut state = entry.lock();
            state.run += 1;
            let instructions = state
                .summary
                .project_id
                .as_deref()
                .and_then(|project| self.projects.get(project))
                .map(|project| project.instructions)
                .filter(|text| !text.trim().is_empty());
            (state.summary.id.clone(), state.run, state.summary.prompt.clone(), instructions)
        };
        // Messages before this run's own were already there, so their edits are not this run's.
        let earlier_messages = resume.as_ref().map_or(0, |resume| resume.messages.len());
        let started = SystemTime::now();
        let handle = tokio::spawn(async move {
            let host = WebHost { entry: task_entry.clone() };
            let task = Task {
                id: Some(&id),
                resume,
                extra,
                project_instructions: instructions.as_deref(),
                mode: origin.mode(),
                ..Task::new(&prompt, &workdir)
            };
            let result = agent::run(&client, &settings, &toolbox, &host, &dirs, task).await;
            {
                let mut state = task_entry.lock();
                if state.run != run {
                    return; // Stopped meanwhile; a later run may own the task now.
                }
                // Release before reporting, so a resume right after the report is not refused.
                state.run_lock = None;
            }
            let dir = task_entry.dir.clone();
            let files = tokio::task::spawn_blocking(move || {
                let mut edited = Transcript::load(&dir)
                    .map(|t| {
                        changes::edited_paths(&t.messages[earlier_messages.min(t.messages.len())..])
                    })
                    .unwrap_or_default();
                for path in changes::helper_edited_paths(&dir, started) {
                    if !edited.contains(&path) {
                        edited.push(path);
                    }
                }
                changes::collect(&workdir, started, &edited)
            })
            .await
            .unwrap_or_default();
            if task_entry.lock().run != run {
                return;
            }
            if !files.is_empty() {
                task_entry.push(TaskEvent::FilesChanged { files });
            }
            let finished = finished_event(result);
            // A run the user (or the emergency shortcut) stopped leaves queued
            // messages for the next run the user starts.
            let stopped = matches!(finished, TaskEvent::Finished { status: Status::Stopped, .. });
            task_entry.push(finished);
            // Messages that arrived too late for this run start the next one.
            if !stopped && let Some(manager) = manager.and_then(|weak| weak.upgrade()) {
                manager.follow_up_queued(&task_entry);
            }
        });
        entry.lock().abort = Some(handle.abort_handle());
    }

    pub fn approve(
        &self,
        id: &str,
        request_id: u64,
        approved: bool,
        remember: Option<Remember>,
    ) -> Result<(), TaskError> {
        self.approve_via(id, request_id, approved, remember, None)
    }

    /// Like [`TaskManager::approve`]; `via` names the paired device that decided, which the
    /// conversation then shows.
    pub fn approve_via(
        &self,
        id: &str,
        request_id: u64,
        approved: bool,
        remember: Option<Remember>,
        via: Option<&str>,
    ) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        let mut state = entry.lock();
        let at = state
            .pending
            .iter()
            .position(|p| p.id == request_id && matches!(p.kind, PendingKind::Approval { .. }));
        let Some(at) = at else {
            return Err(TaskError::Conflict(
                "이미 처리되었거나 더 이상 기다리지 않는 승인 요청입니다.".to_owned(),
            ));
        };
        let wanted_rule = match &state.pending[at].kind {
            PendingKind::Approval { offer, .. } => offer.clone(),
            PendingKind::Question(_) => None,
        };
        let decision = match (approved, remember) {
            (false, _) => Decision::Deny,
            (true, None) => Decision::Allow,
            (true, Some(wanted)) => {
                let allowed = match (&wanted_rule, wanted) {
                    (None, _) => false,
                    (Some(_), Remember::Task) => true,
                    (Some(offer), Remember::Always) => offer.always,
                };
                if !allowed {
                    // Still waiting: the user can answer again.
                    return Err(TaskError::BadRequest(
                        "이 요청은 규칙으로 기억할 수 없습니다. 이번 한 번만 허용하세요."
                            .to_owned(),
                    ));
                }
                match wanted {
                    Remember::Task => Decision::AllowForTask,
                    Remember::Always => Decision::AllowAlways,
                }
            }
        };
        if let Some(via) = via {
            state.answered_via.insert(request_id, via.to_owned());
        }
        if let PendingKind::Approval { sender, .. } = state.pending.remove(at).kind {
            let _ = sender.send(decision);
        }
        Ok(())
    }

    pub fn answer(&self, id: &str, request_id: u64, answer: String) -> Result<(), TaskError> {
        self.answer_via(id, request_id, answer, None)
    }

    /// Like [`TaskManager::answer`]; `via` names the paired device that answered.
    pub fn answer_via(
        &self,
        id: &str,
        request_id: u64,
        answer: String,
        via: Option<&str>,
    ) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        let mut state = entry.lock();
        let at = state
            .pending
            .iter()
            .position(|p| p.id == request_id && matches!(p.kind, PendingKind::Question(_)));
        let Some(at) = at else {
            return Err(TaskError::Conflict(
                "이미 처리되었거나 더 이상 기다리지 않는 질문입니다.".to_owned(),
            ));
        };
        if let Some(via) = via {
            state.answered_via.insert(request_id, via.to_owned());
        }
        if let PendingKind::Question(sender) = state.pending.remove(at).kind {
            let answer = Some(answer.trim().to_owned()).filter(|a| !a.is_empty());
            let _ = sender.send(answer);
        }
        Ok(())
    }

    /// Stops a running task. Its shell commands are killed and nothing
    /// further is sent to Claude.
    pub fn stop(&self, id: &str) -> Result<(), TaskError> {
        self.halt(id, Status::Stopped, "사용자가 중단했습니다.")?;
        tracing::info!(%id, "task stopped");
        Ok(())
    }

    fn halt(&self, id: &str, status: Status, message: &str) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        {
            let mut state = entry.lock();
            if !state.summary.status.is_active() {
                return Err(TaskError::Conflict("이미 끝난 업무입니다.".to_owned()));
            }
            state.pending.clear();
            if let Some(abort) = state.abort.take() {
                abort.abort();
            }
            state.run += 1;
            state.run_lock = None;
        }
        entry.push(TaskEvent::Finished {
            status,
            message: message.to_owned(),
            answer: None,
            transcript: transcript_path(&entry.dir),
            report: None,
            reason: None,
        });
        // A message typed before the stop stays queued: it goes out with the
        // next run the user starts (resume or a new message).
        Ok(())
    }

    /// Removes a task that is not running: its directory and its list entry.
    pub fn delete(&self, id: &str) -> Result<(), TaskError> {
        // Only entries already in the list are removed, so a path never comes from `id`.
        let mut tasks = self.tasks();
        let position = tasks
            .iter()
            .position(|entry| entry.lock().summary.id == id)
            .ok_or(TaskError::NotFound)?;
        let entry = tasks[position].clone();
        if entry.lock().summary.status.is_active() {
            return Err(TaskError::Conflict(
                "진행 중인 업무는 삭제할 수 없습니다. 먼저 중단하세요.".to_owned(),
            ));
        }
        if entry.dir.parent() != Some(self.dirs.workspaces.as_path()) {
            return Err(TaskError::Unavailable("업무 폴더 위치가 올바르지 않습니다.".to_owned()));
        }
        if TaskLock::is_held(&entry.dir) {
            return Err(TaskError::Conflict(
                "다른 곳에서 이 업무를 실행하고 있어 삭제할 수 없습니다.".to_owned(),
            ));
        }
        match fs::remove_dir_all(&entry.dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(TaskError::Unavailable(format!(
                    "업무 폴더를 삭제할 수 없습니다: {error}"
                )));
            }
        }
        tasks.remove(position);
        tracing::info!(%id, "task deleted");
        Ok(())
    }

    /// Stops every running task when the server shuts down. They are kept
    /// as interrupted so they can be resumed after the next start.
    pub fn stop_all(&self) {
        let ids: Vec<String> = self
            .tasks()
            .iter()
            .filter_map(|entry| {
                let state = entry.lock();
                state.summary.status.is_active().then(|| state.summary.id.clone())
            })
            .collect();
        for id in ids {
            let _ = self.halt(&id, Status::Interrupted, SHUTDOWN_MESSAGE);
        }
    }
}

/// A screenshot inside the task's screens folder: a plain name like `0007.png`.
fn screen_path(task_dir: &Path, name: &str) -> Option<PathBuf> {
    let digits = name.strip_suffix(".png")?;
    if digits.len() < 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let root = task_dir.join(agent::SCREENS_DIR).canonicalize().ok()?;
    let path = root.join(name).canonicalize().ok()?;
    (path.starts_with(&root) && path.is_file()).then_some(path)
}

fn acquire_lock(dir: &Path) -> Result<TaskLock, TaskError> {
    match TaskLock::try_acquire(dir) {
        Ok(Some(lock)) => Ok(lock),
        Ok(None) => Err(TaskError::Conflict(
            "이 업무는 다른 곳(예: 터미널의 kairos resume)에서 이미 실행 중입니다.".to_owned(),
        )),
        Err(error) => Err(TaskError::Unavailable(format!("업무 폴더를 잠글 수 없습니다: {error}"))),
    }
}

fn finished_event(result: Result<agent::Report, agent::AgentError>) -> TaskEvent {
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            return TaskEvent::Finished {
                status: Status::Failed,
                message: error.to_string(),
                answer: None,
                transcript: None,
                report: None,
                reason: None,
            };
        }
    };
    let transcript = transcript_path(&report.task_dir);
    let mut reason = None;
    let (status, message, answer) = match report.outcome {
        Outcome::Completed { answer } => {
            (Status::Completed, "업무를 마쳤습니다.".to_owned(), Some(answer))
        }
        Outcome::Partial { answer } => (
            Status::Partial,
            "일부만 마쳤습니다. 남은 일은 보고서를 확인하세요.".to_owned(),
            Some(answer).filter(|a| !a.trim().is_empty()),
        ),
        Outcome::Blocked { answer } => (
            Status::Blocked,
            "더 진행하지 못하고 막혔습니다.".to_owned(),
            Some(answer).filter(|a| !a.trim().is_empty()),
        ),
        Outcome::NeedsConfirmation { answer, reason: why } => {
            reason = Some(why.code().to_owned());
            let message = match why {
                agent::ConfirmReason::NoReport => {
                    "일을 했지만 결과 보고가 없어서, 끝났는지 확인이 필요합니다.".to_owned()
                }
                agent::ConfirmReason::Mismatch => {
                    "보고한 내용이 실제 파일과 맞지 않아 확인이 필요합니다.".to_owned()
                }
                agent::ConfirmReason::Question => {
                    "Claude가 질문을 남겼습니다. 답을 기다리고 있습니다.".to_owned()
                }
                agent::ConfirmReason::ContextWindow => {
                    "대화가 너무 길어져 멈췄습니다. 끝났는지 확인이 필요합니다.".to_owned()
                }
                agent::ConfirmReason::EarlyStop { stop_reason } => format!(
                    "Claude가 예상과 다르게 멈췄습니다(사유: {stop_reason}). 끝났는지 확인이 필요합니다."
                ),
                agent::ConfirmReason::Empty => {
                    "Claude가 아무 말 없이 끝냈습니다. 확인이 필요합니다.".to_owned()
                }
            };
            (Status::NeedsConfirmation, message, Some(answer).filter(|a| !a.trim().is_empty()))
        }
        Outcome::Refused { category, answer } => (
            Status::Refused,
            format!(
                "Claude가 이 업무를 거절했습니다{}.",
                category.map(|c| format!(" (분류: {c})")).unwrap_or_default()
            ),
            Some(answer).filter(|a| !a.is_empty()),
        ),
        Outcome::BudgetExceeded { scope, spent_usd, limit_usd } => {
            let which = match scope {
                agent::BudgetScope::Task => "업무당",
                agent::BudgetScope::Day => "하루",
            };
            (
                Status::BudgetExceeded,
                format!(
                    "{which} 예산 ${limit_usd:.2}에 도달해 멈췄습니다 (사용액 약 ${spent_usd:.2})."
                ),
                None,
            )
        }
        Outcome::TurnLimit { turns } => {
            (Status::TurnLimit, format!("최대 반복 횟수({turns}회)에 도달해 멈췄습니다."), None)
        }
        Outcome::Stopped { reason } => {
            let message = if reason.contains("Ctrl+Alt+Esc") {
                "비상 정지 단축키(Ctrl+Alt+Esc)로 중단했습니다.".to_owned()
            } else {
                reason
            };
            (Status::Stopped, message, None)
        }
    };
    let work = report.work.as_ref().map(ReportView::from);
    TaskEvent::Finished { status, message, answer, transcript, report: work, reason }
}

const SHUTDOWN_MESSAGE: &str =
    "서버가 종료되어 업무를 멈췄습니다. 다시 시작한 뒤 '이어서 진행'으로 계속할 수 있습니다.";
const RESTART_MESSAGE: &str =
    "서버가 다시 시작되어 업무가 중단되었습니다. '이어서 진행'으로 계속할 수 있습니다.";

fn transcript_path(dir: &Path) -> Option<String> {
    let path = dir.join(Transcript::FILE);
    path.exists().then(|| path.display().to_string())
}

/// Writes JSON through a temporary file so a crash never leaves half a file.
pub(crate) fn write_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)
}

/// Loads saved tasks, oldest first. Tasks that were still running are
/// marked interrupted.
fn load_saved(workspaces: &Path, activity: &Arc<Activity>) -> Vec<Arc<TaskEntry>> {
    let Ok(dirs) = fs::read_dir(workspaces) else {
        return Vec::new();
    };
    let mut snapshots: Vec<(TaskSnapshot, PathBuf)> = dirs
        .flatten()
        .filter_map(|dir| {
            let dir = dir.path();
            let text = fs::read_to_string(dir.join(SNAPSHOT_FILE)).ok()?;
            match serde_json::from_str::<TaskSnapshot>(&text) {
                Ok(snapshot) => Some((snapshot, dir)),
                Err(error) => {
                    tracing::warn!(%error, dir = %dir.display(), "skipping unreadable task");
                    None
                }
            }
        })
        .collect();
    snapshots.sort_by(|a, b| a.0.task.created_at.cmp(&b.0.task.created_at));
    let skip = snapshots.len().saturating_sub(MAX_LOADED);
    snapshots
        .into_iter()
        .skip(skip)
        .map(|(mut snapshot, dir)| {
            if snapshot.task.title.trim().is_empty() {
                snapshot.task.title = title::default_title(&snapshot.task.prompt);
            }
            let interrupted = snapshot.task.status.is_active();
            if interrupted {
                snapshot.task.status = Status::Interrupted;
                snapshot.events.push(TaskEvent::Finished {
                    status: Status::Interrupted,
                    message: RESTART_MESSAGE.to_owned(),
                    answer: None,
                    transcript: transcript_path(&dir),
                    report: None,
                    reason: None,
                });
            }
            let entry = TaskEntry::new(snapshot, dir, activity.clone());
            if interrupted {
                entry.save();
            }
            entry
        })
        .collect()
}

fn project_error(error: ProjectError) -> TaskError {
    match error {
        ProjectError::NotFound => TaskError::NotFound,
        ProjectError::Invalid(message) => TaskError::BadRequest(message),
        ProjectError::Io(message) => TaskError::Unavailable(message),
    }
}

fn upload_error(error: UploadError) -> TaskError {
    match error {
        UploadError::Io(_) => TaskError::Unavailable(error.message()),
        other => TaskError::BadRequest(other.message()),
    }
}

/// A message's text, trimmed, or why it cannot be sent.
fn checked_message(text: &str) -> Result<String, TaskError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(TaskError::BadRequest("메시지를 입력하세요.".to_owned()));
    }
    if text.chars().count() > MAX_PROMPT_CHARS {
        return Err(TaskError::BadRequest(format!("메시지가 {MAX_PROMPT_CHARS}자를 넘습니다.")));
    }
    Ok(text.to_owned())
}

/// The user's text, then the attachment note and images.
fn first_message(prompt: &str, extra: Vec<Block>) -> Vec<Block> {
    let mut content = vec![Block::text(prompt)];
    content.extend(extra);
    content
}

/// The same files with absolute paths, so tools can open them from any folder.
fn absolute(files: &[Attached]) -> Vec<Attached> {
    files
        .iter()
        .map(|file| Attached {
            path: std::path::absolute(&file.path).unwrap_or_else(|_| file.path.clone()),
            ..file.clone()
        })
        .collect()
}

/// Removes the `\\?\` prefix `canonicalize` adds on Windows.
pub(crate) fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}
