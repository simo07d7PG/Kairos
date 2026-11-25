//! Tool definitions sent to Claude and the code that runs each tool call.

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use base64::Engine;
use kairos_desktop::{Action, Desktop, DesktopError};
use kairos_llm::{Block, Message, Role, ToolUse, models};
use kairos_tools::{
    editor,
    isolation::{IsolatedRun, Network},
    mcp,
    mcp::McpSnapshot,
    memory, reader, shell, skills, trust,
};
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;

use super::{
    AgentEvent, ApprovalRequest, Decision, Host, RuleScope, RunMode, Settings, media, notice, plan,
    report::{self, WorkReport},
    screens,
};
use crate::{
    config::{
        ClassifierMode, DesktopApproval, IsolationMode, IsolationNetwork, McpApproval,
        MemoryApproval, ShellApproval,
    },
    policy::{self, Concern, Protected, ReviewContext},
    proactive::{
        Origin,
        backlog::{BacklogStore, NewItem, Source},
        one_line,
        schedule::Rule,
        schedules::{ScheduleSpec, ScheduleStore},
        watchers::{WatchKind, WatcherSpec, WatcherStore},
    },
    rules::{self, Probe, RuleOffer, RuleSpec, RuleStore},
    security::{self, LogEntry},
    toolbox::Toolbox,
};

pub(super) const SHELL_TOOL: &str = "shell";
/// The WSL bash tool.
pub(super) const WSL_TOOL: &str = "bash";
/// Anthropic's tool search tool, used when many connected tools are offered.
pub(super) const TOOL_SEARCH_TOOL: &str = "tool_search_tool_bm25";
const TOOL_SEARCH_TYPE: &str = "tool_search_tool_bm25_20251119";
pub(super) const ASK_TOOL: &str = "ask_user";
pub(super) const PLAN_TOOL: &str = "update_plan";
pub(super) const NOTIFY_TOOL: &str = "notify";
pub(super) const UI_TOOL: &str = "ui_elements";
pub(super) const BACKLOG_TOOL: &str = "backlog_add";
pub(super) const SCHEDULE_TOOL: &str = "schedule_create";
pub(super) const WATCHER_TOOL: &str = "watcher_create";
pub(super) const DELEGATE_TOOL: &str = "delegate";
/// Follow-ups one run may add to the backlog.
const MAX_BACKLOG_PER_RUN: usize = 3;
pub(super) const COMPUTER_TOOLSET: &str = "computer";

const MAX_SHELL_TIMEOUT_SECS: u64 = 3600;
const PREVIEW_CHARS: usize = 400;
/// Longest piece of text shown when asking to approve a memory write.
const MEMORY_PREVIEW_CHARS: usize = 600;
const UI_DEFAULT_LIMIT: usize = 150;
const UI_MAX_LIMIT: usize = 400;
/// How long to wait for the user to stop typing before giving up.
const MAX_YIELD: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(250);

/// Text Claude expects for actions skipped after a failure in the same batch.
pub(super) const NOT_EXECUTED: &str =
    "Not executed: an earlier computer action in this turn failed.";

/// Whether this model can search tool definitions instead of receiving them all.
pub(super) fn tool_search_supported(model: &str) -> bool {
    models::find(model).tool_search
}

/// Names of Kairos's own tools. Tools of connected servers may never take them.
pub fn builtin_tool_names() -> Vec<String> {
    [
        SHELL_TOOL,
        WSL_TOOL,
        ASK_TOOL,
        PLAN_TOOL,
        NOTIFY_TOOL,
        report::TOOL,
        reader::TOOL_NAME,
        UI_TOOL,
        BACKLOG_TOOL,
        SCHEDULE_TOOL,
        WATCHER_TOOL,
        DELEGATE_TOOL,
        COMPUTER_TOOLSET,
        TOOL_SEARCH_TOOL,
        editor::TOOL_NAME,
        memory::TOOL_NAME,
        skills::TOOL_NAME,
        "web_search",
        "web_fetch",
        "computer",
        "str_replace_based_edit_tool",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Which optional tools a task actually gets, given the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Offered {
    pub desktop: bool,
    pub web: bool,
    pub memory: bool,
    pub skills: bool,
    /// The WSL `bash` tool.
    pub wsl: bool,
    /// The backlog tool.
    pub proactive: bool,
    /// The schedule and watcher tools, which need the user's approval.
    pub schedule_tools: bool,
    /// The `delegate` tool.
    pub delegate: bool,
    /// The `report` tool: the run says honestly how the work went.
    pub report: bool,
    /// The tools are for a helper: no questions, plan or notes.
    pub helper: bool,
}

pub(super) fn offered(settings: &Settings, toolbox: &Toolbox, mode: RunMode) -> Offered {
    // Runs the user did not start never get the screen.
    let screen_allowed = mode == RunMode::Normal;
    Offered {
        desktop: screen_allowed
            && toolbox.desktop.is_some()
            && models::find(&settings.model).computer_toolset,
        web: toolbox.web,
        memory: toolbox.memory.is_some(),
        skills: toolbox.skills.is_some(),
        wsl: toolbox.wsl.is_some() && mode != RunMode::ReadOnly,
        proactive: toolbox.proactive,
        schedule_tools: toolbox.proactive && mode == RunMode::Normal,
        // Only runs the user started may spend on helpers.
        delegate: mode == RunMode::Normal
            && settings.agents.max_per_task > 0
            && settings.agents.max_parallel > 0,
        report: true,
        helper: false,
    }
}

pub(super) fn definitions(
    settings: &Settings,
    model: &models::Model,
    toolbox: &Toolbox,
    offered: Offered,
    mode: RunMode,
    mcp: Option<&McpSnapshot>,
) -> Vec<Value> {
    let shell_name = shell::shell_name();
    let mut tools = Vec::new();
    // A read-only run cannot tell a harmless command from a harmful one, so it gets no shell.
    if mode != RunMode::ReadOnly {
        let isolated = isolation_active(settings, toolbox);
        let mut definition = json!({
            "name": SHELL_TOOL,
            "description": format!(
                "Run a command in {shell_name} and return its output (stdout, stderr and exit code). \
                 Each call starts a new process in the working directory with no standard input, so \
                 interactive prompts fail; pass flags that avoid them. Use it to run programs, builds \
                 and tests, install tools, and inspect the system. Long output is shortened in the middle.{}",
                if isolated {
                    " Commands run in process isolation: only the working folder can be written, and \
                     the rest of the user's profile is read-only or hidden."
                } else {
                    ""
                }
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The command to run."},
                    "timeout_secs": {
                        "type": "integer",
                        "description": format!(
                            "Time limit in seconds. Default {}, maximum {MAX_SHELL_TIMEOUT_SECS}.",
                            settings.shell_timeout.as_secs()
                        ),
                    },
                },
                "required": ["command"],
            },
        });
        if isolated {
            definition["input_schema"]["properties"]["outside_sandbox"] = json!({
                "type": "boolean",
                "description": "Set true only when the command must change something outside the working \
                    folder (install a program, edit a file elsewhere). The user is asked to approve it, \
                    and it then runs outside isolation. Otherwise leave it out.",
            });
        }
        tools.push(definition);
    }
    if let Some(wsl) = toolbox.wsl.as_ref().filter(|_| offered.wsl) {
        tools.push(json!({
            "name": WSL_TOOL,
            "description": format!(
                "Run a command with bash in the Linux distro `{}` (Windows Subsystem for Linux) and return its \
                 output (stdout, stderr and exit code). It starts in the task's working folder, which WSL sees as \
                 /mnt/<drive>/... Each call starts a new process with no standard input, so interactive prompts \
                 fail. Use it for Linux tools and POSIX shell scripts; use `{SHELL_TOOL}` for Windows programs.",
                wsl.distro
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The bash command to run."},
                    "timeout_secs": {
                        "type": "integer",
                        "description": format!(
                            "Time limit in seconds. Default {}, maximum {MAX_SHELL_TIMEOUT_SECS}.",
                            settings.shell_timeout.as_secs()
                        ),
                    },
                },
                "required": ["command"],
            },
        }));
    }
    tools.push(json!({"type": editor::TOOL_TYPE, "name": editor::TOOL_NAME}));
    tools.push(reader::definition());
    // A helper cannot reach the user; its brief and report are its whole channel.
    if !offered.helper {
        tools.extend([
        json!({
            "name": ASK_TOOL,
            "description": "Ask the user a question and wait for the answer. Call this only when you \
                cannot continue without a decision or information that only the user has. Do not use \
                it to report progress or to ask permission for an action; the system asks for approval itself.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "The question, written so it makes sense on its own."},
                },
                "required": ["question"],
            },
        }),
        json!({
            "name": PLAN_TOOL,
            "description": "Keep a short checklist of your steps, shown to the user while you work. Each call \
                replaces the whole list, so send every step each time. Use it for work with three or more \
                distinct steps: make the list before you start, keep exactly one step `in_progress`, and call \
                it again as each step finishes (`done`) or is dropped (`skipped`). Do not use it for trivial \
                tasks or to report results. It changes nothing outside the task and needs no approval.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "description": format!("The complete list, in order, at most {} steps.", plan::MAX_STEPS),
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string", "description": "One short line saying what the step does."},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done", "skipped"]},
                            },
                            "required": ["text", "status"],
                        },
                    },
                },
                "required": ["steps"],
            },
        }),
        json!({
            "name": NOTIFY_TOOL,
            "description": format!(
                "Send the user a short note that appears as a notification, and keep working. Use it for a \
                 milestone in long work or something the user would want to know now (for example a finished \
                 stage, or a problem you worked around). Do not use it for what belongs in your final report, \
                 and never to ask something: use ask_user when you need an answer. A task may send at most {} \
                 notes, at least {} seconds apart. It changes nothing and needs no approval.",
                notice::MAX_PER_RUN,
                notice::MIN_GAP.as_secs()
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": format!("What happened, in a few words (up to {} characters).", notice::MAX_TITLE_CHARS)},
                    "body": {"type": "string", "description": format!("Optional detail, one or two sentences (up to {} characters).", notice::MAX_BODY_CHARS)},
                },
                "required": ["title"],
            },
        }),
    ]);
        if offered.report {
            tools.push(report::definition());
        }
    }
    if offered.delegate {
        tools.push(delegate_definition(settings));
    }
    if offered.proactive {
        tools.push(backlog_definition());
    }
    if offered.schedule_tools {
        tools.push(schedule_definition());
        tools.push(watcher_definition());
    }
    if offered.desktop {
        tools.push(json!({
            "name": UI_TOOL,
            "description": "List the controls (buttons, fields, menus, links, list items) of the window in front, \
                with their names and positions in screenshot pixels. Call it before clicking in a desktop app \
                to get exact click points; fall back to screenshots for controls it does not list.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "description": format!("Most controls to list. Default {UI_DEFAULT_LIMIT}, maximum {UI_MAX_LIMIT}.")},
                },
            },
        }));
        tools.push(json!({"type": "computer_toolset_20260801"}));
    }
    if offered.memory {
        tools.push(json!({"type": memory::TOOL_TYPE, "name": memory::TOOL_NAME}));
    }
    if offered.skills {
        tools.push(skill_definition());
    }
    if offered.web {
        let dynamic = model.dynamic_web;
        let (search, fetch) = if dynamic {
            ("web_search_20260209", "web_fetch_20260209")
        } else {
            ("web_search_20250305", "web_fetch_20250910")
        };
        tools.push(json!({"type": search, "name": "web_search"}));
        tools.push(json!({"type": fetch, "name": "web_fetch"}));
    }
    if let Some(snapshot) = mcp {
        // A read-only run is offered only the tools the server marks read-only.
        let connected: Vec<mcp::McpTool> = snapshot
            .tools()
            .into_iter()
            .filter(|tool| mode != RunMode::ReadOnly || tool.read_only)
            .collect();
        if !connected.is_empty() && snapshot.wants_search() && model.tool_search {
            // The search tool and its deferred definitions stay the same for the whole task,
            // and a deferred definition costs no tokens until a search finds it.
            tools.push(tool_search_definition());
            tools.extend(connected.iter().map(|tool| {
                let mut definition = tool.definition();
                definition["defer_loading"] = json!(true);
                definition
            }));
        } else {
            tools.extend(connected.iter().map(mcp::McpTool::definition));
        }
    }
    tools
}

