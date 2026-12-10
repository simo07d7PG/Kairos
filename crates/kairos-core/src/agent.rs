//! The agent loop: sends the conversation to Claude, runs the tools it asks for, and repeats
//! until the work is done, a limit is reached, or the model declines. It is the only loop:
//! the desk and the job lane both run it, with the same frozen system prompt and tools.
//!
//! The conversation is append-only: every assistant turn is sent back exactly as received
//! (thinking blocks included), which keeps the prompt cache warm and satisfies the API's check
//! that earlier turns are unchanged. The one exception is old images and documents, which are
//! replaced once too many pile up (see `images` and `media`).

mod effects;
mod images;
mod media;
mod plan;
mod report;
mod screens;
mod tools;

pub use effects::Effect;
pub use plan::{PlanStatus, PlanStep};
pub use report::{Mismatch, MismatchKind, ReportStatus, WorkReport, edited_paths};
pub use screens::{DIR as SCREENS_DIR, MAX_KEPT as MAX_SCREENS};
pub use tools::{
    ApprovedRun, DECLARE_TOOL, ERASE_HISTORY_TOOL, RECALL_TOOL, REMEMBER_TOOL, SET_ADDRESS_TOOL,
    START_JOB_TOOL, TELL_JOB_TOOL, builtin_tool_names, run_approved,
};

use std::{
    collections::BTreeMap,
    fs,
    future::Future,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use kairos_llm::{
    Block, Client, LlmError, Message, MessageRequest, StreamEvent,
    models::{self, Model, Shape},
    pricing,
};
use kairos_tools::{editor, shell};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    clock::{self, Presence},
    config::{
        ApprovalCategory, ClassifierMode, Config, ConversationContext, DataDirs, DesktopApproval,
        Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    prompt,
    rules::{RuleOffer, RuleSpec},
    session,
    toolbox::Toolbox,
    usage::Ledger,
};

/// Everything the loop needs from the configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub model: String,
    pub effort: Effort,
    pub max_tokens: u32,
    pub refusal_fallback: bool,
    pub shell_timeout: Duration,
    pub shell_approval: ShellApproval,
    pub require_approval: Vec<ApprovalCategory>,
    /// A job's checkpoint step and the most one desk wake may spend.
    pub per_task_usd: f64,
    pub daily_usd: f64,
    /// For the amounts said aloud.
    pub won_per_usd: f64,
    pub desktop_approval: DesktopApproval,
    pub sensitive_windows: Vec<String>,
    /// Mail, messengers and browsers: Enter or Ctrl+Enter there waits for a card.
    pub submit_windows: Vec<String>,
    /// Approval mode per configured MCP server.
    pub mcp_approval: BTreeMap<String, McpApproval>,
    /// Approval mode for servers not in `mcp_approval` (the Windows registry).
    pub mcp_default_approval: McpApproval,
    pub mcp_timeout: Duration,
    /// Input tokens that trigger server-side compaction in a job; 0 is off. The desk never
    /// compacts: it rolls over to a new session instead.
    pub compact_at_tokens: u32,
    /// Where the desk's session rolls over, against the model's window.
    pub conversation_context: ConversationContext,
    /// Most images kept in the history; older ones are replaced in batches.
    pub max_images: usize,
    /// When memory writes need approval.
    pub memory_approval: MemoryApproval,
    /// How shell commands are reviewed and protected.
    pub security: SecuritySettings,
}

/// The safety settings a run starts with.
#[derive(Debug, Clone, PartialEq)]
pub struct SecuritySettings {
    pub classifier: ClassifierMode,
    pub protect_state: bool,
    pub tamper_check: bool,
}

impl SecuritySettings {
    pub fn from_config(config: &Config) -> Self {
        let policy = &config.policy;
        Self {
            classifier: policy.classifier,
            protect_state: policy.protect_state,
            tamper_check: policy.tamper_check,
        }
    }
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self::from_config(&Config::default())
    }
}

impl Settings {
    pub fn from_config(config: &Config) -> Self {
        Self {
            model: config.llm.model.clone(),
            effort: config.llm.effort,
            max_tokens: config.llm.max_tokens,
            refusal_fallback: config.llm.refusal_fallback,
            shell_timeout: Duration::from_secs(config.tools.shell_timeout_secs),
            shell_approval: config.policy.shell,
            require_approval: config.policy.require_approval.clone(),
            per_task_usd: config.budget.per_task_usd,
            daily_usd: config.budget.daily_usd,
            won_per_usd: config.budget.won_per_usd,
            desktop_approval: config.policy.desktop,
            sensitive_windows: config.policy.sensitive_windows.clone(),
            submit_windows: config.policy.submit_windows.clone(),
            mcp_approval: config.mcp.servers.iter().map(|s| (s.name.clone(), s.approval)).collect(),
            mcp_default_approval: config.mcp.windows_registry_approval,
            mcp_timeout: Duration::from_secs(config.tools.mcp_timeout_secs),
            compact_at_tokens: config.llm.compact_at_tokens,
            conversation_context: config.llm.conversation_context,
            max_images: config.tools.max_images,
            memory_approval: config.policy.memory,
            security: SecuritySettings::from_config(config),
        }
    }
}

