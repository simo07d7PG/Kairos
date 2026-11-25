//! The agent loop: sends the task to Claude, runs the tools it asks for,
//! and repeats until the task is done, a limit is reached, or the model
//! declines.
//!
//! The conversation is append-only: every assistant turn is sent back
//! exactly as received (thinking blocks included), which keeps the prompt
//! cache warm and satisfies the API's check that earlier turns are
//! unchanged. The one exception is old images, which are replaced in
//! batches once too many pile up (see `images`).

mod delegate;
mod images;
mod media;
mod notice;
mod plan;
mod report;
mod screens;
pub mod title;
mod tools;

pub use delegate::{HELPERS_DIR, HelperEvent, HelperRef, HelperStatus};
pub use plan::{PlanStatus, PlanStep};
pub use report::{Mismatch, MismatchKind, ReportStatus, WorkReport, edited_paths};
pub use screens::{DIR as SCREENS_DIR, MAX_KEPT as MAX_SCREENS};
pub use tools::builtin_tool_names;

use std::{
    collections::BTreeMap,
    fs,
    future::Future,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use kairos_llm::{
    Block, Client, LlmError, Message, MessageRequest, StreamEvent,
    models::{self, Model, Shape},
    pricing,
};
use kairos_tools::{editor, shell, skills::Skills};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    clock::{self, Presence},
    config::{
        ApprovalCategory, ClassifierMode, Config, DataDirs, DesktopApproval, Effort, IsolationMode,
        IsolationNetwork, McpApproval, MemoryApproval, ShellApproval,
    },
    prompt::{self, Environment},
    rules::{RuleOffer, RuleSpec},
    toolbox::Toolbox,
    usage::Ledger,
};

/// Everything the loop needs from the configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub model: String,
    pub effort: Effort,
    pub max_tokens: u32,
    pub max_turns: u32,
    pub refusal_fallback: bool,
    pub shell_timeout: Duration,
    pub shell_approval: ShellApproval,
    pub require_approval: Vec<ApprovalCategory>,
    pub per_task_usd: f64,
    pub daily_usd: f64,
    pub desktop_approval: DesktopApproval,
    pub sensitive_windows: Vec<String>,
    /// Approval mode per configured MCP server.
    pub mcp_approval: BTreeMap<String, McpApproval>,
    /// Approval mode for servers not in `mcp_approval` (the Windows registry).
    pub mcp_default_approval: McpApproval,
    pub mcp_timeout: Duration,
    /// Input tokens that trigger server-side compaction; 0 is off.
    pub compact_at_tokens: u32,
    /// Most images kept in the history; older ones are replaced in batches.
    pub max_images: usize,
    /// When memory writes need approval.
    pub memory_approval: MemoryApproval,
    /// Cheap model for side requests such as titles.
    pub small_model: String,
    /// Whether new conversations get a generated title.
    pub auto_title: bool,
    pub agents: AgentSettings,
    /// How shell commands are reviewed, protected and contained.
    pub security: SecuritySettings,
}

/// The safety settings a run starts with.
#[derive(Debug, Clone, PartialEq)]
pub struct SecuritySettings {
    pub classifier: ClassifierMode,
    pub protect_state: bool,
    pub tamper_check: bool,
    pub isolation: IsolationMode,
    pub isolation_network: IsolationNetwork,
    pub isolation_hosts: Vec<String>,
}

impl SecuritySettings {
    pub fn from_config(config: &Config) -> Self {
        let policy = &config.policy;
        Self {
            classifier: policy.classifier,
            protect_state: policy.protect_state,
            tamper_check: policy.tamper_check,
            isolation: policy.isolation,
            isolation_network: policy.isolation_network,
            isolation_hosts: policy.isolation_hosts.clone(),
        }
    }
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self::from_config(&Config::default())
    }
}

/// Limits and choices for helper agents (`delegate`).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentSettings {
    /// Helpers that run at the same time.
    pub max_parallel: usize,
    /// Helpers one run may start in total.
    pub max_per_task: usize,
    /// Most turns one helper may take.
    pub max_turns: u32,
    /// Model for helpers; the task's own when unset.
    pub model: Option<String>,
    /// Effort for helpers; the task's own when unset.
    pub effort: Option<Effort>,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self { max_parallel: 3, max_per_task: 8, max_turns: 25, model: None, effort: None }
    }
}

impl Settings {
    pub fn from_config(config: &Config) -> Self {
        Self {
            model: config.llm.model.clone(),
            effort: config.llm.effort,
            max_tokens: config.llm.max_tokens,
            max_turns: config.llm.max_turns,
            refusal_fallback: config.llm.refusal_fallback,
            shell_timeout: Duration::from_secs(config.tools.shell_timeout_secs),
            shell_approval: config.policy.shell,
            require_approval: config.policy.require_approval.clone(),
            per_task_usd: config.budget.per_task_usd,
            daily_usd: config.budget.daily_usd,
            desktop_approval: config.policy.desktop,
            sensitive_windows: config.policy.sensitive_windows.clone(),
            mcp_approval: config.mcp.servers.iter().map(|s| (s.name.clone(), s.approval)).collect(),
            mcp_default_approval: config.mcp.windows_registry_approval,
            mcp_timeout: Duration::from_secs(config.tools.mcp_timeout_secs),
            compact_at_tokens: config.llm.compact_at_tokens,
            max_images: config.tools.max_images,
            memory_approval: config.policy.memory,
            small_model: config.llm.small_model.clone(),
            auto_title: config.llm.auto_title,
            agents: AgentSettings {
                max_parallel: config.agents.max_parallel as usize,
                max_per_task: config.agents.max_per_task as usize,
                max_turns: config.agents.max_turns,
                model: Some(config.agents.model.trim().to_owned()).filter(|m| !m.is_empty()),
                effort: config.agents.effort_override(),
            },
            security: SecuritySettings::from_config(config),
        }
    }
}