/// Anthropic's tool search tool.
pub(super) fn tool_search_definition() -> Value {
    json!({"type": TOOL_SEARCH_TYPE, "name": TOOL_SEARCH_TOOL})
}

/// Whether the connected tools are searched instead of listed: there are too
/// many, and the model can search. Where it cannot, every tool is listed.
pub(super) fn use_tool_search(settings: &Settings, snapshot: &McpSnapshot, offered: usize) -> bool {
    offered > 0 && snapshot.wants_search() && tool_search_supported(&settings.model)
}

fn delegate_definition(settings: &Settings) -> Value {
    json!({
        "name": DELEGATE_TOOL,
        "description": format!(
            "Hand independent pieces of the task to helper agents that work at the same time, and get each \
             helper's final report back when all have finished. Each helper is a separate conversation that \
             sees only its brief, works in the same working folder with your tools (no questions to the user, \
             no screen, no plan, no further helpers; memory and skills are read-only) and ends with a report. \
             Everything a helper spends counts toward this task's budget. Up to {} helpers run at once and \
             this task may start {} in total. Use it for independent sub-tasks, broad searches, or work whose \
             intermediate output would flood this conversation. Do not use it for small tasks, for steps that \
             depend on each other, or for anything that needs the screen. Briefs must be self-contained: say \
             what to do, where, what to produce and how to report, because a helper knows nothing else. Give \
             helpers that change files their own `paths` so they do not collide.",
            settings.agents.max_parallel, settings.agents.max_per_task
        ),
        "input_schema": {
            "type": "object",
            "properties": {
                "helpers": {
                    "type": "array",
                    "description": "The helpers to start, all in this one call.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": {"type": "string", "description": "A short name for the piece of work (up to 60 characters)."},
                            "brief": {"type": "string", "description": "Complete instructions for this helper, written so they stand on their own."},
                            "paths": {
                                "type": "array",
                                "items": {"type": "string"},
                                "description": "Optional: files or folders only this helper may change. Two helpers may not own the same place.",
                            },
                        },
                        "required": ["title", "brief"],
                    },
                },
            },
            "required": ["helpers"],
        },
    })
}

fn backlog_definition() -> Value {
    json!({
        "name": BACKLOG_TOOL,
        "description": format!(
            "Add a follow-up to the user's backlog as a suggestion: a natural next step you noticed that the \
             user did not ask for. It changes nothing by itself; the user decides whether to start it. Use it \
             at the end of a task, at most {MAX_BACKLOG_PER_RUN} times per task, only for concrete and useful \
             steps, never for what you already did or for something already on the list. Needs no approval."
        ),
        "input_schema": {
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "What to do, in one line (up to 120 characters)."},
                "detail": {"type": "string", "description": "Optional: why, and what a good start would be (up to 1000 characters)."},
            },
            "required": ["title"],
        },
    })
}

fn schedule_definition() -> Value {
    json!({
        "name": SCHEDULE_TOOL,
        "description": "Set up work that runs on its own on a schedule. Use it only when the user asks for \
            something recurring or at a later time. Every schedule needs the user's approval first, and each run \
            starts a new conversation that spends money. The time is the user's local time.",
        "input_schema": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "A short name; titles the conversations it starts."},
                "prompt": {"type": "string", "description": "What to do each time, written so it stands on its own."},
                "rule": {
                    "type": "object",
                    "description": "One of: {\"kind\":\"once\",\"at\":\"2026-12-01T09:00\"}, {\"kind\":\"daily\",\"time\":\"09:00\"}, {\"kind\":\"weekly\",\"days\":[1,3,5],\"time\":\"09:00\"} (1 = Monday ... 7 = Sunday), {\"kind\":\"interval\",\"minutes\":120} (at least 15).",
                },
            },
            "required": ["name", "prompt", "rule"],
        },
    })
}