/// An action waiting for the owner's yes or no.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    /// What will happen, e.g. `Run in bash: git push`.
    pub action: String,
    /// Why approval is needed, e.g. `send`.
    pub reasons: Vec<String>,
    /// What the owner may choose to remember with this approval, when a narrow and safe one
    /// exists: a grant (`always`) or the rest of this job.
    pub offer: Option<RuleOffer>,
    /// What the action does to the world.
    pub effect: Effect,
    /// The exact call: the tool and its input, as the model sent it.
    pub tool: String,
    pub input: Value,
    /// The host may run this exact call itself, once, when the owner approves (a command or a
    /// connected tool). Otherwise the run makes the call again after the approval.
    pub stored: bool,
}

/// The owner's answer to an [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Deny,
    /// This action only.
    Allow,
    /// This action, and the same kind (the request's offer) for the rest of the job.
    AllowForTask,
    /// This action, and the same kind from now on, stored as a rule.
    AllowAlways,
    /// Not decided yet: the request is a card with this number, kept on disk. The call
    /// returns at once and the work goes on without it; nothing waits for the owner in memory.
    Parked(u64),
}

/// The answer to a question asked with `ask_user`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// Answered right away (a terminal host).
    Answer(String),
    /// Parked as a card with this number; the answer resumes the job later.
    Parked(u64),
    /// Nobody can answer.
    Unavailable,
}

/// How an action was covered without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleScope {
    /// Chosen earlier in this job.
    Task,
    /// A stored rule.
    Saved,
}

/// The two lanes of the one engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lane {
    /// Talks with the owner and does small work itself. No screen, no waiting on him, and
    /// after a few tool calls or a minute it is told to hand off or stop.
    Desk,
    /// Long work and the screen. No turn cap; a checkpoint in won instead of a budget stop.
    #[default]
    Job,
}

/// Progress reported to whoever is watching the run.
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
        /// SHA-256 of the system prompt the request carried, in hex.
        system_sha256: &'a str,
    },
    /// A tool that runs on Anthropic's servers (e.g. `web_search`) started.
    ServerTool {
        name: &'a str,
    },
    /// The run is waiting, e.g. for the owner to stop typing.
    Waiting {
        reason: &'a str,
    },
    /// A screenshot Claude took was saved as `file` in the run's screens folder.
    Screenshot {
        file: &'a str,
        path: &'a Path,
        /// Older screenshots deleted to stay within the per-run cap.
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
    /// A promise (`follow_up`) was saved: the owner is shown it with a way to cancel it.
    Promise {
        id: u64,
    },
    /// A goal was set (`added`, shown with a way to take it back), `updated` or closed (`done`,
    /// `dropped`) with `goal`.
    Goal {
        id: u64,
        action: &'a str,
    },
    /// A line was kept with `remember` (`added` or `replaced`): the owner is shown it with a way
    /// to take it back.
    Remembered {
        id: &'a str,
        action: &'a str,
    },
    /// A file that grants power (rules, schedules, config, skills, memory) changed during a
    /// call without Kairos or the owner having written it. Kairos stops trusting it until
    /// the owner decides.
    Tamper {
        id: u64,
        /// `rules`, `schedules`, `config`, `skills` or `memory`.
        kind: &'a str,
        /// The files that differ, relative to the folder (empty for a single file).
        files: &'a [String],
        /// The earlier copy is kept, so the change can be undone.
        can_restore: bool,
    },
}

