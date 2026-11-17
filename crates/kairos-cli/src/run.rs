//! `kairos run`: carries out one task in the terminal.

use std::{path::PathBuf, process::ExitCode};

use anstream::println;
use anstyle::Style;
use anyhow::{Context, bail};
use kairos_core::{
    Config,
    agent::{self, BudgetScope, Outcome, Settings, Task},
    config::{Effort, ShellApproval},
    secrets,
    toolbox::Toolbox,
};
use kairos_llm::{Client, ClientOptions};

use crate::terminal::{self, TerminalHost};

const DIM: Style = Style::new().dimmed();
const BOLD: Style = Style::new().bold();

#[derive(Debug, clap::Args)]
pub struct RunArgs {
    /// What Kairos should do, in plain words.
    #[arg(required = true, num_args = 1.., value_name = "TASK")]
    pub task: Vec<String>,

    /// Working directory for the task (default: the current directory).
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,

    /// Model to use instead of the configured one.
    #[arg(long)]
    pub model: Option<String>,

    /// Effort level: low, medium, high, xhigh or max.
    #[arg(long)]
    pub effort: Option<Effort>,

    /// Most model turns the task may take.
    #[arg(long, value_name = "N")]
    pub max_turns: Option<u32>,

    /// Ask before every shell command.
    #[arg(long, conflicts_with = "approve_all")]
    pub ask: bool,

    /// Approve every action without asking, deletions included.
    #[arg(long)]
    pub approve_all: bool,
}

pub fn run(args: RunArgs, config: Config) -> anyhow::Result<ExitCode> {
    let mut settings = Settings::from_config(&config);
    if let Some(model) = args.model {
        settings.model = model;
    }
    if let Some(effort) = args.effort {
        settings.effort = effort;
    }
    if let Some(turns) = args.max_turns {
        if turns == 0 {
            bail!("--max-turns must be at least 1");
        }
        settings.max_turns = turns;
    }
    if args.ask {
        settings.shell_approval = ShellApproval::Ask;
    }

    let workdir = match args.dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("cannot read the current directory")?,
    };
    let workdir = workdir
        .canonicalize()
        .with_context(|| format!("working directory {} does not exist", workdir.display()))?;
    if !workdir.is_dir() {
        bail!("{} is not a directory", workdir.display());
    }
    let workdir = strip_verbatim(workdir);

    let Some((api_key, _source)) = secrets::api_key() else {
        bail!(if secrets::store_supported() {
            "no API key found; run `kairos auth set` or set ANTHROPIC_API_KEY"
        } else {
            "no API key found; set the ANTHROPIC_API_KEY environment variable"
        });
    };
    let client = Client::new(
        api_key,
        ClientOptions { base_url: config.llm.base_url.clone(), ..ClientOptions::default() },
    )?;

    let dirs = config.data_dirs();
    dirs.ensure()?;
    if args.approve_all {
        terminal::warn(
            "--approve-all is on: deletions, sending and system changes will run without asking",
        );
    }

    let prompt = args.task.join(" ");
    println!(
        "{DIM}Kairos · {} ({}) · {}{DIM:#}\n",
        settings.model,
        settings.effort.as_str(),
        workdir.display()
    );

    let host = TerminalHost::new(args.approve_all);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start async runtime")?;
    let toolbox = runtime.block_on(Toolbox::from_config(&config));
    describe_toolbox(&toolbox);
    let result = runtime.block_on(async {
        tokio::select! {
            result = agent::run(&client, &settings, &toolbox, &host, &dirs, Task { prompt: &prompt, workdir: &workdir }) => Some(result),
            _ = tokio::signal::ctrl_c() => None,
        }
    });
    host.finish_output();
    // Do not wait for a pending stdin read on exit.
    runtime.shutdown_background();

    let Some(result) = result else {
        println!(
            "{BOLD}■ Stopped{BOLD:#} by Ctrl+C. The transcript so far is under {}",
            dirs.workspaces.display()
        );
        return Ok(ExitCode::from(130));
    };
    let report = result?;

    let footer = format!(
        "{} turn{} · {} · {}",
        report.turns,
        if report.turns == 1 { "" } else { "s" },
        describe_cost(report.cost_usd),
        report.task_dir.join("transcript.json").display()
    );
    let (headline, code) = match &report.outcome {
        Outcome::Completed { .. } => ("✓ Done".to_owned(), ExitCode::SUCCESS),
        Outcome::Refused { category, .. } => (
            format!(
                "✗ Claude declined this task{}",
                category.as_deref().map(|c| format!(" ({c})")).unwrap_or_default()
            ),
            ExitCode::FAILURE,
        ),
        Outcome::BudgetExceeded { scope, spent_usd, limit_usd } => {
            let which = match scope {
                BudgetScope::Task => "per-task",
                BudgetScope::Day => "daily",
            };
            (
                format!(
                    "■ Stopped: {which} budget of ${limit_usd:.2} reached (spent about ${spent_usd:.2})"
                ),
                ExitCode::FAILURE,
            )
        }
        Outcome::TurnLimit { turns } => {
            (format!("■ Stopped after {turns} turns (llm.max_turns)"), ExitCode::FAILURE)
        }
        Outcome::Stopped { reason } => (format!("■ {reason}"), ExitCode::from(130)),
    };
    println!("{BOLD}{headline}{BOLD:#}  {DIM}{footer}{DIM:#}");
    Ok(code)
}

/// One line per optional tool, so the user knows what the task can use.
fn describe_toolbox(toolbox: &Toolbox) {
    let mut parts = Vec::new();
    if toolbox.desktop.is_some() {
        parts.push("screen control (stop with Ctrl+Alt+Esc)".to_owned());
    }
    if toolbox.web {
        parts.push("web search".to_owned());
    }
    if let Some(hub) = &toolbox.mcp {
        for server in hub.status() {
            match server.result {
                Ok(tools) => parts.push(format!("{} ({tools} tools)", server.name)),
                Err(error) => {
                    terminal::warn(&format!("MCP server {} is unavailable: {error}", server.name))
                }
            }
        }
    }
    if !parts.is_empty() {
        println!("{DIM}Tools: {}{DIM:#}", parts.join(", "));
    }
}

fn describe_cost(usd: f64) -> String {
    if usd < 0.01 { "under $0.01".to_owned() } else { format!("about ${usd:.2}") }
}

/// Removes the `\\?\` prefix `canonicalize` adds on Windows, which some
/// programs started from the shell do not understand.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costs_are_rounded_for_display() {
        assert_eq!(describe_cost(0.004), "under $0.01");
        assert_eq!(describe_cost(1.234), "about $1.23");
    }

    #[test]
    fn verbatim_prefix_is_removed_except_for_unc() {
        assert_eq!(strip_verbatim(PathBuf::from(r"\\?\C:\work")), PathBuf::from(r"C:\work"));
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\UNC\server\share")),
            PathBuf::from(r"\\?\UNC\server\share")
        );
        assert_eq!(strip_verbatim(PathBuf::from("/home/me")), PathBuf::from("/home/me"));
    }
}