fn watcher_definition() -> Value {
    json!({
        "name": WATCHER_TOOL,
        "description": "Set up a watcher. A `folder` watcher reports new or changed files in a folder at each \
            periodic check. A `check` runs a prompt on an interval as a quiet, read-only task that says \
            something only when it finds something noteworthy. Every watcher needs the user's approval first.",
        "input_schema": {
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "kind": {"type": "string", "enum": ["folder", "check"]},
                "path": {"type": "string", "description": "`folder`: the folder to watch."},
                "glob": {"type": "string", "description": "`folder`: optional file pattern such as *.pdf."},
                "prompt": {"type": "string", "description": "`check`: what to look for."},
                "every_minutes": {"type": "integer", "description": "`check`: minutes between runs (at least 15)."},
            },
            "required": ["name", "kind"],
        },
    })
}

fn skill_definition() -> Value {
    json!({
        "name": skills::TOOL_NAME,
        "description": format!(
            "Open, save or delete skills: working procedures saved from earlier tasks. The system prompt lists \
             the saved skills. Use `view` to read one before working, `save` to create a skill or replace an \
             existing one with a better version, and `delete` to remove one that is wrong or obsolete. A skill \
             has a short name, a one-line description of what it does and when to use it, and Markdown \
             instructions (what it is for, prerequisites, exact steps or commands, pitfalls). Names use lowercase \
             letters, digits and hyphens (up to {} characters); descriptions are up to {} characters; \
             instructions up to {} KB. A skill may also carry supporting text files, which `view` lists; read one \
             with `view` and `path`.",
            skills::MAX_NAME_CHARS,
            skills::MAX_DESCRIPTION_CHARS,
            skills::MAX_BODY_BYTES / 1024
        ),
        "input_schema": {
            "type": "object",
            "properties": {
                "command": {"type": "string", "enum": ["view", "save", "delete"]},
                "name": {"type": "string", "description": "The skill's name."},
                "path": {"type": "string", "description": "`view` only: a supporting file of the skill to read (listed when you view the skill)."},
                "description": {"type": "string", "description": "`save` only: one line saying what the skill does and when to use it."},
                "content": {"type": "string", "description": "`save` only: the Markdown instructions, without a frontmatter block."},
            },
            "required": ["command", "name"],
        },
    })
}

/// Per-task state for tools.
#[derive(Default)]
pub(super) struct TaskState {
    /// Answer to the once-per-task screen approval.
    desktop_approved: Option<bool>,
    /// Held while this task uses the screen.
    desktop_guard: Option<OwnedMutexGuard<()>>,
    /// The task has read content from outside (web, MCP, the screen) that
    /// could carry planted instructions.
    outside_content: bool,
    /// Number the next saved screenshot gets.
    next_screen: u32,
    /// Kinds of action the user allowed for the rest of the conversation.
    session_rules: Vec<RuleSpec>,
    /// Keeps the `notify` tool within its limits.
    notes: notice::Limiter,
    /// Follow-ups this run added to the backlog.
    backlog_added: usize,
    /// Helpers this run has started.
    helpers: usize,
    /// A tool that can change things ran in this run.
    changed_things: bool,
    /// The newest report; cleared when something is changed after it.
    report: Option<WorkReport>,
    /// The images and documents the conversation carries, which every request sends again.
    pub(super) media: media::Tracker,
}

impl TaskState {
    pub(super) fn new(next_screen: u32, session_rules: Vec<RuleSpec>) -> Self {
        Self { next_screen, session_rules, ..Self::default() }
    }

    pub(super) fn saw_outside_content(&mut self) {
        self.outside_content = true;
    }

    pub(super) fn saw_outside(&self) -> bool {
        self.outside_content
    }

    pub(super) fn helpers_started(&self) -> usize {
        self.helpers
    }

    pub(super) fn add_helpers(&mut self, count: usize) {
        self.helpers += count;
    }

    pub(super) fn changed_things(&self) -> bool {
        self.changed_things
    }

    pub(super) fn take_report(&mut self) -> Option<WorkReport> {
        self.report.take()
    }

    pub(super) fn session_rules(&self) -> &[RuleSpec] {
        &self.session_rules
    }

    pub(super) fn add_session_rule(&mut self, rule: RuleSpec) {
        if !self.session_rules.contains(&rule) {
            self.session_rules.push(rule);
        }
    }
}

/// Server tool results that bring outside content into the conversation.
pub(super) fn is_outside_result(kind: &str) -> bool {
    matches!(kind, "web_search_tool_result" | "web_fetch_tool_result")
}

/// Whether a stored conversation already took in outside content. Counts
/// calls rather than results, so it errs on the side of asking.
pub(super) fn has_outside_content(messages: &[Message]) -> bool {
    messages.iter().filter(|m| m.role == Role::Assistant).flat_map(|m| &m.content).any(|block| {
        if is_outside_result(block.kind()) {
            return true;
        }
        block.as_tool_use().is_some_and(|tool| {
            tool.name.starts_with(mcp::TOOL_PREFIX)
                || tool.name == UI_TOOL
                || tool.name == DELEGATE_TOOL
                || (tool.toolset == Some(COMPUTER_TOOLSET)
                    && matches!(tool.name, "screenshot" | "zoom"))
        })
    })
}

/// What a run knows about protecting Kairos's own state.
#[derive(Clone)]
pub(super) struct Safety {
    /// Places commands and editor calls must not reach unnoticed.
    pub guard: Protected,
    /// When the run started: scripts changed since then are read before they run.
    pub run_start: std::time::SystemTime,
    /// The files and folders compared after commands that run code.
    pub watched: Vec<PathBuf>,
}

pub(super) struct Context<'a, H> {
    pub settings: &'a Settings,
    pub toolbox: &'a Toolbox,
    /// The connected tools as they were when the task started.
    pub mcp: Option<&'a McpSnapshot>,
    pub host: &'a H,
    pub editor: &'a editor::Editor,
    pub workdir: &'a Path,
    /// Name of the task directory, recorded with memory writes.
    pub task_id: &'a str,
    /// Where screenshots are kept (`<task dir>/screens`).
    pub screens_dir: PathBuf,
    /// Emergency stop presses counted before the task started.
    pub stop_baseline: u64,
    /// Set while this task holds the screen, so the end of its use is reported once.
    pub screen_in_use: &'a AtomicBool,
    /// Stored "always allow" rules.
    pub rules: RuleStore,
    /// Places no rule may cover: the data and config folders.
    pub protected: Vec<PathBuf>,
    pub mode: RunMode,
    /// The data directory, where the backlog, schedules and watchers live.
    pub data_root: PathBuf,
    /// The call comes from a helper: memory and skills are read-only, and
    /// rules chosen for the conversation are looked up in the host as well.
    pub is_helper: bool,
    pub safety: Safety,
}

impl<H> Context<'_, H> {
    /// Why the task must stop, if the emergency shortcut was pressed.
    pub(super) fn stop_requested(&self) -> Option<String> {
        let desktop = self.toolbox.desktop.as_ref()?;
        (desktop.stop_presses() != self.stop_baseline)
            .then(|| "Stopped with the emergency shortcut (Ctrl+Alt+Esc).".to_owned())
    }
}

/// Result of one tool call.
pub(super) enum Step {
    Done {
        content: Value,
        is_error: bool,
    },
    /// End the whole task.
    Stop(String),
}

fn text(content: impl Into<String>, is_error: bool) -> Step {
    Step::Done { content: Value::String(content.into()), is_error }
}

impl From<Result<String, String>> for Step {
    fn from(result: Result<String, String>) -> Self {
        match result {
            Ok(content) => text(content, false),
            Err(content) => text(content, true),
        }
    }
}

/// Name and summary shown to the user for a tool call.
pub(super) fn describe(tool: &ToolUse<'_>) -> (String, String) {
    let field = |key: &str| tool.input.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    if tool.toolset == Some(COMPUTER_TOOLSET) {
        let summary = Action::parse(tool.name, tool.input)
            .map(|a| a.summary())
            .unwrap_or_else(|_| tool.name.to_owned());
        return (COMPUTER_TOOLSET.to_owned(), summary);
    }
    if let Some(rest) = tool.name.strip_prefix(mcp::TOOL_PREFIX) {
        let label = rest.replacen("__", ": ", 1);
        let args = preview(&tool.input.to_string(), 120);
        return ("mcp".to_owned(), format!("{label} {args}"));
    }
    let summary = match tool.name {
        SHELL_TOOL | WSL_TOOL => field("command"),
        editor::TOOL_NAME => {
            editor::Command::parse(tool.input).map(|c| c.summary()).unwrap_or_default()
        }
        reader::TOOL_NAME => reader::summary(tool.input),
        ASK_TOOL => field("question"),
        NOTIFY_TOOL => field("title"),
        report::TOOL => format!("{} {}", field("status"), preview(&field("did"), 120)),
        PLAN_TOOL => plan::parse(tool.input).map(|steps| plan::summary(&steps)).unwrap_or_default(),
        UI_TOOL => "list controls of the window in front".to_owned(),
        BACKLOG_TOOL | SCHEDULE_TOOL | WATCHER_TOOL => field("title") + &field("name"),
        memory::TOOL_NAME => {
            let path = field("path");
            let path = if path.is_empty() { field("old_path") } else { path };
            format!("{} {path}", field("command"))
        }
        skills::TOOL_NAME => format!("{} {}", field("command"), field("name")),
        DELEGATE_TOOL => delegate_summary(tool.input),
        _ => String::new(),
    };
    (tool.name.to_owned(), summary)
}

