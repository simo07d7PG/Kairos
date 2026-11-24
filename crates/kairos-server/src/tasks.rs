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
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use kairos_core::{
    DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Host, Outcome, Resume, Settings, Task, Transcript},
    config::ShellApproval,
    task_lock::TaskLock,
    toolbox::Toolbox,
};
use kairos_llm::{Block, Client};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};

use crate::{
    attachments::{self, ATTACHMENTS_DIR, Attached, AttachmentInfo, Staging, Upload, UploadError},
    changes::{self, ChangedFile},
};

/// Builds a Claude client for a new task, or explains why it cannot.
pub type ClientFactory = Arc<dyn Fn() -> Result<Client, String> + Send + Sync>;

const EVENT_BUFFER: usize = 4096;
const MAX_PROMPT_CHARS: usize = 50_000;
/// How many saved tasks are loaded at startup, newest first.
const MAX_LOADED: usize = 200;
const SNAPSHOT_FILE: &str = "task.json";

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    WaitingApproval,
    WaitingAnswer,
    Completed,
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
    },
    ApprovalResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        approved: bool,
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
    },
    /// The task was continued after it had ended.
    Resumed,
    /// The user sent a new message to a task that had ended.
    UserMessage {
        text: String,
        #[serde(default)]
        attachments: Vec<AttachmentInfo>,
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
    Finished {
        status: Status,
        message: String,
        answer: Option<String>,
        transcript: Option<String>,
    },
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

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: String,
    pub prompt: String,
    pub workdir: String,
    pub status: Status,
    pub created_at: String,
    pub turns: u32,
    pub cost_usd: f64,
    pub ask_every_command: bool,
    /// Files attached to the first prompt.
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub task: TaskSummary,
    pub events: Vec<TaskEvent>,
    /// Claude's latest plan checklist for the current run; empty when it made none.
    #[serde(default)]
    pub plan: Vec<PlanStep>,
}

enum PendingKind {
    Approval(oneshot::Sender<bool>),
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
    pending: Option<Pending>,
    abort: Option<tokio::task::AbortHandle>,
    /// Held while the task runs; released as soon as it ends or is aborted.
    run_lock: Option<TaskLock>,
    /// Counts runs and stops, so a run that was stopped cannot report late
    /// into a later run of the same task.
    run: u64,
}

struct TaskEntry {
    state: Mutex<TaskState>,
    events: broadcast::Sender<TaskEvent>,
    next_request: AtomicU64,
    /// The task's directory under `workspaces`.
    dir: PathBuf,
    /// Keeps saves in order.
    save_lock: Mutex<()>,
}