/// An action waiting for the user's yes or no.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// What will happen, e.g. `Run in bash: rm -rf build`.
    pub action: String,
    /// Why approval is needed, e.g. `delete`.
    pub reasons: Vec<String>,
    /// A rule the user may choose to remember with this approval, when a
    /// narrow and safe one exists.
    pub offer: Option<RuleOffer>,
}

/// The user's answer to an [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Deny,
    /// This action only.
    Allow,
    /// This action, and the same kind (the request's offer) for the rest of the conversation.
    AllowForTask,
    /// This action, and the same kind from now on, stored as a rule.
    AllowAlways,
}

/// How an action was covered without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleScope {
    /// Chosen earlier in this conversation.
    Task,
    /// A stored rule.
    Saved,
}

/// Progress reported to whoever is watching the task.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent<'a> {
    TurnStarted {
        turn: u32,
    },
    /// A content block started streaming (`text`, `thinking`, `tool_use`, ...).
    BlockStarted {
        kind: &'a str,
    },
    Text(&'a str),
    Thinking(&'a str),
    /// The request is being sent again after a transient failure.
    Retrying {
        attempt: u32,
    },
    ToolStarted {
        name: &'a str,
        summary: &'a str,
    },
    ToolFinished {
        ok: bool,
        output: &'a str,
    },
    TurnFinished {
        cost_usd: f64,
        /// What this request used, cache reads and writes included.
        usage: kairos_llm::Usage,
    },
    /// A tool that runs on Anthropic's servers (e.g. `web_search`) started.
    ServerTool {
        name: &'a str,
    },
    /// The task is waiting, e.g. for the user to stop typing.
    Waiting {
        reason: &'a str,
    },
    /// A screenshot Claude took was saved as `file` in the task's screens folder.
    Screenshot {
        file: &'a str,
        path: &'a Path,
        /// Older screenshots deleted to stay within the per-task cap.
        dropped: usize,
    },
    /// Claude replaced its plan checklist.
    Plan {
        steps: &'a [PlanStep],
    },
    /// An action that needs approval went ahead because a rule covers it.
    AutoApproved {
        action: &'a str,
        rule: &'a RuleSpec,
        scope: RuleScope,
    },
    /// Claude sent the user a note with the `notify` tool. The text is already
    /// cleaned and capped; it is data from the model, not an instruction.
    Notice {
        title: &'a str,
        body: &'a str,
    },
    /// Claude added a follow-up to the backlog with `backlog_add`.
    BacklogAdded {
        id: &'a str,
        title: &'a str,
    },
    /// A file that grants power (rules, schedules, watchers, config, skills,
    /// memory) changed during the run without Kairos or the user having written
    /// it. Kairos stops trusting it until the user decides.
    Tamper {
        id: u64,
        /// `rules`, `schedules`, `watchers`, `config`, `skills` or `memory`.
        kind: &'a str,
        /// The files that differ, relative to the folder (empty for a single file).
        files: &'a [String],
        /// The earlier copy is kept, so the change can be undone.
        can_restore: bool,
    },
    /// Progress of a helper started with `delegate`. `id` counts from 1 within one call.
    Helper {
        id: u32,
        event: HelperEvent<'a>,
    },
}

/// How a run relates to the user, which decides what it may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunMode {
    /// Started by the user, or by a schedule the user made.
    #[default]
    Normal,
    /// Started by the heartbeat on its own. Stored "always allow" rules do not
    /// apply, screen control is off, and nothing that needs approval goes ahead
    /// without the user.
    SelfStarted,
    /// A watcher's quiet check: read-only tools only.
    ReadOnly,
}

