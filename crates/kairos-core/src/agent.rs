//! The agent loop: sends the task to Claude, runs the tools it asks for,
//! and repeats until the task is done, a limit is reached, or the model
//! declines.
//!
//! The conversation is append-only: every assistant turn is sent back
//! exactly as received (thinking blocks included), which keeps the prompt
//! cache warm and satisfies the API's check that earlier turns are
//! unchanged.

mod tools;

use std::{
    collections::BTreeMap,
    fs,
    future::Future,
    path::{Path, PathBuf},
    time::Duration,
};

use kairos_llm::{Block, Client, LlmError, Message, MessageRequest, StreamEvent, pricing};
use kairos_tools::{editor, shell};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    config::{
        ApprovalCategory, Config, DataDirs, DesktopApproval, Effort, McpApproval, ShellApproval,
    },
    prompt::{self, Environment},
    toolbox::Toolbox,
    usage::Ledger,
};

/// Models that accept server-side refusal fallbacks (`fallbacks: "default"`).
const FALLBACK_MODELS: &[&str] = &[
    "claude-fable-5-2",
    "claude-fable-5-1",
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
];
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// Model families that support server-side compaction at a token threshold.
const COMPACTION_MODELS: &[&str] = &[
    "claude-fable-5",
    "claude-mythos-5",
    "claude-opus-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-5",
    "claude-sonnet-4-6",
    "claude-haiku-5-5",
    "claude-haiku-4-5",
];
const COMPACTION_BETA: &str = "compact-2026-01-12";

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
    },
    /// A tool that runs on Anthropic's servers (e.g. `web_search`) started.
    ServerTool {
        name: &'a str,
    },
    /// The task is waiting, e.g. for the user to stop typing.
    Waiting {
        reason: &'a str,
    },
}