/// The owner's side of a run: shows progress, decides about actions and takes questions.
/// The CLI implements it on the terminal; the server implements it for the desk and jobs,
/// where nothing waits in memory: decisions and questions become cards on disk.
pub trait Host: Sync {
    fn event(&self, event: AgentEvent<'_>);

    /// Whether the action may go ahead, now or later (`Parked`).
    fn decide(&self, request: &ApprovalRequest) -> impl Future<Output = Decision> + Send;

    /// Takes a question for the owner.
    fn ask(&self, question: &str) -> impl Future<Output = Asked> + Send;

    /// Rules chosen earlier in this job (before this run).
    fn task_rules(&self) -> Vec<RuleSpec> {
        Vec::new()
    }

    /// Called when the owner chose to allow a kind of action for the rest of the job, so a
    /// later run can start with it.
    fn remember_for_task(&self, _rule: &RuleSpec) {}

    /// Messages the owner sent while the run was going. The loop asks at safe points (before a
    /// request to Claude) and adds what it gets to the conversation, so a host hands each
    /// message over once.
    fn take_user_messages(&self) -> Vec<UserMessage> {
        Vec::new()
    }

    /// The run started (`true`) or stopped (`false`) using the screen. Reported once per
    /// start; a run that ends or is aborted while holding the screen reports the stop.
    fn screen_use(&self, _active: bool) {}

    /// Lines the now-block adds after the time: the job's live state, waiting cards, due
    /// promises. Read before every request.
    fn situation(&self) -> Vec<String> {
        Vec::new()
    }

    /// `start_job`: opens a job with this goal. Only the desk's host can.
    fn start_job(&self, _goal: &str, _done_when: &str) -> Result<String, String> {
        Err("Not available here: only the desk hands work to a job. You are doing the work: \
             finish it and report."
            .to_owned())
    }

    /// `tell_job`: forwards the owner's latest words to the running job.
    fn tell_job(&self) -> Result<String, String> {
        Err("Not available here: only the desk talks to a job.".to_owned())
    }

    /// `set_address`: from now on Kairos addresses the owner as `address` (already checked).
    /// Returns the form it replaced.
    fn set_address(&self, _address: &str) -> Result<String, String> {
        Err("Not available here: the form of address is a setting of the Kairos app.".to_owned())
    }

    /// `erase_history`: what the call would erase, for the owner's card: the action in plain
    /// English, and the call as it is stored and run after his yes (with what he reads on the
    /// card). Only the desk's host can.
    fn erase_plan(&self, _input: &Value) -> Result<(String, Value), String> {
        Err("Not available here: only the desk of the Kairos app erases conversation history."
            .to_owned())
    }

    /// `propose`: keeps a card of next steps (checked) and draws it for the owner. `outside`
    /// says the session read content he did not write. Returns what the model is told. Only
    /// the desk's host can.
    fn propose(
        &self,
        _items: &[crate::proactive::suggestions::NewSuggestion],
        _outside: bool,
    ) -> Result<String, String> {
        Err("Not available here: only the desk proposes next steps to the owner.".to_owned())
    }

    /// `build_extension`: keeps a draft (its spec already checked against the schema) and draws
    /// it as a preview card. `outside` says the session read content he did not write. Returns
    /// what the model is told. Only the desk's host can.
    fn build_extension(
        &self,
        _draft: crate::proactive::extensions::NewDraft,
        _outside: bool,
    ) -> Result<String, String> {
        Err("Not available here: only the desk drafts extensions with the owner.".to_owned())
    }

    /// An outward act that grant `grant` covered has run; the host keeps a record of it.
    fn granted(&self, _request: &ApprovalRequest, _grant: &str, _ok: bool, _output: &str) {}

    /// The thread entry this run answers (the owner's message of the wake), for the provenance
    /// of what it keeps with `remember`.
    fn thread_seq(&self) -> Option<u64> {
        None
    }

    /// The thread as records for `recall`; the journal and the notes are read by the tool.
    fn thread_docs(&self) -> Vec<crate::recall::Doc> {
        Vec::new()
    }

    /// Asked at the top of every turn of a job: the owner paused it. The run then ends at this
    /// safe point, between turns, and can be continued from its transcript.
    fn pause_requested(&self) -> bool {
        false
    }

    /// The run was started while the owner was not asking (a promise came due, a watched place
    /// changed): it never uses the screen.
    fn unattended(&self) -> bool {
        false
    }
}

/// A message the owner sent to a running run.
#[derive(Debug, Clone, PartialEq)]
pub struct UserMessage {
    /// The text first, then anything attached to it.
    pub content: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetScope {
    /// One desk wake.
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
    /// Safety classifiers or the model declined the work.
    Refused { category: Option<String>, answer: String },
    /// A spending limit was reached: the day's ceiling, or one desk wake's share.
    BudgetExceeded { scope: BudgetScope, spent_usd: f64, limit_usd: f64 },
    /// A job reached its checkpoint and stops to ask the owner whether to go on.
    Checkpoint { spent_usd: f64 },
    /// The desk used every turn one wake may take.
    TurnLimit { turns: u32 },
    /// The owner stopped the run, e.g. with the emergency shortcut.
    Stopped { reason: String },
    /// The owner paused the job; it stopped between turns and continues from its transcript.
    Paused,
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
    /// The desk kept working past its limit after being told to hand off.
    DeskLimit,
}

impl ConfirmReason {
    /// A short code for events and stored files.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoReport => "no_report",
            Self::Mismatch => "mismatch",
            Self::Question => "question",
            Self::ContextWindow => "context_window",
            Self::EarlyStop { .. } => "early_stop",
            Self::Empty => "empty",
            Self::DeskLimit => "desk_limit",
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
    /// Holds the transcript (for a job) and backups of edited files.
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
    /// Name of the run's directory under `workspaces`; a timestamp when unset.
    pub id: Option<&'a str>,
    /// Continue an earlier conversation instead of starting fresh.
    pub resume: Option<Resume>,
    /// A text block placed before the prompt of a fresh run: the session or job opener.
    pub opener: Option<String>,
    /// Extra content (attachment notes, images) after the prompt of a fresh run. Ignored when
    /// resuming; use [`Resume::with_follow_up_content`] there.
    pub extra: Vec<Block>,
    pub lane: Lane,
    /// The run's directory instead of `workspaces/<id>`.
    pub dir: Option<PathBuf>,
    /// The desk's append-only session log, written instead of `transcript.json`.
    pub session: Option<PathBuf>,
    /// A job stops at this total cost (USD, the earlier runs included) and asks whether to go
    /// on; unset, one `per_task_usd` past where this run starts.
    pub checkpoint_usd: Option<f64>,
    /// The block (message, block) the cache should keep for an hour: the session opener.
    pub pin: Option<(usize, usize)>,
    /// The undo record this run appends to; `undo/<id>.jsonl` in the data directory when unset.
    pub undo: Option<PathBuf>,
}

impl<'a> Task<'a> {
    pub fn new(prompt: &'a str, workdir: &'a Path) -> Self {
        Self {
            prompt,
            workdir,
            id: None,
            resume: None,
            opener: None,
            extra: Vec::new(),
            lane: Lane::Job,
            dir: None,
            session: None,
            checkpoint_usd: None,
            pin: None,
            undo: None,
        }
    }
}

/// What an earlier run left behind, read from its transcript or session.
#[derive(Debug, Clone, PartialEq)]
pub struct Resume {
    pub messages: Vec<Message>,
    pub turns: u32,
    pub cost_usd: f64,
    pub started_at: Option<String>,
    /// New words for the run. They continue the conversation as a new user turn, in place of
    /// the note that the run was interrupted.
    pub follow_up: Option<String>,
    /// Blocks sent with the follow-up, after its text (attachments).
    pub follow_up_content: Vec<Block>,
}

impl Resume {
    /// Continues with a new user message, which works for any ended run.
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

/// Stored record of a job: `transcript.json` in its directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub task: String,
    pub model: String,
    pub workdir: String,
    pub started_at: String,
    pub turns: u32,
    pub cost_usd: f64,
    /// Absent while the run goes on (or if it was interrupted).
    #[serde(default, deserialize_with = "lenient_outcome")]
    pub outcome: Option<Outcome>,
    /// The system prompt earlier versions stored with the conversation. Kept for reading;
    /// the prompt is frozen now and never stored.
    #[serde(default)]
    pub system: Option<String>,
    pub messages: Vec<Message>,
}

impl Transcript {
    pub const FILE: &'static str = "transcript.json";