/// The user's side of a task: shows progress, approves actions and answers
/// questions. The CLI implements it on the terminal; the web UI will
/// implement it over HTTP.
pub trait Host: Sync {
    fn event(&self, event: AgentEvent<'_>);

    /// Returns whether the user allows the action.
    fn approve(&self, request: &ApprovalRequest) -> impl Future<Output = bool> + Send;

    /// Like [`Host::approve`], with the choice to remember the decision. Hosts
    /// that can only say yes or no need not change this.
    fn decide(&self, request: &ApprovalRequest) -> impl Future<Output = Decision> + Send {
        async move { if self.approve(request).await { Decision::Allow } else { Decision::Deny } }
    }

    /// Like [`Host::decide`], for an action a helper wants to take. Hosts that
    /// show who is asking override it; the default puts the helper's name in front.
    fn decide_for_helper(
        &self,
        helper: &HelperRef,
        request: &ApprovalRequest,
    ) -> impl Future<Output = Decision> + Send {
        async move {
            let mut labelled = request.clone();
            labelled.action = format!("[{}] {}", helper.label(), request.action);
            self.decide(&labelled).await
        }
    }

    /// Rules chosen earlier in this conversation (before this run).
    fn task_rules(&self) -> Vec<RuleSpec> {
        Vec::new()
    }

    /// Called when the user chose to allow a kind of action for the rest of
    /// the conversation, so a later run can start with it.
    fn remember_for_task(&self, _rule: &RuleSpec) {}

    /// Returns the user's answer, or `None` when nobody can answer.
    fn ask(&self, question: &str) -> impl Future<Output = Option<String>> + Send;

    /// Messages the user sent while the task was running. The loop asks at
    /// safe points (before a request to Claude) and adds what it gets to the
    /// conversation, so a host hands each message over once. Hosts without a
    /// way to send messages mid-task return none.
    fn take_user_messages(&self) -> Vec<UserMessage> {
        Vec::new()
    }

    /// The task started (`true`) or stopped (`false`) using the screen. Reported
    /// once per start; a task that ends or is aborted while holding the screen
    /// reports the stop. Hosts that show no indicator ignore it.
    fn screen_use(&self, _active: bool) {}
}

/// A message the user sent to a running task.
#[derive(Debug, Clone, PartialEq)]
pub struct UserMessage {
    /// The text first, then anything attached to it.
    pub content: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetScope {
    Task,
    Day,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    /// The model finished and, where it changed things, reported `done` with nothing in the
    /// way. `answer` is its final message.
    Completed { answer: String },
    /// It reported part of the work done, or said `done` with work still listed as pending.
    Partial { answer: String },
    /// It reported that it could not go on.
    Blocked { answer: String },
    /// The run ended in a way that does not show the work was done: no report after a turn
    /// that changed things, a question left open, a full context window, an early stop, or a
    /// report the checks contradict. The owner has to look.
    NeedsConfirmation { answer: String, reason: ConfirmReason },
    /// Safety classifiers or the model declined the task.
    Refused { category: Option<String>, answer: String },
    /// A spending limit was reached before the task finished.
    BudgetExceeded { scope: BudgetScope, spent_usd: f64, limit_usd: f64 },
    /// The task used every turn it was allowed.
    TurnLimit { turns: u32 },
    /// The user stopped the task, e.g. with the emergency shortcut.
    Stopped { reason: String },
}

/// Why a run needs the owner's confirmation instead of counting as finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfirmReason {
    /// Things were changed, and no `report` came even after a reminder.
    NoReport,
    /// The report says done but a check contradicts it (a listed file is missing).
    Mismatch,
    /// The last message is a question to the owner.
    Question,
    /// The context window filled up.
    ContextWindow,
    /// The model stopped for a reason that is not a normal end of turn.
    EarlyStop { stop_reason: String },
    /// The model ended without saying anything.
    Empty,
}

impl ConfirmReason {
    /// A short code for events and stored task files.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoReport => "no_report",
            Self::Mismatch => "mismatch",
            Self::Question => "question",
            Self::ContextWindow => "context_window",
            Self::EarlyStop { .. } => "early_stop",
            Self::Empty => "empty",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub outcome: Outcome,
    /// What the run reported about its work, after the harness checked it.
    pub work: Option<WorkReport>,
    pub turns: u32,
    pub cost_usd: f64,
    /// Holds `transcript.json` and backups of edited files.
    pub task_dir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error("the model {0} cannot be used: Kairos does not build the thinking request it needs")]
    UnsupportedModel(String),
    #[error("cannot create task directory {path}: {source}")]
    TaskDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

pub struct Task<'a> {
    pub prompt: &'a str,
    pub workdir: &'a Path,
    /// Name of the task directory under `workspaces`; a timestamp when unset.
    pub id: Option<&'a str>,
    /// Continue an earlier run of this task instead of starting fresh.
    pub resume: Option<Resume>,
    /// Extra content (attachment notes, images) added to the first user
    /// message of a fresh task. Ignored when resuming; use
    /// [`Resume::with_follow_up_content`] there.
    pub extra: Vec<Block>,
    /// Instructions the user wrote for the project this task belongs to.
    /// Part of the system prompt, so only read when the task starts.
    pub project_instructions: Option<&'a str>,
    /// What the run may do; only read when the task starts or resumes.
    pub mode: RunMode,
}

impl<'a> Task<'a> {
    pub fn new(prompt: &'a str, workdir: &'a Path) -> Self {
        Self {
            prompt,
            workdir,
            id: None,
            resume: None,
            extra: Vec::new(),
            project_instructions: None,
            mode: RunMode::Normal,
        }
    }
}

/// What an interrupted task left behind, read from its transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct Resume {
    pub messages: Vec<Message>,
    /// The system prompt the task started with, reused so earlier turns
    /// stay valid for the prompt cache and preserved thinking.
    pub system: Option<String>,
    pub turns: u32,
    pub cost_usd: f64,
    pub started_at: Option<String>,
    /// A new instruction from the user. It continues the conversation as
    /// a new user turn, in place of the note that the task was interrupted.
    pub follow_up: Option<String>,
    /// Blocks sent with the follow-up, after its text (attachments).
    pub follow_up_content: Vec<Block>,
}

impl Resume {
    /// Continues with a new user message, which works for any ended task.
    #[must_use]
    pub fn with_follow_up(mut self, text: impl Into<String>) -> Self {
        self.follow_up = Some(text.into());
        self
    }

    /// Adds blocks, such as attachment notes and images, to the follow-up.
    #[must_use]
    pub fn with_follow_up_content(mut self, content: Vec<Block>) -> Self {
        self.follow_up_content = content;
        self
    }
}

/// Stored record of a task: `transcript.json` in its directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub task: String,
    pub model: String,
    pub workdir: String,
    pub started_at: String,
    pub turns: u32,
    pub cost_usd: f64,
    /// Absent while the task runs (or if it was interrupted).
    #[serde(default, deserialize_with = "lenient_outcome")]
    pub outcome: Option<Outcome>,
    #[serde(default)]
    pub system: Option<String>,
    pub messages: Vec<Message>,
}

impl Transcript {
    pub const FILE: &'static str = "transcript.json";

    pub fn load(task_dir: &Path) -> Result<Self, String> {
        Self::load_file(&task_dir.join(Self::FILE))
    }