fn delegate_summary(input: &Value) -> String {
    let titles: Vec<&str> = input
        .get("helpers")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|h| h.get("title").and_then(Value::as_str)).collect())
        .unwrap_or_default();
    format!("{} helpers: {}", titles.len(), preview(&titles.join(", "), 200))
}

fn preview(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Runs one tool call.
pub(super) async fn execute<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    tool: &ToolUse<'_>,
) -> Step {
    announced(ctx, tool, dispatch(ctx, state, tool)).await
}

/// Whether a call can change something outside the conversation: the shell, edits, screen
/// actions, connected tools that are not read-only, helpers, schedules and watchers. Notes in
/// memory and skills are the assistant's own bookkeeping and do not count; neither do reading,
/// searching, asking, planning or notifying.
fn changes_things(mcp: Option<&McpSnapshot>, tool: &ToolUse<'_>) -> bool {
    if tool.toolset == Some(COMPUTER_TOOLSET) {
        return Action::parse(tool.name, tool.input).is_ok_and(|action| !action.is_observation());
    }
    if tool.name.starts_with(mcp::TOOL_PREFIX) {
        return mcp.and_then(|snapshot| snapshot.find(tool.name)).is_none_or(|t| !t.read_only);
    }
    match tool.name {
        SHELL_TOOL | WSL_TOOL | DELEGATE_TOOL | SCHEDULE_TOOL | WATCHER_TOOL => true,
        editor::TOOL_NAME => {
            editor::Command::parse(tool.input).is_ok_and(|command| command.writes())
        }
        _ => false,
    }
}

/// Notes a call before it runs: a call that changes things means the run has to report, and
/// makes an earlier report out of date.
pub(super) fn track<H>(ctx: &Context<'_, H>, state: &mut TaskState, tool: &ToolUse<'_>) {
    if changes_things(ctx.mcp, tool) {
        state.changed_things = true;
        state.report = None;
    }
}

/// Tools a helper may not use, whatever it was offered.
fn closed_to_helpers(name: &str) -> bool {
    matches!(
        name,
        ASK_TOOL
            | PLAN_TOOL
            | NOTIFY_TOOL
            | report::TOOL
            | BACKLOG_TOOL
            | SCHEDULE_TOOL
            | WATCHER_TOOL
            | UI_TOOL
            | DELEGATE_TOOL
    )
}

/// Tells the host a call started, waits for `run`, and tells it how the call ended.
pub(super) async fn announced<H: Host>(
    ctx: &Context<'_, H>,
    tool: &ToolUse<'_>,
    run: impl Future<Output = Step>,
) -> Step {
    let (name, summary) = describe(tool);
    ctx.host.event(AgentEvent::ToolStarted { name: &name, summary: &summary });
    let step = run.await;
    if let Step::Done { content, is_error } = &step {
        let output = match content {
            Value::String(text) => preview(text, PREVIEW_CHARS),
            Value::Array(blocks) => blocks
                .iter()
                .map(|block| match block.get("type").and_then(Value::as_str) {
                    Some("text") => preview(block["text"].as_str().unwrap_or(""), PREVIEW_CHARS),
                    Some("image") => "[image]".to_owned(),
                    Some("document") => "[document]".to_owned(),
                    _ => String::new(),
                })
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        };
        ctx.host.event(AgentEvent::ToolFinished { ok: !is_error, output: &output });
    }
    step
}

async fn dispatch<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    tool: &ToolUse<'_>,
) -> Step {
    if ctx.is_helper && (closed_to_helpers(tool.name) || tool.toolset == Some(COMPUTER_TOOLSET)) {
        return text(
            format!(
                "`{}` is not available to helpers. Put what you need from the user or the lead in your final report.",
                tool.name
            ),
            true,
        );
    }
    if tool.toolset == Some(COMPUTER_TOOLSET) {
        run_computer(ctx, state, tool.name, tool.input).await
    } else if tool.name.starts_with(mcp::TOOL_PREFIX) {
        let step = run_mcp(ctx, state, tool.name, tool.input).await;
        // A connected tool that may change things can reach the protected files too.
        let read_only =
            ctx.mcp.and_then(|snapshot| snapshot.find(tool.name)).is_some_and(|t| t.read_only);
        match (step, read_only) {
            (Step::Done { content, is_error }, false) => match tamper_notice(ctx) {
                Some(notice) => Step::Done { content: append_note(content, &notice), is_error },
                None => Step::Done { content, is_error },
            },
            (step, _) => step,
        }
    } else {
        match tool.name {
            SHELL_TOOL => run_shell(ctx, state, tool.input, false).await.into(),
            WSL_TOOL => run_shell(ctx, state, tool.input, true).await.into(),
            editor::TOOL_NAME => run_editor(ctx, state, tool.input).await.into(),
            reader::TOOL_NAME => run_read_file(ctx, state, tool.input).await,
            ASK_TOOL => ask_user(ctx, tool.input).await.into(),
            PLAN_TOOL => update_plan(ctx, tool.input).into(),
            NOTIFY_TOOL => notify_user(ctx, state, tool.input).into(),
            report::TOOL => record_report(state, tool.input).into(),
            memory::TOOL_NAME => run_memory(ctx, state, tool.input).await,
            skills::TOOL_NAME => run_skill(ctx, state, tool.input).await.into(),
            UI_TOOL => run_ui_elements(ctx, state, tool.input).await,
            BACKLOG_TOOL => add_backlog(ctx, state, tool.input).into(),
            SCHEDULE_TOOL => create_schedule(ctx, state, tool.input).await.into(),
            WATCHER_TOOL => create_watcher(ctx, state, tool.input).await.into(),
            other => text(format!("Unknown tool `{other}`."), true),
        }
    }
}

/// Asks the user about an action unless a rule already covers it. `probe`
/// describes the action for rule matching; `request.offer` is what the user
/// may remember. Returns whether the action may go ahead.
async fn confirm<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    request: ApprovalRequest,
    probe: Option<Probe<'_>>,
) -> bool {
    if let Some(probe) = &probe {
        // Rules a helper (or the parent) allowed for the conversation reach the others as well.
        let shared = if ctx.is_helper { ctx.host.task_rules() } else { Vec::new() };
        if let Some(rule) =
            state.session_rules.iter().chain(shared.iter()).find(|rule| rule.matches(probe))
        {
            ctx.host.event(AgentEvent::AutoApproved {
                action: &request.action,
                rule,
                scope: RuleScope::Task,
            });
            return true;
        }
        // Rules the user saved for their own tasks do not cover a task Kairos started itself.
        let saved =
            (ctx.mode != RunMode::SelfStarted).then(|| ctx.rules.find_and_use(probe)).flatten();
        if let Some(stored) = saved {
            ctx.host.event(AgentEvent::AutoApproved {
                action: &request.action,
                rule: &stored.spec,
                scope: RuleScope::Saved,
            });
            return true;
        }
    }
    let decision = ctx.host.decide(&request).await;
    let Some(offer) = request.offer else { return decision != Decision::Deny };
    match decision {
        Decision::Deny => false,
        Decision::Allow => true,
        Decision::AllowForTask => {
            remember_for_task(ctx, state, offer.spec);
            true
        }
        Decision::AllowAlways => {
            if offer.always {
                match ctx.rules.add(offer.spec.clone()) {
                    Ok(_) => return true,
                    // Holds for the rest of this conversation instead.
                    Err(error) => tracing::warn!(%error, "cannot save the rule"),
                }
            }
            remember_for_task(ctx, state, offer.spec);
            true
        }
    }
}