    pub fn load(task_dir: &Path) -> Result<Self, String> {
        Self::load_file(&task_dir.join(Self::FILE))
    }

    pub fn load_file(path: &Path) -> Result<Self, String> {
        let text =
            fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("cannot parse {}: {e}", path.display()))
    }

    /// Input for continuing this run.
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
            turns: self.turns,
            cost_usd: self.cost_usd,
            started_at: Some(self.started_at),
            follow_up: None,
            follow_up_content: Vec::new(),
        }
    }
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
    messages: &'a [Message],
}

/// Starts the note added when a reply hit the output limit.
const CUT_OFF_NOTE: &str = "Your previous response was cut off at the output limit.";

/// Sent once when a run that changed things ends without a report.
const REPORT_NUDGE: &str = "[Kairos] You ended your turn after using tools that can change things, \
but you have not called `report`. Call it now: what you did, the evidence, what you did not verify, \
what is pending and the files you changed. Then close with one short message.";

const RESUMED_NOTE: &str = "This work was interrupted (for example by a restart) and has now been resumed. \
Things may have changed in the meantime, so check the current state before you continue.";

/// Tool calls the desk makes before it is told to hand off or stop.
pub const DESK_CALLS: usize = 8;
/// Time the desk works on one wake before it is told to hand off or stop.
pub const DESK_TIME: Duration = Duration::from_secs(60);
/// Calls after which a desk run that ignored the reminder is ended.
const DESK_HARD_CALLS: usize = 2 * DESK_CALLS;
/// Requests one desk wake may make.
const DESK_TURNS: u32 = 30;