    /// Reads a transcript from `path`, such as a helper's in the task's `helpers` folder.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        let text =
            fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("cannot parse {}: {e}", path.display()))
    }

    /// Input for continuing this task.
    pub fn into_resume(self) -> Resume {
        let mut messages = self.messages;
        // A refused turn holds only what the model declined to say; the
        // follow-up replaces it, so the refusal is not sent back.
        if matches!(self.outcome, Some(Outcome::Refused { .. }))
            && messages.last().is_some_and(|m| m.role == kairos_llm::Role::Assistant)
        {
            messages.pop();
        }
        Resume {
            messages,
            system: self.system,
            turns: self.turns,
            cost_usd: self.cost_usd,
            started_at: Some(self.started_at),
            follow_up: None,
            follow_up_content: Vec::new(),
        }
    }
}

/// The user's last typed message, taken out of a conversation so it can be
/// run again as it was or with new text.
#[derive(Debug, Clone, PartialEq)]
pub struct Rewound {
    /// The conversation before that message, ready to continue with its text.
    pub resume: Resume,
    /// The text of the message that was taken out (before any edit).
    pub text: String,
    /// It was the task's first prompt.
    pub first: bool,
}

impl Transcript {
    /// Truncates the conversation to just before the user's last message and
    /// sets up continuing with `edited` (or the same text when `None`) and the
    /// attachments the message carried. Tool results that shared the message
    /// stay, so every earlier tool call keeps its answer. Cost and turns so far
    /// are kept. `None` when the user has not written anything.
    pub fn rewind_last_turn(self, edited: Option<&str>) -> Option<Rewound> {
        let (index, text_at) = self.messages.iter().enumerate().rev().find_map(|(index, m)| {
            if m.role != kairos_llm::Role::User {
                return None;
            }
            let at = m.content.iter().position(|b| b.as_text().is_some_and(is_user_text))?;
            Some((index, at))
        })?;
        let mut messages = self.messages;
        let last = messages.split_off(index).into_iter().next()?;
        let text = last.content[text_at].as_text().unwrap_or_default().to_owned();
        let mut results = Vec::new();
        let mut rest = Vec::new();
        for (at, block) in last.content.into_iter().enumerate() {
            if block.kind() == "tool_result" {
                results.push(block);
            } else if at > text_at && !block.as_text().is_some_and(is_synthetic_text) {
                rest.push(block);
            }
        }
        if !results.is_empty() {
            messages.push(Message::user(results));
        }
        let resume = Resume {
            messages,
            system: self.system,
            turns: self.turns,
            cost_usd: self.cost_usd,
            started_at: Some(self.started_at),
            follow_up: Some(edited.unwrap_or(&text).to_owned()),
            follow_up_content: rest,
        };
        Some(Rewound { resume, text, first: index == 0 })
    }
}

fn is_synthetic_text(text: &str) -> bool {
    text == RESUMED_NOTE
        || text.starts_with(CUT_OFF_NOTE)
        || text.starts_with(HARNESS_PREFIX)
        || clock::is_note(text)
}

/// Text the user wrote, as opposed to the notes the loop adds itself.
fn is_user_text(text: &str) -> bool {
    !is_synthetic_text(text)
}

/// Older transcripts stored the outcome as debug text; treat those (and
/// anything unreadable) as unknown rather than failing to load.
fn lenient_outcome<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Outcome>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Serialize)]
struct TranscriptRef<'a> {
    task: &'a str,
    model: &'a str,
    workdir: String,
    started_at: &'a str,
    turns: u32,
    cost_usd: f64,
    outcome: Option<&'a Outcome>,
    system: &'a str,
    messages: &'a [Message],
}

/// Starts the note added when a reply hit the output limit.
const CUT_OFF_NOTE: &str = "Your previous response was cut off at the output limit.";

/// Starts the notes the loop adds to the conversation on its own.
const HARNESS_PREFIX: &str = "[Kairos]";

/// Sent once when a run that changed things ends without a report.
const REPORT_NUDGE: &str = "[Kairos] You ended your turn after using tools that can change things, \
but you have not called `report`. Call it now: what you did, the evidence, what you did not verify, \
what is pending and the files you changed. Then close with one short message.";

const RESUMED_NOTE: &str = "This task was interrupted (for example by a restart) and has now been resumed. \
Things may have changed in the meantime, so check the current state before you continue.";

/// Makes a stored conversation ready to continue: answers tool calls that
/// never ran, then adds the user's follow-up, or a note that the task was
/// interrupted when there is none.
fn prepare_resume(
    mut messages: Vec<Message>,
    follow_up: Option<&str>,
    extra: Vec<Block>,
) -> Vec<Message> {
    let closing = follow_up.unwrap_or(RESUMED_NOTE);
    // A clock note with nothing after it (its reply was dropped) cannot stay: a system
    // message must be followed by an assistant turn. The next request adds a fresh one.
    while messages.last().is_some_and(|m| m.role == kairos_llm::Role::System) {
        messages.pop();
    }
    let pending: Option<Vec<Block>> =
        messages.last().filter(|m| m.role == kairos_llm::Role::Assistant).map(|last| {
            last.content
                .iter()
                .filter_map(Block::as_tool_use)
                .map(|tool| {
                    let result = Block::tool_result(
                        tool.id,
                        "Not run: the task was interrupted before this call finished.",
                        true,
                    );
                    match tool.toolset {
                        Some(toolset) => result.with("toolset_name", toolset),
                        None => result,
                    }
                })
                .collect()
        });
    match pending {
        Some(mut content) => {
            content.push(Block::text(closing));
            content.extend(extra);
            messages.push(Message::user(content));
        }
        None => match messages.last_mut() {
            Some(last) if last.role == kairos_llm::Role::User => {
                last.content.push(Block::text(closing));
                last.content.extend(extra);
            }
            _ => {
                let mut content = vec![Block::text(closing)];
                content.extend(extra);
                messages.push(Message::user(content));
            }
        },
    }
    messages
}

/// Reports the end of screen use however the run ends, including when it is
/// dropped because the task was stopped.
struct ScreenEnd<'a, H: Host> {
    host: &'a H,
    in_use: &'a AtomicBool,
}