fn remember_for_task<H: Host>(ctx: &Context<'_, H>, state: &mut TaskState, spec: RuleSpec) {
    ctx.host.remember_for_task(&spec);
    if !state.session_rules.contains(&spec) {
        state.session_rules.push(spec);
    }
}

fn declined() -> String {
    "The user declined this action. Do not try it again; take another approach, or explain in your report what is blocked.".to_owned()
}

/// Whether shell commands run in process isolation for this run.
pub(super) fn isolation_active(settings: &Settings, toolbox: &Toolbox) -> bool {
    settings.security.isolation == IsolationMode::Auto && toolbox.isolation.status().is_available()
}

/// Reads a command the way the settings ask: which kinds of action it takes,
/// and which reasons always need approval.
fn review<H>(ctx: &Context<'_, H>, command: &str) -> policy::Review {
    let security = &ctx.settings.security;
    policy::review_command(
        command,
        &ReviewContext {
            workdir: ctx.workdir,
            run_start: Some(ctx.safety.run_start),
            extended: security.classifier == ClassifierMode::Extended,
            protected: security.protect_state.then_some(&ctx.safety.guard),
        },
    )
}

/// The network an isolated command gets.
fn isolation_network(settings: &Settings) -> Network {
    match settings.security.isolation_network {
        IsolationNetwork::Allow => Network::Allow,
        IsolationNetwork::Deny => Network::Deny,
        IsolationNetwork::Listed => Network::Only(settings.security.isolation_hosts.clone()),
    }
}

/// Text appended to an isolated command's failure, so the model knows why and what to do.
const ISOLATION_HINT: &str = "[This command ran in process isolation: only the working folder can be written and \
the Kairos data folder is hidden. If it has to change something elsewhere, call `shell` again with \
`outside_sandbox: true`; the user is asked first.]";

async fn run_shell<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
    wsl: bool,
) -> Result<String, String> {
    if ctx.mode == RunMode::ReadOnly {
        return Err(READ_ONLY_REFUSAL.to_owned());
    }
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .filter(|c| !c.trim().is_empty())
        .ok_or("`command` must be a non-empty string.")?;
    let timeout = input
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .map(|secs| Duration::from_secs(secs.clamp(1, MAX_SHELL_TIMEOUT_SECS)))
        .unwrap_or(ctx.settings.shell_timeout);

    let distro = match (wsl, &ctx.toolbox.wsl) {
        (true, Some(found)) => Some(found.distro.as_str()),
        (true, None) => return Err("The bash tool (WSL) is not available.".to_owned()),
        (false, _) => None,
    };
    let shell_label = match distro {
        Some(distro) => format!("bash in WSL ({distro})"),
        None => shell::shell_name().to_owned(),
    };
    let reviewed = review(ctx, command);
    let found = reviewed.categories;
    let mut reasons: Vec<String> = found
        .iter()
        .filter(|category| ctx.settings.require_approval.contains(category))
        .map(|category| category.to_string())
        .collect();
    // Reasons of their own: always asked, whatever the settings say, and no rule covers them.
    reasons.extend(reviewed.concerns.iter().map(|concern| concern.reason().to_owned()));
    let flagged = !reviewed.concerns.is_empty();
    // Commands that need approval for a real reason cannot stay inside isolation, and a
    // command may ask to leave it; both are said on the approval card.
    let isolated = !wsl && isolation_active(ctx.settings, ctx.toolbox);
    let asks_to_leave =
        isolated && input.get("outside_sandbox").and_then(Value::as_bool) == Some(true);
    if asks_to_leave {
        reasons.push(LEAVES_ISOLATION.to_owned());
    }
    let leaves_isolation = isolated && !reasons.is_empty();
    let every_command = reasons.is_empty() && ctx.settings.shell_approval == ShellApproval::Ask;
    if every_command {
        reasons.push("every shell command needs approval".to_owned());
    }
    if !reasons.is_empty() {
        // Rules never override a review of every command, a flagged command, or a request to leave isolation.
        let rules_apply =
            ctx.settings.shell_approval == ShellApproval::Auto && !flagged && !asks_to_leave;
        let offer = match (rules_apply, wsl) {
            (false, _) => None,
            (true, false) => rules::offer_shell(command, &found),
            (true, true) => rules::offer_wsl_shell(command, &found),
        };
        let place = if leaves_isolation { " (outside isolation)" } else { "" };
        let request = ApprovalRequest {
            action: format!("Run in {shell_label}{place}: {command}"),
            reasons,
            offer,
        };
        let probe = rules_apply.then_some(if wsl {
            Probe::WslShell { command, categories: &found }
        } else {
            Probe::Shell { command, categories: &found }
        });
        if !confirm(ctx, state, request, probe).await {
            return Err(declined());
        }
    }

    let contained = isolated && !leaves_isolation;
    let result = match distro {
        Some(distro) => shell::run_wsl(distro, command, ctx.workdir, timeout).await,
        None if contained => {
            ctx.toolbox
                .isolation
                .run(IsolatedRun {
                    command,
                    workdir: ctx.workdir,
                    writable: vec![ctx.workdir.to_path_buf()],
                    denied: ctx.protected.clone(),
                    network: isolation_network(ctx.settings),
                    timeout,
                })
                .await
        }
        None => shell::run(command, ctx.workdir, timeout).await,
    };
    let outcome = match result {
        Ok(output) if output.timed_out => Err(output.render(timeout)),
        Ok(output) => {
            let mut text = output.render(timeout);
            if contained && !output.success() {
                text.push('\n');
                text.push_str(ISOLATION_HINT);
            }
            Ok(text)
        }
        Err(error) => Err(format!("Cannot start {shell_label}: {error}")),
    };
    with_tamper_notice(ctx, outcome)
}

/// The reason shown when a command is allowed to leave process isolation.
const LEAVES_ISOLATION: &str = "runs outside isolation";

/// Compares the protected files after a call that ran code, tells the user
/// about any change nobody announced, and tells the model.
fn tamper_notice<H: Host>(ctx: &Context<'_, H>) -> Option<String> {
    if !ctx.settings.security.tamper_check || ctx.safety.watched.is_empty() {
        return None;
    }
    let mut kinds: Vec<&str> = Vec::new();
    for report in trust::scan(&ctx.safety.watched) {
        match report {
            trust::Report::Tampered(change) => {
                security::record(
                    &ctx.data_root,
                    &LogEntry::new(
                        "tamper",
                        change.kind,
                        &change.files,
                        Some(ctx.task_id),
                        Some(change.id),
                    ),
                );
                ctx.host.event(AgentEvent::Tamper {
                    id: change.id,
                    kind: change.kind.as_str(),
                    files: &change.files,
                    can_restore: change.can_restore,
                });
                kinds.push(change.kind.as_str());
            }
            trust::Report::Adopted(change) => security::record(
                &ctx.data_root,
                &LogEntry::new("edited", change.kind, &change.files, None, None),
            ),
        }
    }
    (!kinds.is_empty()).then(|| {
        format!(
            "[Kairos notice: that call changed Kairos's own protected files ({}). The user has been \
             alerted. Until they decide, Kairos will not trust the changed files: do not rely on them \
             and do not edit them again.]",
            kinds.join(", ")
        )
    })
}

/// Adds a line of text to a tool result's content.
fn append_note(content: Value, note: &str) -> Value {
    match content {
        Value::String(text) => Value::String(format!("{text}\n{note}")),
        Value::Array(mut blocks) => {
            blocks.push(json!({"type": "text", "text": note}));
            Value::Array(blocks)
        }
        other => other,
    }
}

/// Adds the tamper notice, if there is one, to a tool result.
fn with_tamper_notice<H: Host>(
    ctx: &Context<'_, H>,
    result: Result<String, String>,
) -> Result<String, String> {
    let Some(notice) = tamper_notice(ctx) else { return result };
    match result {
        Ok(text) => Ok(format!("{text}\n{notice}")),
        Err(text) => Err(format!("{text}\n{notice}")),
    }
}