fn desk_limit_note(calls: usize, elapsed: Duration) -> String {
    format!(
        "[Kairos] Desk limit: {calls} tool calls and {} seconds on this wake. Do not go on here. \
         Either hand the rest to a job now with `start_job` (the goal and how to check it is done), \
         or stop and tell the owner in two sentences what you found and what is left.",
        elapsed.as_secs()
    )
}

/// Makes a stored conversation ready to continue: answers tool calls that
/// never ran, then adds the owner's follow-up, or a note that the run was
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
                        "Not run: the work was interrupted before this call finished.",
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
/// dropped because the run was stopped.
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

/// SHA-256 of `text`, in hex.
pub fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Runs one wake of the desk or one run of a job to its end.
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
    let lane = task.lane;
    let started = chrono::Local::now();
    let wall_start = Instant::now();
    let run_start = std::time::SystemTime::now();
    let id = task.id.map_or_else(|| started.format("%Y%m%d-%H%M%S-%3f").to_string(), str::to_owned);
    let task_dir = task.dir.clone().unwrap_or_else(|| dirs.workspaces.join(&id));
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

    let offered = tools::offered(settings, toolbox);
    // Taken once: what is connected, or switched off, while the run goes does not change it.
    let mcp_snapshot = toolbox.mcp.as_ref().map(|connections| connections.snapshot());
    // What the session log holds, so only what changes is appended.
    let logged =
        std::sync::Mutex::new(resume.as_ref().map(|r| r.messages.clone()).unwrap_or_default());
    let (mut messages, prior_turns, mut cost_usd) = match resume {
        Some(resume) => {
            let messages = prepare_resume(
                resume.messages,
                resume.follow_up.as_deref(),
                resume.follow_up_content,
            );
            (messages, resume.turns, resume.cost_usd)
        }
        None => {
            let mut content: Vec<Block> = task.opener.take().map(Block::text).into_iter().collect();
            content.push(Block::text(task.prompt));
            content.append(&mut task.extra);
            (vec![Message::user(content)], 0, 0.0)
        }
    };
    let system = prompt::system_prompt();
    let system_sha256 = sha256_hex(&system);
    let tool_definitions =
        tools::definitions(settings, &model, toolbox, offered, mcp_snapshot.as_ref());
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
    let safety = tools::Safety {
        guard: crate::policy::Protected::new(&dirs.root, config_file.as_deref()),
        run_start: std::time::SystemTime::now(),
        watched,
    };
    let editor = editor::Editor::new(task.workdir.to_path_buf(), Some(task_dir.join("backups")));
    let undo_path =
        task.undo.clone().unwrap_or_else(|| kairos_tools::undo::path_for(&dirs.root, &id));
    let by = undo_path.file_stem().map_or_else(|| id.clone(), |s| s.to_string_lossy().into_owned());
    // Declared before the run state, so the stop is reported after the screen lock is released.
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
        grants: crate::grants::GrantStore::open(&dirs.root),
        held: kairos_tools::held::HeldStore::new(&dirs.root),
        journal: Some(kairos_tools::undo::Journal::new(undo_path)),
        by,
        protected,
        lane,
        data_root: dirs.root.clone(),
        safety,
    };
    let mut state =
        tools::TaskState::new(screens::next_number(&ctx.screens_dir), host.task_rules());
    // A resumed run counts what it read before.
    if tools::has_outside_content(&messages, mcp_snapshot.as_ref()) {
        state.saw_outside_content();
    }
    if tools::has_read_files(&messages) {
        state.saw_files();
    }
    // Once earlier turns have been edited (images replaced, or a resumed
    // run's tools changed), stale thinking blocks are dropped by the API
    // instead of failing the request.
    let mut relax_binding = resumed;
    relax_binding |= limit_images(&mut messages, settings);
    relax_binding |= limit_media(&mut messages, &mut state, settings);

    let save = |messages: &[Message], turns, cost_usd, outcome: Option<&Outcome>| {
        if let Some(path) = &task.session {
            let mut logged = logged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(error) = session::record(path, &mut logged, messages) {
                tracing::warn!(%error, path = %path.display(), "cannot save the session");
            }
            return;
        }
        let transcript = TranscriptRef {
            task: task.prompt,
            model: &settings.model,
            workdir: task.workdir.display().to_string(),
            started_at: &started_at,
            turns,
            cost_usd,
            outcome,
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

    // The day's ceiling always holds. A desk wake has its own small share; a job stops at its
    // checkpoint and asks.
    let cost_before = cost_usd;
    let checkpoint_at = task.checkpoint_usd.unwrap_or(cost_before + settings.per_task_usd);
    let over_limit = |cost_usd: f64| -> Option<Outcome> {
        let run_spent = cost_usd - cost_before;
        if spent_before + run_spent >= settings.daily_usd {
            return Some(Outcome::BudgetExceeded {
                scope: BudgetScope::Day,
                spent_usd: spent_before + run_spent,
                limit_usd: settings.daily_usd,
            });
        }
        match lane {
            Lane::Desk if run_spent >= settings.per_task_usd => Some(Outcome::BudgetExceeded {
                scope: BudgetScope::Task,
                spent_usd: run_spent,
                limit_usd: settings.per_task_usd,
            }),
            Lane::Job if cost_usd >= checkpoint_at => {
                Some(Outcome::Checkpoint { spent_usd: cost_usd })
            }
            _ => None,
        }
    };
    let last_turn = match lane {
        Lane::Desk => prior_turns + DESK_TURNS,
        Lane::Job => u32::MAX,
    };
    let mut nudged = false;
    let mut desk_told = false;
    // Where this run's own messages start, for checking the files it changed.
    let run_from = messages.len().saturating_sub(1);
    for turn in prior_turns + 1..=last_turn {
        if let Some(reason) = ctx.stop_requested() {
            return finish(&messages, turn - 1, cost_usd, Outcome::Stopped { reason });
        }
        if lane == Lane::Job && host.pause_requested() {
            return finish(&messages, turn - 1, cost_usd, Outcome::Paused);
        }
        host.event(AgentEvent::TurnStarted { turn });
        // The now-block joins the conversation here, after the cached prefix, and stays.
        let mut now_block = clock::note_text(
            &toolbox.clock.now(),
            Presence { at_computer: toolbox.desktop.as_ref().map(|d| d.user_active()) },
        );
        for line in host.situation() {
            now_block.push('\n');
            now_block.push_str(&line);
        }
        let noted = clock::with_note(&messages, &now_block, model.system_messages);
        let request = build_request(
            settings,
            &model,
            &Prefix { system: &system, tools: &tool_definitions, pin: task.pin, lane },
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

        let turn_parts = pricing::estimate_parts(&settings.model, &response.usage);
        cost_usd += turn_parts.total();
        if let Err(error) = ledger.add_parts(&settings.model, &turn_parts) {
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
        let usage = response.usage();
        host.event(AgentEvent::TurnFinished {
            cost_usd,
            usage: usage.clone(),
            system_sha256: &system_sha256,
        });
        save(&messages, turn, cost_usd, None);
        if let Some(path) = &task.session
            && let Err(error) = session::append(
                path,
                &[session::request_line(&usage, &system_sha256, &toolbox.clock.now().to_rfc3339())],
            )
        {
            tracing::warn!(%error, "cannot record the request in the session");
        }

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
        if let Some(outcome) = over_limit(cost_usd) {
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
                        tools::settle(&mut state, false);
                        tools::Step::Done {
                            content: Value::String(json!({ "INVALID_JSON": raw }).to_string()),
                            is_error: true,
                        }
                    } else if is_computer && computer_failed {
                        tools::settle(&mut state, false);
                        tools::Step::Done {
                            content: Value::String(tools::NOT_EXECUTED.to_owned()),
                            is_error: true,
                        }
                    } else {
                        let step = tools::execute(&ctx, &mut state, tool).await;
                        tools::settle(&mut state, true);
                        step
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
                if lane == Lane::Desk {
                    let calls = state.calls();
                    let elapsed = wall_start.elapsed();
                    if calls >= DESK_HARD_CALLS {
                        let outcome = Outcome::NeedsConfirmation {
                            answer: String::new(),
                            reason: ConfirmReason::DeskLimit,
                        };
                        return finish(&messages, turn, cost_usd, outcome);
                    }
                    if !desk_told
                        && (calls >= DESK_CALLS || elapsed >= DESK_TIME)
                        && let Some(last) = messages.last_mut()
                    {
                        desk_told = true;
                        last.content.push(Block::text(desk_limit_note(calls, elapsed)));
                    }
                }
                deliver_queued(host, &mut messages);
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
                        &Check {
                            report_offered: offered.report,
                            lane,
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

/// Asks the model, at the end of a desk session, for the note the next session opens from.
/// The request carries the session as it is with the same tools and system prompt, so it
/// reads the cache; any tool the model asks for is not run. Returns the note and what the
/// request cost.
pub async fn handoff(
    client: &Client,
    settings: &Settings,
    toolbox: &Toolbox,
    dirs: &DataDirs,
    messages: Vec<Message>,
    pin: Option<(usize, usize)>,
) -> Result<(String, f64), AgentError> {
    ask_once(client, settings, toolbox, dirs, messages, prompt::HANDOFF_REQUEST, pin, Lane::Desk)
        .await
}

/// One request at the end of a conversation, on the same prefix (tools, system prompt), asking
/// `request` and returning the text of the answer and its cost. Nothing is stored and no tool
/// runs: the harness reads the answer (a handoff note, a skill draft).
#[allow(clippy::too_many_arguments)]
pub async fn ask_once(
    client: &Client,
    settings: &Settings,
    toolbox: &Toolbox,
    dirs: &DataDirs,
    messages: Vec<Message>,
    request: &str,
    pin: Option<(usize, usize)>,
    lane: Lane,
) -> Result<(String, f64), AgentError> {
    let model = models::find(&settings.model);
    if !model.serves() {
        return Err(AgentError::UnsupportedModel(settings.model.clone()));
    }
    let offered = tools::offered(settings, toolbox);
    let mcp_snapshot = toolbox.mcp.as_ref().map(|connections| connections.snapshot());
    let tool_definitions =
        tools::definitions(settings, &model, toolbox, offered, mcp_snapshot.as_ref());
    let system = prompt::system_prompt();
    let messages = prepare_resume(messages, Some(request), Vec::new());
    let request = build_request(
        settings,
        &model,
        &Prefix { system: &system, tools: &tool_definitions, pin, lane },
        messages,
        true,
    );
    let response = client.stream(&request, &mut |_| {}).await?;
    let parts = pricing::estimate_parts(&settings.model, &response.usage);
    let cost = parts.total();
    if let Err(error) = Ledger::new(dirs.usage.clone()).add_parts(&settings.model, &parts) {
        tracing::warn!(%error, "cannot record spending");
    }
    Ok((response.answer_text(), cost))
}

/// The first request the agent would send on `model`, with every optional tool the model's row
/// claims (web search and fetch in the row's version, memory, the computer toolset, the job
/// tools, tool search over one deferred tool) and compaction and refusal fallbacks on together.
/// The live probes send it, because a request can be refused for a combination no smaller
/// probe has.
pub fn probe_request(model: &Model, prompt: &str) -> MessageRequest {
    let mut settings = Settings::from_config(&Config::default());
    settings.model = model.id.clone();
    settings.refusal_fallback = true;
    settings.compact_at_tokens = settings.compact_at_tokens.max(150_000);
    let toolbox = Toolbox {
        web: true,
        memory: Some(PathBuf::from("memories")),
        jobs: true,
        ..Toolbox::default()
    };
    let offered =
        tools::Offered { desktop: model.computer_toolset, ..tools::offered(&settings, &toolbox) };
    let mut definitions = tools::definitions(&settings, model, &toolbox, offered, None);
    if model.tool_search {
        definitions.push(tools::tool_search_definition());
        definitions.push(json!({
            "name": "mcp__probe__lookup",
            "description": "Look a word up in the probe's dictionary.",
            "input_schema": {"type": "object", "properties": {"word": {"type": "string"}}},
            "defer_loading": true,
        }));
    }
    let system = prompt::system_prompt();
    let messages = vec![Message::user_text(prompt)];
    let note = clock::note_text(&chrono::Local::now().fixed_offset(), Presence::default());
    let messages = clock::with_note(&messages, &note, model.system_messages).unwrap_or(messages);
    build_request(
        &settings,
        model,
        &Prefix { system: &system, tools: &definitions, pin: None, lane: Lane::Job },
        messages,
        false,
    )
}

/// What the loop knows when it judges how a run ended.
struct Check<'a> {
    report_offered: bool,
    lane: Lane,
    workdir: &'a Path,
    run_start: std::time::SystemTime,
    /// This run's messages.
    messages: &'a [Message],
}

/// Decides how a run that stopped without asking for a tool ended, or `None` to ask once more
/// for the report. Only a normal end of turn, with a report where things were changed, counts
/// as finished. On the desk a closing question is how it asks (the owner's next message is the
/// answer), so it does not hold the work open there.
fn judge(
    response: &kairos_llm::Response,
    state: &mut tools::TaskState,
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
    let open_question = |answer: &str| check.lane == Lane::Job && asks_the_owner(answer);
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
            (_, ReportStatus::Done) if open_question(&answer) => {
                Outcome::NeedsConfirmation { answer, reason: ConfirmReason::Question }
            }
            (_, ReportStatus::Done) => Outcome::Completed { answer },
            (_, ReportStatus::Partial) => Outcome::Partial { answer },
            (_, ReportStatus::Blocked) => Outcome::Blocked { answer },
        };
        return Some((outcome, Some(work)));
    }
    if check.report_offered && state.changed_things() {
        return if final_chance { confirm(answer, ConfirmReason::NoReport) } else { None };
    }
    if answer.trim().is_empty() {
        return confirm(answer, ConfirmReason::Empty);
    }
    if open_question(&answer) {
        return confirm(answer, ConfirmReason::Question);
    }
    Some((Outcome::Completed { answer }, None))
}

/// Whether a message ends by asking the owner something.
pub fn asks_the_owner(answer: &str) -> bool {
    let last = answer.trim_end().trim_end_matches(|c: char| {
        matches!(c, '"' | '\'' | ')' | '”' | '’' | '*' | '`') || c.is_whitespace()
    });
    last.ends_with(['?', '？']) || last.trim_end_matches(['.', '!', '~', ' ']).ends_with("까요")
}

/// Adds the messages the owner queued to the conversation: to the user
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

pub fn os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

/// The environment section of an opener for runs with these settings and tools in `workdir`.
pub fn environment_text(settings: &Settings, toolbox: &Toolbox, workdir: &Path) -> String {
    let offered = tools::offered(settings, toolbox);
    let snapshot = toolbox.mcp.as_ref().map(|connections| connections.snapshot());
    let servers: Vec<String> = snapshot.as_ref().map(|s| s.server_names()).unwrap_or_default();
    let tool_search = snapshot
        .as_ref()
        .is_some_and(|snapshot| tools::use_tool_search(settings, snapshot, snapshot.tools().len()));
    prompt::environment(&prompt::Environment {
        os: os_name(),
        shell: shell::shell_name(),
        workdir,
        desktop: offered.desktop,
        web: offered.web,
        mcp_servers: &servers,
        tool_search,
        wsl: toolbox.wsl.as_ref().map(|wsl| wsl.distro.as_str()),
    })
}

/// The saved skills an opener lists: all of them, except one that changed without Kairos or
/// the owner writing it, which stays out until he confirms the change. `None` when skills
/// are off.
pub fn trusted_skills(toolbox: &Toolbox) -> Option<Vec<kairos_tools::skills::SkillInfo>> {
    toolbox.skills.as_ref().map(|root| {
        let changed = kairos_tools::trust::changed_files(root);
        let mut skills = kairos_tools::skills::Skills::new(root.clone()).list();
        skills.retain(|skill| {
            !changed.iter().any(|file| file.split('/').next() == Some(skill.name.as_str()))
        });
        skills
    })
}

/// The opener of a plain job (`kairos run`): the environment and the saved skills.
pub fn plain_opener(settings: &Settings, toolbox: &Toolbox, workdir: &Path) -> String {
    prompt::plain_opener(
        &environment_text(settings, toolbox, workdir),
        trusted_skills(toolbox).as_deref(),
    )
}

/// The part of a request that is the same for every request of a session.
struct Prefix<'a> {
    system: &'a str,
    tools: &'a [Value],
    /// The block that closes the session opener.
    pin: Option<(usize, usize)>,
    lane: Lane,
}

fn build_request(
    settings: &Settings,
    model: &Model,
    prefix: &Prefix<'_>,
    mut messages: Vec<Message>,
    relax_binding: bool,
) -> MessageRequest {
    // The tools and the frozen system prompt are one prefix for both lanes: it lives an hour
    // where the model allows. So does the desk's opener. The growing tail uses the five-minute
    // cache, which may follow the longer one but not precede it.
    if let Some((message, block)) = prefix.pin
        && let Some(target) = messages.get_mut(message).and_then(|m| m.content.get_mut(block))
        && let Some(object) = target.0.as_object_mut()
    {
        object.insert("cache_control".to_owned(), model.cache_control(true));
    }
    let mut request = MessageRequest::new(&settings.model, settings.max_tokens, messages);
    request.system = vec![Block(json!({
        "type": "text",
        "text": prefix.system,
        "cache_control": model.cache_control(true),
    }))];
    request.tools = prefix.tools.to_vec();
    request.cache_control = Some(json!({"type": "ephemeral"}));
    model.shape(
        &mut request,
        &Shape {
            effort: settings.effort.as_str(),
            compact_at_tokens: match prefix.lane {
                Lane::Desk => 0,
                Lane::Job => settings.compact_at_tokens,
            },
            refusal_fallback: settings.refusal_fallback,
            relax_binding,
        },
    );
    request
}