impl<H: Host> Drop for ScreenEnd<'_, H> {
    fn drop(&mut self) {
        if self.in_use.swap(false, Ordering::AcqRel) {
            self.host.screen_use(false);
        }
    }
}

/// Runs one task to completion.
pub async fn run<H: Host>(
    client: &Client,
    settings: &Settings,
    toolbox: &Toolbox,
    host: &H,
    dirs: &DataDirs,
    mut task: Task<'_>,
) -> Result<Report, AgentError> {
    let model = models::find(&settings.model);
    if !model.serves() {
        return Err(AgentError::UnsupportedModel(settings.model.clone()));
    }
    let started = chrono::Local::now();
    let run_start = std::time::SystemTime::now();
    let id = task.id.map_or_else(|| started.format("%Y%m%d-%H%M%S-%3f").to_string(), str::to_owned);
    let task_dir = dirs.workspaces.join(&id);
    let resume = task.resume.take();
    let resumed = resume.is_some();
    fs::create_dir_all(&task_dir)
        .map_err(|source| AgentError::TaskDir { path: task_dir.clone(), source })?;
    let started_at =
        resume.as_ref().and_then(|r| r.started_at.clone()).unwrap_or_else(|| started.to_rfc3339());

    let ledger = Ledger::new(dirs.usage.clone());
    let spent_before = ledger.today();
    let report = |outcome, turns, cost_usd, work| Report {
        outcome,
        work,
        turns,
        cost_usd,
        task_dir: task_dir.clone(),
    };
    if spent_before >= settings.daily_usd {
        let outcome = Outcome::BudgetExceeded {
            scope: BudgetScope::Day,
            spent_usd: spent_before,
            limit_usd: settings.daily_usd,
        };
        return Ok(report(outcome, 0, 0.0, None));
    }

    let offered = tools::offered(settings, toolbox, task.mode);
    // Taken once: what is connected, or switched off, while the task runs does not change it.
    let mcp_snapshot = toolbox.mcp.as_ref().map(|connections| connections.snapshot());
    let mcp_servers: Vec<String> =
        mcp_snapshot.as_ref().map(|snapshot| snapshot.server_names()).unwrap_or_default();
    let (stored_system, mut messages, prior_turns, mut cost_usd) = match resume {
        Some(resume) => {
            let messages = prepare_resume(
                resume.messages,
                resume.follow_up.as_deref(),
                resume.follow_up_content,
            );
            (resume.system, messages, resume.turns, resume.cost_usd)
        }
        None => {
            let mut content = vec![Block::text(task.prompt)];
            content.append(&mut task.extra);
            (None, vec![Message::user(content)], 0, 0.0)
        }
    };
    // Read when the prompt is built, so it stays the same for the whole task.
    let base_prompt = |desktop: bool, delegate: bool, helper: bool| {
        // A skill that changed without Kairos or the user writing it is left out until confirmed.
        let saved_skills =
            toolbox.skills.as_ref().filter(|_| offered.skills && !helper).map(|root| {
                let changed = kairos_tools::trust::changed_files(root);
                let mut skills = Skills::new(root.clone()).list();
                skills.retain(|skill| {
                    !changed.iter().any(|file| file.split('/').next() == Some(skill.name.as_str()))
                });
                skills
            });
        prompt::system_prompt(&Environment {
            os: os_name(),
            shell: shell::shell_name(),
            workdir: task.workdir,
            desktop,
            web: offered.web,
            mcp_servers: &mcp_servers,
            tool_search: mcp_snapshot.as_ref().is_some_and(|snapshot| {
                tools::use_tool_search(settings, snapshot, snapshot.tools().len())
            }),
            wsl: toolbox.wsl.as_ref().filter(|_| offered.wsl).map(|wsl| wsl.distro.as_str()),
            // A helper's memory and skills are read-only, so the prompt does not ask it to write.
            memory: offered.memory && !helper,
            skills: saved_skills.as_deref(),
            project_instructions: task.project_instructions,
            delegate,
            helper,
        })
    };
    let system = stored_system.unwrap_or_else(|| {
        let mut text = base_prompt(offered.desktop, offered.delegate, false);
        text.push_str(&prompt::proactive_section(
            task.mode,
            offered.proactive,
            offered.schedule_tools,
        ));
        text
    });
    let tool_definitions =
        tools::definitions(settings, &model, toolbox, offered, task.mode, mcp_snapshot.as_ref());
    let mut protected = vec![dirs.root.clone()];
    if let Some(config_dir) = crate::config::path_from_env()
        .or_else(crate::config::default_config_path)
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        protected.push(config_dir);
    }
    // Protecting Kairos's own state: what is watched, and what commands must not reach.
    let config_file = crate::security::config_file();
    let watched = crate::security::register(dirs, config_file.as_deref());
    // With nothing else running, a change since the last run is the user's own edit.
    let (_task_guard, adopted) = kairos_tools::trust::task_started_adopting(&watched);
    for change in adopted {
        crate::security::record(
            &dirs.root,
            &crate::security::LogEntry::new("edited", change.kind, &change.files, None, None),
        );
    }
    let safety = tools::Safety {
        guard: crate::policy::Protected::new(&dirs.root, config_file.as_deref()),
        run_start: std::time::SystemTime::now(),
        watched,
    };
    let editor = editor::Editor::new(task.workdir.to_path_buf(), Some(task_dir.join("backups")));
    // Declared before the task state, so the stop is reported after the screen lock is released.
    let screen_in_use = AtomicBool::new(false);
    let _screen_end = ScreenEnd { host, in_use: &screen_in_use };
    let ctx = tools::Context {
        screen_in_use: &screen_in_use,
        settings,
        toolbox,
        mcp: mcp_snapshot.as_ref(),
        host,
        editor: &editor,
        workdir: task.workdir,
        task_id: &id,
        screens_dir: task_dir.join(SCREENS_DIR),
        stop_baseline: toolbox.desktop.as_ref().map_or(0, |d| d.stop_presses()),
        rules: crate::rules::RuleStore::new(&dirs.root),
        protected,
        mode: task.mode,
        data_root: dirs.root.clone(),
        is_helper: false,
        safety,
    };
    let mut state =
        tools::TaskState::new(screens::next_number(&ctx.screens_dir), host.task_rules());
    // A resumed task counts what it read before the interruption.
    if tools::has_outside_content(&messages) {
        state.saw_outside_content();
    }
    // Once earlier turns have been edited (images replaced, or a resumed
    // task's tools changed), stale thinking blocks are dropped by the API
    // instead of failing the request.
    let mut relax_binding = resumed;
    relax_binding |= limit_images(&mut messages, settings);
    relax_binding |= limit_media(&mut messages, &mut state, settings);

    let save = |messages: &[Message], turns, cost_usd, outcome: Option<&Outcome>| {
        let transcript = TranscriptRef {
            task: task.prompt,
            model: &settings.model,
            workdir: task.workdir.display().to_string(),
            started_at: &started_at,
            turns,
            cost_usd,
            outcome,
            system: &system,
            messages,
        };
        let path = task_dir.join(Transcript::FILE);
        // Written whole to a temporary file and renamed, so a crash never
        // leaves a half-written transcript behind.
        let temporary = task_dir.join(format!("{}.tmp", Transcript::FILE));
        let written = serde_json::to_vec(&transcript)
            .map_err(std::io::Error::other)
            .and_then(|bytes| fs::write(&temporary, bytes))
            .and_then(|()| fs::rename(&temporary, &path));
        if let Err(error) = written {
            tracing::warn!(%error, path = %path.display(), "cannot save transcript");
        }
    };

    let finish_with =
        |messages: &[Message], turns, cost_usd, outcome: Outcome, work: Option<WorkReport>| {
            save(messages, turns, cost_usd, Some(&outcome));
            Ok(report(outcome, turns, cost_usd, work))
        };
    let finish = |messages: &[Message], turns, cost_usd, outcome: Outcome| {
        finish_with(messages, turns, cost_usd, outcome, None)
    };

    // A resumed task gets a fresh per-task budget; the daily one still holds.
    let cost_before = cost_usd;
    // What the whole run, helpers included, has spent; the limits are checked against it.
    let limits = delegate::Limits::new(settings, spent_before, cost_before);
    let delegation = offered.delegate.then(|| delegate::Delegation {
        client,
        ledger: &ledger,
        limits: &limits,
        task_dir: &task_dir,
        system: base_prompt(false, false, true),
        definitions: tools::definitions(
            &delegate::helper_settings(settings),
            &models::find(&delegate::helper_settings(settings).model),
            &delegate::helper_toolbox(toolbox),
            tools::Offered {
                desktop: false,
                delegate: false,
                helper: true,
                report: false,
                proactive: false,
                schedule_tools: false,
                ..offered
            },
            task.mode,
            mcp_snapshot.as_ref(),
        ),
    });
    let last_turn = prior_turns + settings.max_turns;
    let mut nudged = false;
    // Where this run's own messages start, for checking the files it changed.
    let run_from = messages.len().saturating_sub(1);
    for turn in prior_turns + 1..=last_turn {
        if let Some(reason) = ctx.stop_requested() {
            return finish(&messages, turn - 1, cost_usd, Outcome::Stopped { reason });
        }
        host.event(AgentEvent::TurnStarted { turn });
        // The current time joins the conversation here, after the cached prefix, and stays.
        let noted = clock::with_note(
            &messages,
            &clock::note_text(
                &toolbox.clock.now(),
                Presence { at_computer: toolbox.desktop.as_ref().map(|d| d.user_active()) },
            ),
            model.system_messages,
        );
        let request = build_request(
            settings,
            &model,
            &system,
            &tool_definitions,
            noted.as_ref().unwrap_or(&messages).clone(),
            relax_binding,
        );
        let response = client
            .stream(&request, &mut |event| match event {
                StreamEvent::BlockStart { kind: "server_tool_use", name } => {
                    host.event(AgentEvent::ServerTool { name: name.unwrap_or("server tool") })
                }
                StreamEvent::BlockStart { kind, .. } => {
                    host.event(AgentEvent::BlockStarted { kind })
                }
                StreamEvent::TextDelta(text) => host.event(AgentEvent::Text(text)),
                StreamEvent::ThinkingDelta(text) => host.event(AgentEvent::Thinking(text)),
                StreamEvent::Retrying { attempt } => host.event(AgentEvent::Retrying { attempt }),
            })
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                save(&messages, turn - 1, cost_usd, None);
                return Err(error.into());
            }
        };

        let turn_cost = pricing::estimate_cost(&settings.model, &response.usage);
        cost_usd += turn_cost;
        limits.add(turn_cost);
        if let Err(error) = ledger.add_for(&settings.model, turn_cost) {
            tracing::warn!(%error, "cannot record spending");
        }
        let history = response.content_for_history();
        if history.iter().any(|block| tools::is_outside_result(block.kind())) {
            state.saw_outside_content();
        }
        if !history.is_empty() {
            // Kept only now that the model answered it: a failed request leaves no trace.
            if let Some(noted) = noted {
                messages = noted;
            }
            messages.push(Message::assistant(history));
        }
        host.event(AgentEvent::TurnFinished { cost_usd, usage: response.usage() });
        save(&messages, turn, cost_usd, None);

        let stop_reason = response.stop_reason.as_deref().unwrap_or("");
        if stop_reason == "refusal" {
            let category = response
                .stop_details
                .as_ref()
                .and_then(|details| details.get("category"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            return finish(
                &messages,
                turn,
                cost_usd,
                Outcome::Refused { category, answer: response.answer_text() },
            );
        }
        if let Some(outcome) = limits.exceeded() {
            return finish(&messages, turn, cost_usd, outcome);
        }

        let tool_uses = response.tool_uses();
        let result_block = |tool: &kairos_llm::ToolUse<'_>, content: Value, is_error: bool| {
            let block = Block::tool_result_content(tool.id, content, is_error);
            match tool.toolset {
                Some(toolset) => block.with("toolset_name", toolset),
                None => block,
            }
        };
        match stop_reason {
            "tool_use" if !tool_uses.is_empty() => {
                let mut results = Vec::with_capacity(tool_uses.len());
                // What the history holds before this turn's tools add to it.
                state.media.measure(&messages);
                // Computer actions in one turn run in order; after a failure
                // the rest are skipped.
                let mut computer_failed = false;
                for tool in &tool_uses {
                    tools::track(&ctx, &mut state, tool);
                    let is_computer = tool.toolset == Some(tools::COMPUTER_TOOLSET);
                    let step = if let Some(raw) = response.invalid_tool_inputs.get(tool.id) {
                        tools::Step::Done {
                            content: Value::String(json!({ "INVALID_JSON": raw }).to_string()),
                            is_error: true,
                        }
                    } else if is_computer && computer_failed {
                        tools::Step::Done {
                            content: Value::String(tools::NOT_EXECUTED.to_owned()),
                            is_error: true,
                        }
                    } else if let Some(delegation) =
                        delegation.as_ref().filter(|_| tool.name == tools::DELEGATE_TOOL)
                    {
                        let step = tools::announced(
                            &ctx,
                            tool,
                            delegate::run(&ctx, delegation, &mut state, tool.input),
                        )
                        .await;
                        // Helpers spent money of their own; the run's total includes it.
                        cost_usd = limits.total();
                        step
                    } else {
                        tools::execute(&ctx, &mut state, tool).await
                    };
                    match step {
                        tools::Step::Stop(reason) => {
                            return finish(&messages, turn, cost_usd, Outcome::Stopped { reason });
                        }
                        tools::Step::Done { content, is_error } => {
                            computer_failed |= is_computer && is_error;
                            results.push(result_block(tool, content, is_error));
                        }
                    }
                }
                messages.push(Message::user(results));
                deliver_queued(host, &mut messages);
                // Helpers may have used up the budget while this turn's tools ran.
                if let Some(outcome) = limits.exceeded() {
                    return finish(&messages, turn, cost_usd, outcome);
                }
            }
            "max_tokens" => {
                let note = CUT_OFF_NOTE;
                if tool_uses.is_empty() {
                    messages.push(Message::user_text(format!(
                        "{note} Continue from where you stopped."
                    )));
                } else {
                    let skipped = format!(
                        "{note} This call did not run; send it again, splitting large content into smaller steps."
                    );
                    let results = tool_uses
                        .iter()
                        .map(|tool| result_block(tool, Value::String(skipped.clone()), true))
                        .collect();
                    messages.push(Message::user(results));
                }
                deliver_queued(host, &mut messages);
            }
            // The server paused a long turn; sending the history again resumes it.
            "pause_turn"
                if messages.last().is_some_and(|m| m.role == kairos_llm::Role::Assistant) => {}
            _ => {
                // A message that arrived while the model was answering gets its
                // answer in this run; on the last turn it becomes a follow-up.
                if turn == last_turn || !deliver_queued(host, &mut messages) {
                    let verdict = judge(
                        &response,
                        &mut state,
                        offered.report,
                        &Check {
                            workdir: task.workdir,
                            run_start,
                            messages: &messages[run_from.min(messages.len())..],
                        },
                        nudged || turn == last_turn,
                    );
                    match verdict {
                        None => {
                            nudged = true;
                            messages.push(Message::user_text(REPORT_NUDGE));
                        }
                        Some((outcome, work)) => {
                            return finish_with(&messages, turn, cost_usd, outcome, work);
                        }
                    }
                }
            }
        }
        relax_binding |= limit_images(&mut messages, settings);
        relax_binding |= limit_media(&mut messages, &mut state, settings);
        save(&messages, turn, cost_usd, None);
    }

    let turns = last_turn;
    finish(&messages, turns, cost_usd, Outcome::TurnLimit { turns })
}