async fn run_editor<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Result<String, String> {
    let command = editor::Command::parse(input)?;
    let target = ctx.editor.resolve(command.path());
    // Kairos's own state (reads too: the access token lives there) always asks, and no rule covers it.
    if ctx.settings.security.protect_state && ctx.safety.guard.contains_path(&target) {
        if ctx.mode == RunMode::ReadOnly {
            return Err(READ_ONLY_REFUSAL.to_owned());
        }
        let request = ApprovalRequest {
            action: format!("File editor: {}", command.summary()),
            reasons: vec![Concern::Protected.reason().to_owned()],
            offer: None,
        };
        if !confirm(ctx, state, request, None).await {
            return Err(declined());
        }
    } else if command.writes() && !ctx.editor.is_inside_root(&target) {
        if ctx.mode == RunMode::ReadOnly {
            return Err(READ_ONLY_REFUSAL.to_owned());
        }
        let request = ApprovalRequest {
            action: format!("File editor: {}", command.summary()),
            reasons: vec!["writes outside the working directory".to_owned()],
            offer: rules::offer_folder(&target, &ctx.protected),
        };
        let probe = Probe::Folder { target: &target, protected: &ctx.protected };
        if !confirm(ctx, state, request, Some(probe)).await {
            return Err(declined());
        }
    }
    let result = ctx.editor.execute(&command);
    if command.writes() { with_tamper_notice(ctx, result) } else { result }
}

/// `read_file`: a document in the form the model can use. Kairos's own state asks first, as for
/// the editor; everything else may be read from anywhere the owner's account can reach.
async fn run_read_file<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Step {
    let native_pdf = models::find(&ctx.settings.model).document_tool_results;
    let (path, options) = match reader::parse_input(input, native_pdf) {
        Ok(parsed) => parsed,
        Err(error) => return text(error, true),
    };
    let target = ctx.editor.resolve(&path);
    if ctx.settings.security.protect_state && ctx.safety.guard.contains_path(&target) {
        if ctx.mode == RunMode::ReadOnly {
            return text(READ_ONLY_REFUSAL.to_owned(), true);
        }
        let request = ApprovalRequest {
            action: format!("Read file: {path}"),
            reasons: vec![Concern::Protected.reason().to_owned()],
            offer: None,
        };
        if !confirm(ctx, state, request, None).await {
            return text(declined(), true);
        }
    }
    let read = {
        let (target, options) = (target.clone(), options.clone());
        tokio::task::spawn_blocking(move || reader::read(&target, &options))
    };
    let output = match read.await {
        Ok(Ok(output)) => output,
        Ok(Err(message)) => return text(message, true),
        Err(error) => return text(format!("The reader crashed: {error}"), true),
    };
    // Every request carries all earlier images and documents again, those of earlier runs and
    // the owner's attachments included; past the request limits a PDF comes as text instead.
    let added = media::Usage { bytes: output.media_bytes(), pages: output.document_pages() };
    let output = if output.document_pages() > 0 && !state.media.has_room(added) {
        let options = reader::Options { native_pdf: false, ..options };
        match tokio::task::spawn_blocking(move || reader::read(&target, &options)).await {
            Ok(Ok(mut text_only)) => {
                let held = state.media.usage;
                text_only.parts.insert(
                    0,
                    reader::Part::Text(format!(
                        "[This conversation already holds {} MB of documents and images ({} PDF page{}), so this PDF is given as extracted text.]",
                        held.bytes * 3 / 4 / (1024 * 1024),
                        held.pages,
                        if held.pages == 1 { "" } else { "s" }
                    )),
                );
                text_only
            }
            Ok(Err(message)) => return text(message, true),
            Err(error) => return text(format!("The reader crashed: {error}"), true),
        }
    } else {
        output
    };
    state.media.add(media::Usage { bytes: output.media_bytes(), pages: output.document_pages() });
    Step::Done { content: output.to_content(), is_error: false }
}

async fn ask_user<H: Host>(ctx: &Context<'_, H>, input: &Value) -> Result<String, String> {
    let question = input
        .get("question")
        .and_then(Value::as_str)
        .filter(|q| !q.trim().is_empty())
        .ok_or("`question` must be a non-empty string.")?;
    match ctx.host.ask(question).await {
        Some(answer) if !answer.trim().is_empty() => Ok(answer),
        _ => Err("The user is not available to answer. Continue with your best judgment and state the assumption in your final report.".to_owned()),
    }
}

fn notify_user<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Result<String, String> {
    let note = notice::parse(input)?;
    state.notes.admit(Instant::now())?;
    ctx.host.event(AgentEvent::Notice { title: &note.title, body: &note.body });
    Ok("The user was notified.".to_owned())
}

const UNTRUSTED_FILE: &str = "Not available: this file was changed by a command, not by Kairos or the user, and it is not trusted until the user confirms the change.";

const HELPER_READ_ONLY: &str = "Not allowed: memory and skills are read-only for helpers. Put what is worth keeping in your final report; the lead decides what to save.";

const READ_ONLY_REFUSAL: &str = "Not allowed: this is a read-only background check. It can read, search and notify, but it cannot change anything.";

fn add_backlog<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Result<String, String> {
    let title = input
        .get("title")
        .and_then(Value::as_str)
        .map(|t| one_line(t, 200))
        .filter(|t| !t.is_empty())
        .ok_or("`title` must be a non-empty string.")?;
    let detail = input.get("detail").and_then(Value::as_str).unwrap_or("");
    if state.backlog_added >= MAX_BACKLOG_PER_RUN {
        return Err(format!(
            "Not added: a task may add at most {MAX_BACKLOG_PER_RUN} follow-ups. Put the rest in your final report."
        ));
    }
    let store = BacklogStore::new(&ctx.data_root);
    if store.knows(&title) {
        return Err(
            "Not added: the list already has a similar item, or the user already decided about one."
                .to_owned(),
        );
    }
    let source = if ctx.mode == RunMode::ReadOnly { Source::Watcher } else { Source::Claude };
    let mut item = NewItem::suggestion(source, &title, detail);
    item.task_id = Some(ctx.task_id.to_owned());
    let added = store
        .add(item, &Origin::claude(ctx.task_id), chrono::Utc::now())
        .map_err(|error| format!("Not added: {error}."))?;
    state.backlog_added += 1;
    ctx.host.event(AgentEvent::BacklogAdded { id: &added.id, title: &added.title });
    Ok("Added to the backlog as a suggestion. The user decides whether to start it.".to_owned())
}

/// Asks the user to approve creating something that runs on its own. Always
/// asked, whatever the memory policy says and whether or not outside content
/// was read: these run unattended and spend money. Never remembered.
async fn approve_creation<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    action: String,
    reason: &str,
) -> Result<(), String> {
    let request = ApprovalRequest { action, reasons: vec![reason.to_owned()], offer: None };
    if confirm(ctx, state, request, None).await { Ok(()) } else { Err(declined()) }
}

async fn create_schedule<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Result<String, String> {
    if ctx.mode != RunMode::Normal {
        return Err("Not allowed in this kind of run.".to_owned());
    }
    let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("").trim().to_owned();
    let (name, prompt) = (text("name"), text("prompt"));
    if prompt.is_empty() {
        return Err("`prompt` must be a non-empty string.".to_owned());
    }
    let rule: Rule = serde_json::from_value(input.get("rule").cloned().unwrap_or(Value::Null))
        .map_err(|error| format!("`rule` is not valid: {error}"))?;
    let now = chrono::Utc::now();
    // Checked before asking, so the user is never asked about something that cannot be saved.
    rule.check(now, &chrono::Local).map_err(|error| format!("`rule` is not valid: {error}."))?;
    let action = format!(
        "Schedule \"{}\" ({}): {}",
        one_line(&name, 60),
        rule.describe(),
        preview(&one_line(&prompt, 600), MEMORY_PREVIEW_CHARS)
    );
    approve_creation(
        ctx,
        state,
        action,
        "creates a schedule that runs on its own and spends money",
    )
    .await?;
    let created = ScheduleStore::new(&ctx.data_root)
        .create(
            ScheduleSpec::new(&name, &prompt, rule),
            &Origin::claude(ctx.task_id),
            now,
            &chrono::Local,
        )
        .map_err(|error| format!("Not created: {error}."))?;
    Ok(format!("Schedule created: {} ({}).", created.name, created.rule.describe()))
}

