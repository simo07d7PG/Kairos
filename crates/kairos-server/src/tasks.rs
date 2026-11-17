//! Runs agent tasks in the background for the web UI.
//!
//! Each task keeps a log of its events so a page opened late (or
//! reloaded) can replay everything before following live updates.
//! Approvals and questions wait on a channel until the user answers in the
//! browser or the task is stopped.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use kairos_core::{
    DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Host, Outcome, Settings, Task},
    config::ShellApproval,
    toolbox::Toolbox,
};
use kairos_llm::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};

/// Builds a Claude client for a new task, or explains why it cannot.
pub type ClientFactory = Arc<dyn Fn() -> Result<Client, String> + Send + Sync>;

const EVENT_BUFFER: usize = 4096;
const MAX_PROMPT_CHARS: usize = 50_000;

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
}

impl Status {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::WaitingApproval | Self::WaitingAnswer)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskEvent {
    TurnStarted { turn: u32 },
    BlockStarted { kind: String },
    Text { text: String },
    Thinking { text: String },
    Retrying { attempt: u32 },
    ToolStarted { name: String, summary: String },
    ToolFinished { ok: bool, output: String },
    TurnFinished { cost_usd: f64 },
    ServerTool { name: String },
    Waiting { reason: String },
    ApprovalRequested { id: u64, action: String, reasons: Vec<String> },
    ApprovalResolved { id: u64, approved: bool },
    QuestionAsked { id: u64, question: String },
    QuestionAnswered { id: u64, answer: Option<String> },
    Finished { status: Status, message: String, answer: Option<String>, transcript: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskSummary {
    pub id: String,
    pub prompt: String,
    pub workdir: String,
    pub status: Status,
    pub created_at: String,
    pub turns: u32,
    pub cost_usd: f64,
    pub ask_every_command: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskSnapshot {
    pub task: TaskSummary,
    pub events: Vec<TaskEvent>,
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
    pending: Option<Pending>,
    abort: Option<tokio::task::AbortHandle>,
}

struct TaskEntry {
    state: Mutex<TaskState>,
    events: broadcast::Sender<TaskEvent>,
    next_request: AtomicU64,
}

impl TaskEntry {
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
            TaskEvent::ApprovalResolved { .. } | TaskEvent::QuestionAnswered { .. } => {
                summary.status = Status::Running
            }
            TaskEvent::Finished { status, .. } => summary.status = *status,
            _ => {}
        }

        // Merge streaming deltas so the stored log stays compact.
        match (state.log.last_mut(), &event) {
            (Some(TaskEvent::Text { text }), TaskEvent::Text { text: more })
            | (Some(TaskEvent::Thinking { text }), TaskEvent::Thinking { text: more }) => {
                text.push_str(more)
            }
            _ => state.log.push(event.clone()),
        }
        let _ = self.events.send(event);
    }

    fn snapshot(&self) -> TaskSnapshot {
        let state = self.lock();
        TaskSnapshot { task: state.summary.clone(), events: state.log.clone() }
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
    Conflict(String),
    Unavailable(String),
}

pub struct NewTask {
    pub prompt: String,
    pub workdir: Option<PathBuf>,
    pub ask_every_command: bool,
}

pub struct TaskManager {
    settings: Settings,
    toolbox: Arc<Toolbox>,
    dirs: DataDirs,
    default_workdir: PathBuf,
    client: ClientFactory,
    tasks: Mutex<Vec<Arc<TaskEntry>>>,
}

impl TaskManager {
    pub fn new(
        settings: Settings,
        toolbox: Toolbox,
        dirs: DataDirs,
        default_workdir: PathBuf,
        client: ClientFactory,
    ) -> Self {
        Self {
            settings,
            toolbox: Arc::new(toolbox),
            dirs,
            default_workdir,
            client,
            tasks: Mutex::default(),
        }
    }

    pub fn toolbox(&self) -> &Toolbox {
        &self.toolbox
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn default_workdir(&self) -> &PathBuf {
        &self.default_workdir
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
        let snapshot = TaskSnapshot { task: state.summary.clone(), events: state.log.clone() };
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
        let client = (self.client)().map_err(TaskError::Unavailable)?;

        let mut settings = self.settings.clone();
        if request.ask_every_command {
            settings.shell_approval = ShellApproval::Ask;
        }
        let now = chrono::Local::now();
        let summary = TaskSummary {
            id: format!("{}-{:04}", now.format("%Y%m%d-%H%M%S"), self.tasks().len() + 1),
            prompt: prompt.clone(),
            workdir: workdir.display().to_string(),
            status: Status::Running,
            created_at: now.to_rfc3339(),
            turns: 0,
            cost_usd: 0.0,
            ask_every_command: request.ask_every_command,
        };
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let entry = Arc::new(TaskEntry {
            state: Mutex::new(TaskState {
                summary: summary.clone(),
                log: Vec::new(),
                pending: None,
                abort: None,
            }),
            events,
            next_request: AtomicU64::new(0),
        });

        let dirs = self.dirs.clone();
        let toolbox = self.toolbox.clone();
        let task_entry = entry.clone();
        let handle = tokio::spawn(async move {
            let host = WebHost { entry: task_entry.clone() };
            let result = agent::run(
                &client,
                &settings,
                &toolbox,
                &host,
                &dirs,
                Task { prompt: &prompt, workdir: &workdir },
            )
            .await;
            task_entry.push(finished_event(result));
        });
        entry.lock().abort = Some(handle.abort_handle());
        self.tasks().push(entry);
        tracing::info!(id = %summary.id, "task started");
        Ok(summary)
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
        }
        entry.push(TaskEvent::Finished {
            status: Status::Stopped,
            message: "사용자가 중단했습니다.".to_owned(),
            answer: None,
            transcript: None,
        });
        tracing::info!(%id, "task stopped");
        Ok(())
    }

    /// Stops every running task, e.g. when the server shuts down.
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
            let _ = self.stop(&id);
        }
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
    let transcript = Some(report.task_dir.join("transcript.json").display().to_string());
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

/// Removes the `\\?\` prefix `canonicalize` adds on Windows.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}