/// The user's side of a task: shows progress, approves actions and answers
/// questions. The CLI implements it on the terminal; the web UI will
/// implement it over HTTP.
pub trait Host: Sync {
    fn event(&self, event: AgentEvent<'_>);

    /// Returns whether the user allows the action.
    fn approve(&self, request: &ApprovalRequest) -> impl Future<Output = bool> + Send;

    /// Returns the user's answer, or `None` when nobody can answer.
    fn ask(&self, question: &str) -> impl Future<Output = Option<String>> + Send;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetScope {
    Task,
    Day,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The model finished; `answer` is its final report.
    Completed { answer: String },
    /// Safety classifiers or the model declined the task.
    Refused { category: Option<String>, answer: String },
    /// A spending limit was reached before the task finished.
    BudgetExceeded { scope: BudgetScope, spent_usd: f64, limit_usd: f64 },
    /// The task used every turn it was allowed.
    TurnLimit { turns: u32 },
    /// The user stopped the task, e.g. with the emergency shortcut.
    Stopped { reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub outcome: Outcome,
    pub turns: u32,
    pub cost_usd: f64,
    /// Holds `transcript.json` and backups of edited files.
    pub task_dir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Llm(#[from] LlmError),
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
}

#[derive(Serialize)]
struct Transcript<'a> {
    task: &'a str,
    model: &'a str,
    workdir: String,
    started_at: &'a str,
    turns: u32,
    cost_usd: f64,
    outcome: Option<String>,
    messages: &'a [Message],
}

/// Runs one task to completion.
pub async fn run<H: Host>(
    client: &Client,
    settings: &Settings,
    toolbox: &Toolbox,
    host: &H,
    dirs: &DataDirs,
    task: Task<'_>,
) -> Result<Report, AgentError> {
    let started = chrono::Local::now();
    let task_dir = dirs.workspaces.join(started.format("%Y%m%d-%H%M%S-%3f").to_string());
    fs::create_dir_all(&task_dir)
        .map_err(|source| AgentError::TaskDir { path: task_dir.clone(), source })?;
    let started_at = started.to_rfc3339();

    let ledger = Ledger::new(dirs.usage.clone());
    let spent_before = ledger.today();
    let report =
        |outcome, turns, cost_usd| Report { outcome, turns, cost_usd, task_dir: task_dir.clone() };
    if spent_before >= settings.daily_usd {
        let outcome = Outcome::BudgetExceeded {
            scope: BudgetScope::Day,
            spent_usd: spent_before,
            limit_usd: settings.daily_usd,
        };
        return Ok(report(outcome, 0, 0.0));
    }

    let offered = tools::offered(settings, toolbox);
    let mcp_servers: Vec<String> = toolbox
        .mcp
        .as_ref()
        .map(|hub| {
            let mut names: Vec<String> = hub.tools().into_iter().map(|tool| tool.server).collect();
            names.dedup();
            names
        })
        .unwrap_or_default();
    let date = started.format("%Y-%m-%d (%A)").to_string();
    let system = prompt::system_prompt(&Environment {
        os: os_name(),
        shell: shell::shell_name(),
        workdir: task.workdir,
        date: &date,
        desktop: offered.desktop,
        web: offered.web,
        mcp_servers: &mcp_servers,
        memory: offered.memory,
    });
    let tool_definitions = tools::definitions(settings, toolbox, offered);
    let editor = editor::Editor::new(task.workdir.to_path_buf(), Some(task_dir.join("backups")));
    let ctx = tools::Context {
        settings,
        toolbox,
        host,
        editor: &editor,
        workdir: task.workdir,
        stop_baseline: toolbox.desktop.as_ref().map_or(0, |d| d.stop_presses()),
    };
    let mut state = tools::TaskState::default();

    let save = |messages: &[Message], turns, cost_usd, outcome: Option<&Outcome>| {
        let transcript = Transcript {
            task: task.prompt,
            model: &settings.model,
            workdir: task.workdir.display().to_string(),
            started_at: &started_at,
            turns,
            cost_usd,
            outcome: outcome.map(|o| format!("{o:?}")),
            messages,
        };
        let path = task_dir.join("transcript.json");
        let written = serde_json::to_vec_pretty(&transcript)
            .map_err(std::io::Error::other)
            .and_then(|bytes| fs::write(&path, bytes));
        if let Err(error) = written {
            tracing::warn!(%error, path = %path.display(), "cannot save transcript");
        }
    };

    let mut messages = vec![Message::user_text(task.prompt)];
    let mut cost_usd = 0.0;
    let finish = |messages: &[Message], turns, cost_usd, outcome: Outcome| {
        save(messages, turns, cost_usd, Some(&outcome));
        Ok(report(outcome, turns, cost_usd))
    };

    for turn in 1..=settings.max_turns {
        if let Some(reason) = ctx.stop_requested() {
            return finish(&messages, turn - 1, cost_usd, Outcome::Stopped { reason });
        }
        host.event(AgentEvent::TurnStarted { turn });
        let request = build_request(settings, &system, &tool_definitions, messages.clone());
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
        if let Err(error) = ledger.add(turn_cost) {
            tracing::warn!(%error, "cannot record spending");
        }
        let history = response.content_for_history();
        if !history.is_empty() {
            messages.push(Message::assistant(history));
        }
        host.event(AgentEvent::TurnFinished { cost_usd });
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
        if cost_usd >= settings.per_task_usd {
            let outcome = Outcome::BudgetExceeded {
                scope: BudgetScope::Task,
                spent_usd: cost_usd,
                limit_usd: settings.per_task_usd,
            };
            return finish(&messages, turn, cost_usd, outcome);
        }
        if spent_before + cost_usd >= settings.daily_usd {
            let outcome = Outcome::BudgetExceeded {
                scope: BudgetScope::Day,
                spent_usd: spent_before + cost_usd,
                limit_usd: settings.daily_usd,
            };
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
                // Computer actions in one turn run in order; after a failure
                // the rest are skipped.
                let mut computer_failed = false;
                for tool in &tool_uses {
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
            }
            "max_tokens" => {
                let note = "Your previous response was cut off at the output limit.";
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
            }
            // The server paused a long turn; sending the history again resumes it.
            "pause_turn"
                if messages.last().is_some_and(|m| m.role == kairos_llm::Role::Assistant) => {}
            _ => {
                return finish(
                    &messages,
                    turn,
                    cost_usd,
                    Outcome::Completed { answer: response.answer_text() },
                );
            }
        }
        save(&messages, turn, cost_usd, None);
    }

    let turns = settings.max_turns;
    finish(&messages, turns, cost_usd, Outcome::TurnLimit { turns })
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
    system: &str,
    tools: &[Value],
    messages: Vec<Message>,
) -> MessageRequest {
    let mut request = MessageRequest::new(&settings.model, settings.max_tokens, messages);
    request.system = vec![Block(json!({
        "type": "text",
        "text": system,
        "cache_control": {"type": "ephemeral"},
    }))];
    request.tools = tools.to_vec();
    request.thinking = Some(json!({"type": "adaptive", "display": "summarized"}));
    request.output_config = Some(json!({"effort": settings.effort.as_str()}));
    request.cache_control = Some(json!({"type": "ephemeral"}));
    if settings.refusal_fallback && FALLBACK_MODELS.contains(&settings.model.as_str()) {
        request.fallbacks = Some(json!("default"));
        request.betas.push(FALLBACK_BETA.to_owned());
    }
    if settings.compact_at_tokens > 0
        && COMPACTION_MODELS.iter().any(|prefix| settings.model.starts_with(prefix))
    {
        request.context_management = Some(json!({"edits": [{
            "type": "compact_20260112",
            "trigger": {"type": "input_tokens", "value": settings.compact_at_tokens},
        }]}));
        request.betas.push(COMPACTION_BETA.to_owned());
    }
    request
}