/// The first request the agent would send on `model`, with every optional tool the model's row
/// claims (web search and fetch in the row's version, memory, the computer toolset, tool search
/// over one deferred tool) and compaction and refusal fallbacks on together. The live probes send
/// it, because a request can be refused for a combination no smaller probe has.
pub fn probe_request(model: &Model, prompt: &str) -> MessageRequest {
    let mut settings = Settings::from_config(&Config::default());
    settings.model = model.id.clone();
    settings.refusal_fallback = true;
    settings.compact_at_tokens = settings.compact_at_tokens.max(150_000);
    let toolbox =
        Toolbox { web: true, memory: Some(PathBuf::from("memories")), ..Toolbox::default() };
    let offered = tools::Offered {
        desktop: model.computer_toolset,
        ..tools::offered(&settings, &toolbox, RunMode::Normal)
    };
    let mut definitions =
        tools::definitions(&settings, model, &toolbox, offered, RunMode::Normal, None);
    if model.tool_search {
        definitions.push(tools::tool_search_definition());
        definitions.push(json!({
            "name": "mcp__probe__lookup",
            "description": "Look a word up in the probe's dictionary.",
            "input_schema": {"type": "object", "properties": {"word": {"type": "string"}}},
            "defer_loading": true,
        }));
    }
    let system = prompt::system_prompt(&Environment {
        os: os_name(),
        shell: shell::shell_name(),
        workdir: Path::new("."),
        desktop: offered.desktop,
        web: offered.web,
        mcp_servers: &[],
        tool_search: model.tool_search,
        wsl: None,
        memory: offered.memory,
        skills: None,
        project_instructions: None,
        delegate: offered.delegate,
        helper: false,
    });
    let messages = vec![Message::user_text(prompt)];
    let note = clock::note_text(&chrono::Local::now().fixed_offset(), Presence::default());
    let messages = clock::with_note(&messages, &note, model.system_messages).unwrap_or(messages);
    build_request(&settings, model, &system, &definitions, messages, false)
}