impl TaskEntry {
    fn new(snapshot: TaskSnapshot, dir: PathBuf) -> Arc<Self> {
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        Arc::new(Self {
            state: Mutex::new(TaskState {
                summary: snapshot.task,
                log: snapshot.events,
                plan: snapshot.plan,
                pending: None,
                abort: None,
                run_lock: None,
                run: 0,
            }),
            events,
            next_request: AtomicU64::new(0),
            dir,
            save_lock: Mutex::new(()),
        })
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
        let summary = &mut state.summary;
        if !summary.status.is_active() {
            return; // Nothing is reported after a task has ended.
        }
        match &event {
            TaskEvent::TurnStarted { turn } => summary.turns = *turn,
            TaskEvent::TurnFinished { cost_usd } => summary.cost_usd = *cost_usd,
            TaskEvent::ApprovalRequested { .. } => summary.status = Status::WaitingApproval,
            TaskEvent::QuestionAsked { .. } => summary.status = Status::WaitingAnswer,
            TaskEvent::ApprovalResolved { .. }
            | TaskEvent::QuestionAnswered { .. }
            | TaskEvent::Resumed => summary.status = Status::Running,
            TaskEvent::UserMessage { .. } => {
                summary.status = Status::Running;
                state.plan.clear(); // A new instruction starts a new plan.
            }
            TaskEvent::Finished { status, .. } => summary.status = *status,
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
                    .rposition(|e| matches!(e, TaskEvent::UserMessage { .. }))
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
        drop(state);
        // Streaming pieces are saved with the next milestone.
        let milestone = !matches!(
            event,
            TaskEvent::Text { .. }
                | TaskEvent::Thinking { .. }
                | TaskEvent::BlockStarted { .. }
                | TaskEvent::Retrying { .. }
        );
        let _ = self.events.send(event);
        if milestone {
            self.save();
        }
    }

    fn snapshot(&self) -> TaskSnapshot {
        let state = self.lock();
        TaskSnapshot {
            task: state.summary.clone(),
            events: state.log.clone(),
            plan: state.plan.clone(),
        }
    }
}

struct WebHost {
    entry: Arc<TaskEntry>,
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
            AgentEvent::TurnFinished { cost_usd } => TaskEvent::TurnFinished { cost_usd },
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
        };
        self.entry.push(event);
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        let id = self.entry.next_request.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, receiver) = oneshot::channel();
        self.entry.lock().pending = Some(Pending { id, kind: PendingKind::Approval(sender) });
        self.entry.push(TaskEvent::ApprovalRequested {
            id,
            action: request.action.clone(),
            reasons: request.reasons.clone(),
        });
        let approved = receiver.await.unwrap_or(false);
        self.entry.push(TaskEvent::ApprovalResolved { id, approved });
        approved
    }

    async fn ask(&self, question: &str) -> Option<String> {
        let id = self.entry.next_request.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, receiver) = oneshot::channel();
        self.entry.lock().pending = Some(Pending { id, kind: PendingKind::Question(sender) });
        self.entry.push(TaskEvent::QuestionAsked { id, question: question.to_owned() });
        let answer = receiver.await.unwrap_or(None);
        self.entry.push(TaskEvent::QuestionAnswered { id, answer: answer.clone() });
        answer
    }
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
}

