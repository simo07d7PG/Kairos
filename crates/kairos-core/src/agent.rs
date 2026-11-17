//! The agent loop: sends the task to Claude, runs the tools it asks for,
//! and repeats until the task is done, a limit is reached, or the model
//! declines.
//!
//! The conversation is append-only: every assistant turn is sent back
//! exactly as received (thinking blocks included), which keeps the prompt
//! cache warm and satisfies the API's check that earlier turns are
//! unchanged.

use std::{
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
    config::{ApprovalCategory, Config, DataDirs, Effort, ShellApproval},
    policy,
    prompt::{self, Environment},
    usage::Ledger,
};

const SHELL_TOOL: &str = "shell";
const ASK_TOOL: &str = "ask_user";
const MAX_SHELL_TIMEOUT_SECS: u64 = 3600;
const PREVIEW_CHARS: usize = 400;

/// Models that accept server-side refusal fallbacks (`fallbacks: "default"`).
const FALLBACK_MODELS: &[&str] = &[
    "claude-fable-5-2",
    "claude-fable-5-1",
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
];
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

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

    let shell_name = shell::shell_name();
    let date = started.format("%Y-%m-%d (%A)").to_string();
    let system = prompt::system_prompt(&Environment {
        os: os_name(),
        shell: shell_name,
        workdir: task.workdir,
        date: &date,
    });
    let tools = tool_definitions(shell_name, settings.shell_timeout);
    let editor = editor::Editor::new(task.workdir.to_path_buf(), Some(task_dir.join("backups")));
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
        host.event(AgentEvent::TurnStarted { turn });
        let request = build_request(settings, &system, &tools, messages.clone());
        let response = client
            .stream(&request, &mut |event| match event {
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
        match stop_reason {
            "tool_use" if !tool_uses.is_empty() => {
                let mut results = Vec::with_capacity(tool_uses.len());
                for tool in tool_uses {
                    let (content, is_error) = match response.invalid_tool_inputs.get(tool.id) {
                        Some(raw) => (json!({ "INVALID_JSON": raw }).to_string(), true),
                        None => {
                            execute_tool(
                                tool.name,
                                tool.input,
                                settings,
                                host,
                                &editor,
                                task.workdir,
                            )
                            .await
                        }
                    };
                    results.push(Block::tool_result(tool.id, content, is_error));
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
                    let results = tool_uses
                        .iter()
                        .map(|tool| {
                            Block::tool_result(tool.id, format!("{note} This call did not run; send it again, splitting large content into smaller steps."), true)
                        })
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

fn tool_definitions(shell_name: &str, default_timeout: Duration) -> Vec<Value> {
    vec![
        json!({
            "name": SHELL_TOOL,
            "description": format!(
                "Run a command in {shell_name} and return its output (stdout, stderr and exit code). \
                 Each call starts a new process in the working directory with no standard input, so \
                 interactive prompts fail; pass flags that avoid them. Use it to run programs, builds \
                 and tests, install tools, and inspect the system. Long output is shortened in the middle."
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The command to run."},
                    "timeout_secs": {
                        "type": "integer",
                        "description": format!(
                            "Time limit in seconds. Default {}, maximum {MAX_SHELL_TIMEOUT_SECS}.",
                            default_timeout.as_secs()
                        ),
                    },
                },
                "required": ["command"],
            },
        }),
        json!({"type": editor::TOOL_TYPE, "name": editor::TOOL_NAME}),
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
    ]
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
    request
}

/// Runs one tool call and returns `(content, is_error)`.
async fn execute_tool<H: Host>(
    name: &str,
    input: &Value,
    settings: &Settings,
    host: &H,
    editor: &editor::Editor,
    workdir: &Path,
) -> (String, bool) {
    host.event(AgentEvent::ToolStarted { name, summary: &summarize(name, input) });
    let result = match name {
        SHELL_TOOL => run_shell(input, settings, host, workdir).await,
        editor::TOOL_NAME => run_editor(input, host, editor).await,
        ASK_TOOL => ask_user(input, host).await,
        other => Err(format!("Unknown tool `{other}`.")),
    };
    let (content, is_error) = match result {
        Ok(content) => (content, false),
        Err(content) => (content, true),
    };
    let preview: String = content.chars().take(PREVIEW_CHARS).collect();
    host.event(AgentEvent::ToolFinished { ok: !is_error, output: &preview });
    (content, is_error)
}

/// One-line description of a tool call for progress output.
fn summarize(name: &str, input: &Value) -> String {
    let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    match name {
        SHELL_TOOL => field("command"),
        editor::TOOL_NAME => editor::Command::parse(input).map(|c| c.summary()).unwrap_or_default(),
        ASK_TOOL => field("question"),
        _ => String::new(),
    }
}

async fn run_shell<H: Host>(
    input: &Value,
    settings: &Settings,
    host: &H,
    workdir: &Path,
) -> Result<String, String> {
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .filter(|c| !c.trim().is_empty())
        .ok_or("`command` must be a non-empty string.")?;
    let timeout = input
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .map(|secs| Duration::from_secs(secs.clamp(1, MAX_SHELL_TIMEOUT_SECS)))
        .unwrap_or(settings.shell_timeout);

    let mut reasons: Vec<String> = policy::classify_command(command)
        .into_iter()
        .filter(|category| settings.require_approval.contains(category))
        .map(|category| category.to_string())
        .collect();
    if reasons.is_empty() && settings.shell_approval == ShellApproval::Ask {
        reasons.push("every shell command needs approval".to_owned());
    }
    if !reasons.is_empty() {
        let request = ApprovalRequest {
            action: format!("Run in {}: {command}", shell::shell_name()),
            reasons,
        };
        if !host.approve(&request).await {
            return Err(declined());
        }
    }

    match shell::run(command, workdir, timeout).await {
        Ok(output) if output.timed_out => Err(output.render(timeout)),
        Ok(output) => Ok(output.render(timeout)),
        Err(error) => Err(format!("Cannot start {}: {error}", shell::shell_name())),
    }
}

async fn run_editor<H: Host>(
    input: &Value,
    host: &H,
    editor: &editor::Editor,
) -> Result<String, String> {
    let command = editor::Command::parse(input)?;
    if command.writes() && !editor.is_inside_root(&editor.resolve(command.path())) {
        let request = ApprovalRequest {
            action: format!("File editor: {}", command.summary()),
            reasons: vec!["writes outside the working directory".to_owned()],
        };
        if !host.approve(&request).await {
            return Err(declined());
        }
    }
    editor.execute(&command)
}

async fn ask_user<H: Host>(input: &Value, host: &H) -> Result<String, String> {
    let question = input
        .get("question")
        .and_then(Value::as_str)
        .filter(|q| !q.trim().is_empty())
        .ok_or("`question` must be a non-empty string.")?;
    match host.ask(question).await {
        Some(answer) if !answer.trim().is_empty() => Ok(answer),
        _ => Err("The user is not available to answer. Continue with your best judgment and state the assumption in your final report.".to_owned()),
    }
}

fn declined() -> String {
    "The user declined this action. Do not try it again; take another approach, or explain in your report what is blocked.".to_owned()
}