/// What the loop knows when it judges how a run ended.
struct Check<'a> {
    workdir: &'a Path,
    run_start: std::time::SystemTime,
    /// This run's messages.
    messages: &'a [Message],
}

/// Decides how a run that stopped without asking for a tool ended, or `None` to ask once more
/// for the report. Only a normal end of turn, with a report where things were changed, counts
/// as finished.
fn judge(
    response: &kairos_llm::Response,
    state: &mut tools::TaskState,
    report_offered: bool,
    check: &Check<'_>,
    final_chance: bool,
) -> Option<(Outcome, Option<WorkReport>)> {
    let answer = response.answer_text();
    let confirm =
        |answer: String, reason| Some((Outcome::NeedsConfirmation { answer, reason }, None));
    match response.stop_reason.as_deref().unwrap_or("") {
        "end_turn" => {}
        "model_context_window_exceeded" => return confirm(answer, ConfirmReason::ContextWindow),
        other => {
            return confirm(answer, ConfirmReason::EarlyStop { stop_reason: other.to_owned() });
        }
    }
    if let Some(mut work) = state.take_report() {
        work.check(
            check.workdir,
            check.run_start,
            &report::edited_paths(check.messages),
            state.changed_things(),
        );
        let answer = if answer.trim().is_empty() { work.did.clone() } else { answer };
        let outcome = match (work.status, work.effective_status()) {
            (ReportStatus::Done, _) if work.contradicted() => {
                Outcome::NeedsConfirmation { answer, reason: ConfirmReason::Mismatch }
            }
            // "Done" and then a question to the owner: the question is still open.
            (_, ReportStatus::Done) if asks_the_owner(&answer) => {
                Outcome::NeedsConfirmation { answer, reason: ConfirmReason::Question }
            }
            (_, ReportStatus::Done) => Outcome::Completed { answer },
            (_, ReportStatus::Partial) => Outcome::Partial { answer },
            (_, ReportStatus::Blocked) => Outcome::Blocked { answer },
        };
        return Some((outcome, Some(work)));
    }
    if report_offered && state.changed_things() {
        return if final_chance { confirm(answer, ConfirmReason::NoReport) } else { None };
    }
    if answer.trim().is_empty() {
        return confirm(answer, ConfirmReason::Empty);
    }
    if asks_the_owner(&answer) {
        return confirm(answer, ConfirmReason::Question);
    }
    Some((Outcome::Completed { answer }, None))
}