pub struct TaskManager {
    settings: Settings,
    toolbox: Arc<Toolbox>,
    dirs: DataDirs,
    default_workdir: PathBuf,
    client: ClientFactory,
    max_running: usize,
    staging: Staging,
    tasks: Mutex<Vec<Arc<TaskEntry>>>,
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
        let tasks = load_saved(&dirs.workspaces);
        let staging = Staging::new(dirs.root.join("uploads"));
        staging.sweep();
        Self {
            settings,
            toolbox: Arc::new(toolbox),
            dirs,
            default_workdir,
            client,
            max_running,
            staging,
            tasks: Mutex::new(tasks),
        }
    }

    pub fn toolbox(&self) -> &Toolbox {
        &self.toolbox
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn max_running(&self) -> usize {
        self.max_running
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
        let workdir = match request.workdir.filter(|dir| !dir.as_os_str().is_empty()) {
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
        let workdir =
            workdir.canonicalize().ok().filter(|dir| dir.is_dir()).map(strip_verbatim).ok_or_else(
                || TaskError::BadRequest(format!("{} 폴더가 없습니다.", workdir.display())),
            )?;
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
        let summary = TaskSummary {
            id: id.clone(),
            prompt: prompt.clone(),
            workdir: workdir.display().to_string(),
            status: Status::Running,
            created_at: now.to_rfc3339(),
            turns: 0,
            cost_usd: 0.0,
            ask_every_command: request.ask_every_command,
            attachments: Vec::new(),
        };
        let dir = self.dirs.workspaces.join(&id);
        fs::create_dir_all(&dir).map_err(|error| {
            TaskError::Unavailable(format!("{} 폴더를 만들 수 없습니다: {error}", dir.display()))
        })?;
        let attached = match self.staging.claim(staged, &dir.join(ATTACHMENTS_DIR)) {
            Ok(files) => files,
            Err(error) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(upload_error(error));
            }
        };
        let mut summary = summary;
        summary.attachments = attached.iter().map(|file| file.info.clone()).collect();
        let lock = acquire_lock(&dir)?;
        let entry = TaskEntry::new(
            TaskSnapshot { task: summary.clone(), events: Vec::new(), plan: Vec::new() },
            dir,
        );
        entry.lock().run_lock = Some(lock);
        entry.save();
        tasks.push(entry.clone());
        drop(tasks);

        let extra = attachments::claude_content(&absolute(&attached));
        self.spawn(&entry, client, request.ask_every_command, prompt, workdir, None, extra);
        tracing::info!(%id, "task started");
        Ok(summary)
    }

    /// Continues a task that ended before finishing, from its transcript.
    pub fn resume(&self, id: &str) -> Result<TaskSummary, TaskError> {
        self.continue_task(id, None, Vec::new())
    }

    /// Adds a user message to a task that has ended and runs it again.
    pub fn send_message(
        &self,
        id: &str,
        text: &str,
        uploads: &[String],
    ) -> Result<TaskSummary, TaskError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(TaskError::BadRequest("메시지를 입력하세요.".to_owned()));
        }
        if text.chars().count() > MAX_PROMPT_CHARS {
            return Err(TaskError::BadRequest(format!(
                "메시지가 {MAX_PROMPT_CHARS}자를 넘습니다."
            )));
        }
        self.continue_task(id, Some(text.to_owned()), uploads.to_vec())
    }

    fn continue_task(
        &self,
        id: &str,
        follow_up: Option<String>,
        uploads: Vec<String>,
    ) -> Result<TaskSummary, TaskError> {
        let entry = self.find(id)?;
        let summary = entry.lock().summary.clone();
        if summary.status.is_active() {
            return Err(TaskError::Conflict("업무가 아직 진행 중입니다.".to_owned()));
        }
        // Without a follow-up only an unfinished task can go on.
        let allowed = follow_up.is_some() || summary.status.is_resumable();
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
        let staged = self.staging.find(&uploads).map_err(upload_error)?;
        // Without a transcript the task never finished a turn; start over.
        let resume = if entry.dir.join(Transcript::FILE).exists() {
            let transcript = Transcript::load(&entry.dir).map_err(|error| {
                TaskError::Unavailable(format!("업무 기록을 읽을 수 없습니다: {error}"))
            })?;
            Some(transcript.into_resume())
        } else {
            None
        };
        let resume = match (resume, &follow_up) {
            (Some(resume), Some(text)) => Some(resume.with_follow_up(text)),
            // The first prompt is the conversation so far.
            (None, Some(text)) => Some(
                Resume {
                    messages: vec![kairos_llm::Message::user(first_message(
                        &summary.prompt,
                        attachments::claude_content(&absolute(&attachments::describe(
                            &entry.dir,
                            &summary.attachments,
                        ))),
                    ))],
                    system: None,
                    turns: 0,
                    cost_usd: 0.0,
                    started_at: None,
                    follow_up: None,
                    follow_up_content: Vec::new(),
                }
                .with_follow_up(text),
            ),
            (resume, None) => resume,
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
                || (follow_up.is_none() && !state.summary.status.is_resumable())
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
            attached
        };
        let resume = resume.map(|resume| {
            resume.with_follow_up_content(attachments::claude_content(&absolute(&attached)))
        });
        entry.push(match follow_up {
            Some(text) => TaskEvent::UserMessage {
                text,
                attachments: attached.iter().map(|file| file.info.clone()).collect(),
            },
            None => TaskEvent::Resumed,
        });
        self.spawn(
            &entry,
            client,
            summary.ask_every_command,
            summary.prompt,
            workdir,
            resume,
            Vec::new(),
        );
        tracing::info!(%id, "task resumed");
        Ok(entry.lock().summary.clone())
    }

    /// Refuses a new run while the most allowed tasks are active.
    fn check_capacity(&self, tasks: &[Arc<TaskEntry>]) -> Result<(), TaskError> {
        let active = tasks.iter().filter(|entry| entry.lock().summary.status.is_active()).count();
        if active >= self.max_running {
            return Err(TaskError::Conflict(format!(
                "동시에 실행할 수 있는 업무는 {}개까지입니다. 진행 중인 업무가 끝나거나 중단된 뒤 다시 시도하세요.",
                self.max_running
            )));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn(
        &self,
        entry: &Arc<TaskEntry>,
        client: Client,
        ask_every_command: bool,
        prompt: String,
        workdir: PathBuf,
        resume: Option<Resume>,
        extra: Vec<Block>,
    ) {
        let mut settings = self.settings.clone();
        if ask_every_command {
            settings.shell_approval = ShellApproval::Ask;
        }
        let dirs = self.dirs.clone();
        let toolbox = self.toolbox.clone();
        let task_entry = entry.clone();
        let (id, run) = {
            let mut state = entry.lock();
            state.run += 1;
            (state.summary.id.clone(), state.run)
        };
        // Messages before this run's own were already there, so their edits are not this run's.
        let earlier_messages = resume.as_ref().map_or(0, |resume| resume.messages.len());
        let started = SystemTime::now();
        let handle = tokio::spawn(async move {
            let host = WebHost { entry: task_entry.clone() };
            let task = Task { id: Some(&id), resume, extra, ..Task::new(&prompt, &workdir) };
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
                let edited = Transcript::load(&dir)
                    .map(|t| {
                        changes::edited_paths(&t.messages[earlier_messages.min(t.messages.len())..])
                    })
                    .unwrap_or_default();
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
            task_entry.push(finished_event(result));
        });
        entry.lock().abort = Some(handle.abort_handle());
    }

    pub fn approve(&self, id: &str, request_id: u64, approved: bool) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        let mut state = entry.lock();
        match state.pending.take() {
            Some(Pending { id: pending_id, kind: PendingKind::Approval(sender) })
                if pending_id == request_id =>
            {
                let _ = sender.send(approved);
                Ok(())
            }
            other => {
                state.pending = other;
                Err(TaskError::Conflict(
                    "이미 처리되었거나 더 이상 기다리지 않는 승인 요청입니다.".to_owned(),
                ))
            }
        }
    }

    pub fn answer(&self, id: &str, request_id: u64, answer: String) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        let mut state = entry.lock();
        match state.pending.take() {
            Some(Pending { id: pending_id, kind: PendingKind::Question(sender) })
                if pending_id == request_id =>
            {
                let answer = Some(answer.trim().to_owned()).filter(|a| !a.is_empty());
                let _ = sender.send(answer);
                Ok(())
            }
            other => {
                state.pending = other;
                Err(TaskError::Conflict(
                    "이미 처리되었거나 더 이상 기다리지 않는 질문입니다.".to_owned(),
                ))
            }
        }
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
            state.pending = None;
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
        });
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
            };
        }
    };
    let transcript = transcript_path(&report.task_dir);
    let (status, message, answer) = match report.outcome {
        Outcome::Completed { answer } => {
            (Status::Completed, "업무를 마쳤습니다.".to_owned(), Some(answer))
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
    TaskEvent::Finished { status, message, answer, transcript }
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
fn write_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)
}

/// Loads saved tasks, oldest first. Tasks that were still running are
/// marked interrupted.
fn load_saved(workspaces: &Path) -> Vec<Arc<TaskEntry>> {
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
            let interrupted = snapshot.task.status.is_active();
            if interrupted {
                snapshot.task.status = Status::Interrupted;
                snapshot.events.push(TaskEvent::Finished {
                    status: Status::Interrupted,
                    message: RESTART_MESSAGE.to_owned(),
                    answer: None,
                    transcript: transcript_path(&dir),
                });
            }
            let entry = TaskEntry::new(snapshot, dir);
            if interrupted {
                entry.save();
            }
            entry
        })
        .collect()
}

fn upload_error(error: UploadError) -> TaskError {
    match error {
        UploadError::Io(_) => TaskError::Unavailable(error.message()),
        other => TaskError::BadRequest(other.message()),
    }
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