async fn create_watcher<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Result<String, String> {
    if ctx.mode != RunMode::Normal {
        return Err("Not allowed in this kind of run.".to_owned());
    }
    let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("").trim().to_owned();
    let name = text("name");
    let optional = |value: String| Some(value).filter(|v| !v.is_empty());
    let (watch, summary) = match text("kind").as_str() {
        "folder" => {
            let path = text("path");
            let summary = format!("watch folder {path} {}", text("glob"));
            (WatchKind::Folder { path, glob: optional(text("glob")) }, summary)
        }
        "check" => {
            let minutes = input
                .get("every_minutes")
                .and_then(Value::as_u64)
                .and_then(|m| u32::try_from(m).ok())
                .ok_or("`every_minutes` must be a whole number of minutes.")?;
            let prompt = text("prompt");
            let summary = format!(
                "quiet read-only check every {minutes} minutes: {}",
                one_line(&prompt, 400)
            );
            (
                WatchKind::Check {
                    prompt,
                    every_minutes: minutes,
                    anchor: None,
                    project_id: None,
                    workdir: None,
                },
                summary,
            )
        }
        _ => return Err("`kind` must be `folder` or `check`.".to_owned()),
    };
    let store = WatcherStore::new(&ctx.data_root);
    let spec = WatcherSpec { name: name.clone(), enabled: true, watch, keep_runs: None };
    // The store checks the rest when it creates the watcher.
    if name.is_empty() {
        return Err("`name` must be a non-empty string.".to_owned());
    }
    let action =
        format!("Watcher \"{}\": {}", one_line(&name, 60), preview(&summary, MEMORY_PREVIEW_CHARS));
    approve_creation(
        ctx,
        state,
        action,
        "creates a watcher that runs on its own and may spend money",
    )
    .await?;
    let created = store
        .create(spec, &Origin::claude(ctx.task_id), chrono::Utc::now())
        .map_err(|error| format!("Not created: {error}."))?;
    Ok(format!("Watcher created: {}.", created.name))
}

/// Keeps the report for the end of the run. It changes nothing else.
fn record_report(state: &mut TaskState, input: &Value) -> Result<String, String> {
    let report = WorkReport::parse(input)?;
    state.report = Some(report);
    Ok("Report recorded. It is shown to the owner as written. Now close with one short message \
        that agrees with it."
        .to_owned())
}

fn update_plan<H: Host>(ctx: &Context<'_, H>, input: &Value) -> Result<String, String> {
    let steps = plan::parse(input)?;
    ctx.host.event(AgentEvent::Plan { steps: &steps });
    Ok(plan::acknowledge(&steps))
}

async fn run_memory<H: Host>(ctx: &Context<'_, H>, state: &mut TaskState, input: &Value) -> Step {
    let Some(root) = &ctx.toolbox.memory else {
        return text("Memory is turned off.", true);
    };
    // Notes are read by every later task, so a planted instruction would
    // persist. Malformed writes have no preview and fail below anyway.
    if ctx.mode == RunMode::ReadOnly && memory::write_preview(input, 1).is_some() {
        return text(READ_ONLY_REFUSAL.to_owned(), true);
    }
    if ctx.is_helper && memory::is_write(input) {
        return text(HELPER_READ_ONLY, true);
    }
    // A note that changed without Kairos or the user writing it is not read until confirmed.
    if let Some(path) = input.get("path").and_then(Value::as_str)
        && !memory::is_write(input)
        && trust::changed_files(root)
            .iter()
            .any(|file| file == memory::relative_path(path).trim_matches('/'))
    {
        return text(UNTRUSTED_FILE, true);
    }
    if let Some(preview) = memory::write_preview(input, MEMORY_PREVIEW_CHARS) {
        let reason = match ctx.settings.memory_approval {
            MemoryApproval::Auto => None,
            MemoryApproval::Ask => Some(("every memory write needs approval", true)),
            MemoryApproval::Guarded if state.outside_content => {
                Some(("memory write after reading web pages, connected tools or the screen", false))
            }
            MemoryApproval::Guarded => None,
        };
        if let Some((reason, rememberable)) = reason {
            // Never for a write after outside content, which may be planted.
            let request = ApprovalRequest {
                action: format!("Memory: {preview}"),
                reasons: vec![reason.to_owned()],
                offer: rememberable.then_some(RuleOffer { spec: RuleSpec::Memory, always: false }),
            };
            let probe = rememberable.then_some(Probe::Memory);
            if !confirm(ctx, state, request, probe).await {
                return text(declined(), true);
            }
        }
    }
    let mut store = memory::Memory::new(root.clone());
    if let Some(dir) = memory::history_dir(root) {
        store = store.with_history(memory::History {
            dir,
            time: chrono::Local::now().to_rfc3339(),
            task: Some(ctx.task_id.to_owned()),
            origin: Some("claude".to_owned()),
        });
    }
    match store.execute(input) {
        Ok(memory::Output::Text(output)) => text(output, false),
        Ok(memory::Output::Blocks(blocks)) => {
            Step::Done { content: Value::Array(blocks), is_error: false }
        }
        Err(error) => text(error, true),
    }
}

async fn run_skill<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Result<String, String> {
    let Some(root) = &ctx.toolbox.skills else {
        return Err("Skills are turned off.".to_owned());
    };
    // Skills are read by every later task, like memory notes, so they get
    // the same protection. Malformed changes have no preview and fail below.
    if ctx.mode == RunMode::ReadOnly && skills::write_preview(input, 1).is_some() {
        return Err(READ_ONLY_REFUSAL.to_owned());
    }
    if ctx.is_helper && skills::is_write(input) {
        return Err(HELPER_READ_ONLY.to_owned());
    }
    if let Some(name) = input.get("name").and_then(Value::as_str)
        && !skills::is_write(input)
        && trust::changed_files(root).iter().any(|file| file.split('/').next() == Some(name))
    {
        return Err(UNTRUSTED_FILE.to_owned());
    }
    if let Some(preview) = skills::write_preview(input, MEMORY_PREVIEW_CHARS) {
        let reason = match ctx.settings.memory_approval {
            MemoryApproval::Auto => None,
            MemoryApproval::Ask => Some(("every skill change needs approval", true)),
            MemoryApproval::Guarded if state.outside_content => {
                Some(("skill change after reading web pages, connected tools or the screen", false))
            }
            MemoryApproval::Guarded => None,
        };
        if let Some((reason, rememberable)) = reason {
            let request = ApprovalRequest {
                action: format!("Skill: {preview}"),
                reasons: vec![reason.to_owned()],
                offer: rememberable.then_some(RuleOffer { spec: RuleSpec::Memory, always: false }),
            };
            let probe = rememberable.then_some(Probe::Memory);
            if !confirm(ctx, state, request, probe).await {
                return Err(declined());
            }
        }
    }
    let mut store = skills::Skills::new(root.clone());
    if let Some(dir) = skills::history_dir(root) {
        store = store.with_history(memory::History {
            dir,
            time: chrono::Local::now().to_rfc3339(),
            task: Some(ctx.task_id.to_owned()),
            origin: Some("claude".to_owned()),
        });
    }
    store.execute(input)
}

async fn run_mcp<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    name: &str,
    input: &Value,
) -> Step {
    let Some(snapshot) = ctx.mcp else {
        return text("No MCP servers are connected.", true);
    };
    let Some(tool) = snapshot.find(name) else {
        return text(format!("No connected MCP tool named `{name}`."), true);
    };
    if ctx.mode == RunMode::ReadOnly && !tool.read_only {
        return text(READ_ONLY_REFUSAL.to_owned(), true);
    }
    let approval = ctx
        .settings
        .mcp_approval
        .get(&tool.server)
        .copied()
        .unwrap_or(ctx.settings.mcp_default_approval);
    let reason = match approval {
        McpApproval::Auto => None,
        McpApproval::Ask => Some("every call to this connected tool needs approval"),
        McpApproval::ReadOnly if tool.read_only => None,
        McpApproval::ReadOnly => Some("connected tool that may change things"),
    };
    if let Some(reason) = reason {
        let spec = RuleSpec::Mcp { server: tool.server.clone(), tool: tool.name.clone() };
        let request = ApprovalRequest {
            action: format!("{} › {} {}", tool.server, tool.name, preview(&input.to_string(), 300)),
            reasons: vec![reason.to_owned()],
            offer: Some(RuleOffer { spec, always: true }),
        };
        let probe = Probe::Mcp { server: &tool.server, tool: &tool.name };
        if !confirm(ctx, state, request, Some(probe)).await {
            return text(declined(), true);
        }
    }
    match snapshot.call(name, input, ctx.settings.mcp_timeout).await {
        Ok(output) => {
            state.saw_outside_content();
            Step::Done { content: Value::Array(output.content), is_error: output.is_error }
        }
        Err(error) => text(error, true),
    }
}