/// Whether a message ends by asking the owner something.
fn asks_the_owner(answer: &str) -> bool {
    let last = answer.trim_end().trim_end_matches(|c: char| {
        matches!(c, '"' | '\'' | ')' | '”' | '’' | '*' | '`') || c.is_whitespace()
    });
    last.ends_with(['?', '？']) || last.trim_end_matches(['.', '!', '~', ' ']).ends_with("까요")
}

/// Adds the messages the user queued to the conversation: to the user
/// message that carries the tool results, or as a new one. Returns whether
/// there were any.
fn deliver_queued<H: Host>(host: &H, messages: &mut Vec<Message>) -> bool {
    let mut content: Vec<Block> =
        host.take_user_messages().into_iter().flat_map(|message| message.content).collect();
    if content.is_empty() {
        return false;
    }
    match messages.last_mut() {
        Some(last) if last.role == kairos_llm::Role::User => last.content.append(&mut content),
        _ => messages.push(Message::user(content)),
    }
    true
}

/// Applies the image limit. Returns whether earlier turns changed.
fn limit_images(messages: &mut [Message], settings: &Settings) -> bool {
    let changed = images::limit(messages, settings.max_images);
    if changed.is_empty() {
        return false;
    }
    if models::find(&settings.model).preserved_thinking {
        images::drop_stale_thinking(messages, &changed);
    }
    true
}

/// Keeps the images and documents of the history within one request. Returns whether earlier
/// turns changed.
fn limit_media(
    messages: &mut [Message],
    state: &mut tools::TaskState,
    settings: &Settings,
) -> bool {
    let changed = media::limit(messages, &mut state.media);
    if changed.is_empty() {
        return false;
    }
    if models::find(&settings.model).preserved_thinking {
        images::drop_stale_thinking(messages, &changed);
    }
    true
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

fn build_request(
    settings: &Settings,
    model: &Model,
    system: &str,
    tools: &[Value],
    messages: Vec<Message>,
    relax_binding: bool,
) -> MessageRequest {
    let mut request = MessageRequest::new(&settings.model, settings.max_tokens, messages);
    request.system = vec![Block(json!({
        "type": "text",
        "text": system,
        "cache_control": {"type": "ephemeral"},
    }))];
    request.tools = tools.to_vec();
    request.cache_control = Some(json!({"type": "ephemeral"}));
    model.shape(
        &mut request,
        &Shape {
            effort: settings.effort.as_str(),
            compact_at_tokens: settings.compact_at_tokens,
            refusal_fallback: settings.refusal_fallback,
            relax_binding,
        },
    );
    request
}