/// Runs a blocking desktop call off the async runtime.
async fn blocking<T: Send + 'static>(
    desktop: &Arc<dyn Desktop>,
    f: impl FnOnce(&dyn Desktop) -> Result<T, DesktopError> + Send + 'static,
) -> Result<T, String> {
    let desktop = desktop.clone();
    tokio::task::spawn_blocking(move || f(desktop.as_ref()))
        .await
        .map_err(|error| format!("Desktop action crashed: {error}"))?
        .map_err(|error| error.to_string())
}

/// Checks screen approval and takes the screen for this task. Returns an
/// error result when the user declines.
async fn claim_screen<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    desktop: &Arc<dyn Desktop>,
    action: Option<&Action>,
) -> Result<(), Step> {
    let changes_screen = action.is_some_and(|a| !a.is_observation());
    match ctx.settings.desktop_approval {
        DesktopApproval::Auto => {}
        DesktopApproval::AskOnce => {
            let approved = match state.desktop_approved {
                Some(answer) => answer,
                None => {
                    let request = ApprovalRequest {
                        action: "Look at the screen and use the mouse and keyboard for this task"
                            .to_owned(),
                        reasons: vec!["screen control".to_owned()],
                        offer: None,
                    };
                    let answer = ctx.host.approve(&request).await;
                    state.desktop_approved = Some(answer);
                    answer
                }
            };
            if !approved {
                return Err(text(declined(), true));
            }
        }
        DesktopApproval::Ask if changes_screen => {
            let request = ApprovalRequest {
                action: format!("Screen: {}", action.map(Action::summary).unwrap_or_default()),
                reasons: vec!["screen control".to_owned()],
                offer: Some(RuleOffer { spec: RuleSpec::Screen, always: false }),
            };
            if !confirm(ctx, state, request, Some(Probe::Screen)).await {
                return Err(text(declined(), true));
            }
        }
        DesktopApproval::Ask => {}
    }

    if changes_screen {
        let title = blocking(desktop, |d| Ok(d.foreground_window())).await.ok().flatten();
        if let Some(title) = title {
            let lower = title.to_lowercase();
            let sensitive = ctx
                .settings
                .sensitive_windows
                .iter()
                .any(|w| !w.is_empty() && lower.contains(&w.to_lowercase()));
            if sensitive {
                let request = ApprovalRequest {
                    action: format!(
                        "Screen: {} in \"{title}\"",
                        action.map(Action::summary).unwrap_or_default()
                    ),
                    reasons: vec!["sensitive window".to_owned()],
                    // Never remembered: these windows always ask.
                    offer: None,
                };
                if !ctx.host.approve(&request).await {
                    return Err(text(declined(), true));
                }
            }
        }
    }

    if state.desktop_guard.is_none() {
        let lock = ctx.toolbox.desktop_lock.clone();
        let guard = match lock.clone().try_lock_owned() {
            Ok(guard) => guard,
            Err(_) => {
                ctx.host.event(AgentEvent::Waiting { reason: "another task is using the screen" });
                lock.lock_owned().await
            }
        };
        state.desktop_guard = Some(guard);
    }
    if !ctx.screen_in_use.swap(true, Ordering::AcqRel) {
        ctx.host.screen_use(true);
    }
    Ok(())
}

/// Waits while the user is using the mouse or keyboard.
async fn yield_to_user<H: Host>(
    ctx: &Context<'_, H>,
    desktop: &Arc<dyn Desktop>,
) -> Result<(), Step> {
    let started = tokio::time::Instant::now();
    let mut announced = false;
    while blocking(desktop, |d| Ok(d.user_active())).await.unwrap_or(false) {
        if let Some(reason) = ctx.stop_requested() {
            return Err(Step::Stop(reason));
        }
        if started.elapsed() > MAX_YIELD {
            return Err(text(
                "The user kept using the computer, so this action did not run. Try again later or ask the user.",
                true,
            ));
        }
        if !announced {
            ctx.host.event(AgentEvent::Waiting { reason: "you are using the mouse or keyboard" });
            announced = true;
        }
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

async fn run_computer<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    name: &str,
    input: &Value,
) -> Step {
    let Some(desktop) = ctx.toolbox.desktop.clone().filter(|_| ctx.mode == RunMode::Normal) else {
        return text("Screen control is not available in this run.", true);
    };
    if let Some(reason) = ctx.stop_requested() {
        return Step::Stop(reason);
    }
    let action = match Action::parse(name, input) {
        Ok(action) => action,
        Err(error) => return text(format!("Error: {error}"), true),
    };
    if let Err(step) = claim_screen(ctx, state, &desktop, Some(&action)).await {
        return step;
    }

    match action {
        Action::Wait { duration } => {
            let started = tokio::time::Instant::now();
            while started.elapsed() < duration {
                if let Some(reason) = ctx.stop_requested() {
                    return Step::Stop(reason);
                }
                tokio::time::sleep(POLL.min(duration.saturating_sub(started.elapsed()))).await;
            }
            text("OK", false)
        }
        Action::Screenshot | Action::Zoom { .. } => {
            let shot = match action {
                Action::Zoom { region } => blocking(&desktop, move |d| d.zoom(region)).await,
                _ => blocking(&desktop, |d| d.screenshot()).await,
            };
            match shot {
                Ok(shot) => {
                    state.saw_outside_content();
                    keep_screenshot(ctx, state, shot.png.clone()).await;
                    let data = base64::engine::general_purpose::STANDARD.encode(&shot.png);
                    Step::Done { content: json!([Block::png_image(data)]), is_error: false }
                }
                Err(error) => text(format!("Error: {error}"), true),
            }
        }
        action => {
            if !action.is_observation()
                && let Err(step) = yield_to_user(ctx, &desktop).await
            {
                return step;
            }
            if let Some(reason) = ctx.stop_requested() {
                return Step::Stop(reason);
            }
            match blocking(&desktop, move |d| d.perform(&action)).await {
                Ok(output) => text(output, false),
                Err(error) => text(format!("Error: {error}"), true),
            }
        }
    }
}

/// Saves a screenshot in the task directory and tells the host. A failure is
/// only logged; Claude still gets the image.
async fn keep_screenshot<H: Host>(ctx: &Context<'_, H>, state: &mut TaskState, png: Vec<u8>) {
    let dir = ctx.screens_dir.clone();
    let number = state.next_screen;
    let saved =
        tokio::task::spawn_blocking(move || screens::save(&dir, number, &png, screens::MAX_KEPT))
            .await;
    match saved {
        Ok(Ok(saved)) => {
            state.next_screen = number.saturating_add(1);
            let path = ctx.screens_dir.join(&saved.file);
            ctx.host.event(AgentEvent::Screenshot {
                file: &saved.file,
                path: &path,
                dropped: saved.dropped,
            });
        }
        Ok(Err(error)) => tracing::warn!(%error, "cannot save a screenshot"),
        Err(error) => tracing::warn!(%error, "cannot save a screenshot"),
    }
}

async fn run_ui_elements<H: Host>(
    ctx: &Context<'_, H>,
    state: &mut TaskState,
    input: &Value,
) -> Step {
    let Some(desktop) = ctx.toolbox.desktop.clone().filter(|_| ctx.mode == RunMode::Normal) else {
        return text("Screen control is not available in this run.", true);
    };
    if let Some(reason) = ctx.stop_requested() {
        return Step::Stop(reason);
    }
    if let Err(step) = claim_screen(ctx, state, &desktop, None).await {
        return step;
    }
    let limit = input
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(UI_DEFAULT_LIMIT, |n| (n as usize).clamp(1, UI_MAX_LIMIT));
    let elements = blocking(&desktop, move |d| d.ui_elements(limit)).await;
    if elements.is_ok() {
        state.saw_outside_content();
    }
    elements.into()
}
