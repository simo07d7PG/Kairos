//! `kairos run` carries out one task in the terminal; `kairos resume`
//! continues one that ended early.

use std::{path::PathBuf, process::ExitCode};

use anstream::println;
use anstyle::Style;
use anyhow::{Context, bail};
use kairos_core::{
    Config,
    agent::{
        self, BudgetScope, ConfirmReason, MismatchKind, Outcome, Resume, Settings, Task,
        Transcript, WorkReport,
    },
    config::{Effort, ShellApproval},
    secrets,
    task_lock::TaskLock,
    toolbox::Toolbox,
};
use kairos_llm::{Client, ClientOptions};
use kairos_tools::mcp::ConnState;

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

    /// Ask before every shell command.
    #[arg(long, conflicts_with = "approve_all")]
    pub ask: bool,

    /// Approve every action without asking, deletions included.
    #[arg(long)]
    pub approve_all: bool,
}

#[derive(Debug, clap::Args)]
pub struct ResumeArgs {
    /// Task ID, as `kairos run` printed it.
    #[arg(value_name = "ID")]
    pub id: String,

    /// A follow-up instruction. With one, a finished task can be continued too.
    #[arg(value_name = "MESSAGE")]
    pub message: Vec<String>,

    /// Ask before every shell command.
    #[arg(long, conflicts_with = "approve_all")]
    pub ask: bool,

    /// Approve every action without asking, deletions included.
    #[arg(long)]
    pub approve_all: bool,
}

/// What to run, after the arguments are checked.
struct Job {
    prompt: String,
    workdir: PathBuf,
    id: String,
    resume: Option<Resume>,
}

fn adjust(settings: &mut Settings, ask: bool) -> anyhow::Result<()> {
    if ask {
        settings.shell_approval = ShellApproval::Ask;
    }
    Ok(())
}

pub fn run(args: RunArgs, config: Config) -> anyhow::Result<ExitCode> {
    let mut settings = Settings::from_config(&config);
    if let Some(model) = args.model {
        settings.model = model;
    }
    if let Some(effort) = args.effort {
        settings.effort = effort;
    }
    adjust(&mut settings, args.ask)?;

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
    let job = Job {
        prompt: args.task.join(" "),
        workdir,
        id: chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string(),
        resume: None,
    };
    execute(&config, settings, job, args.approve_all)
}

pub fn resume(args: ResumeArgs, config: Config) -> anyhow::Result<ExitCode> {
    let mut settings = Settings::from_config(&config);
    adjust(&mut settings, args.ask)?;
    let dirs = config.data_dirs();
    let task_dir = dirs.workspaces.join(&args.id);
    if args.id.contains(['/', '\\']) || args.id.starts_with('.') || !task_dir.is_dir() {
        bail!("no task {} in the data folder's workspaces", args.id);
    }
    let transcript = Transcript::load(&task_dir).map_err(anyhow::Error::msg)?;
    let message = args.message.join(" ");
    let message = Some(message.trim()).filter(|text| !text.is_empty());
    if message.is_none() {
        match &transcript.outcome {
            Some(Outcome::Completed { .. }) => bail!(
                "task {id} is already done; add a message to continue it: `kairos resume {id} \"...\"`",
                id = args.id
            ),
            Some(Outcome::Refused { .. }) => {
                bail!("Claude declined task {}; add a message to try again", args.id)
            }
            _ => {}
        }
    }
    let workdir = PathBuf::from(&transcript.workdir);
    if !workdir.is_dir() {
        bail!("the task's working directory {} no longer exists", workdir.display());
    }
    if transcript.model != settings.model {
        // Preserved thinking and the prompt cache are tied to the model.
        settings.model = transcript.model.clone();
    }
    let prompt = transcript.task.clone();
    let mut resume = transcript.into_resume();
    resume.follow_up = message.map(str::to_owned);
    let job = Job { prompt, workdir, id: args.id, resume: Some(resume) };
    execute(&config, settings, job, args.approve_all)
}

fn execute(
    config: &Config,
    settings: Settings,
    job: Job,
    approve_all: bool,
) -> anyhow::Result<ExitCode> {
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
    // Held until the run ends, so the server or another terminal cannot run the same task.
    let task_dir = dirs.workspaces.join(&job.id);
    let _lock = TaskLock::try_acquire(&task_dir)
        .with_context(|| format!("cannot lock {}", task_dir.display()))?
        .with_context(|| {
            format!(
                "task {} is already running in another process (the server or a terminal)",
                job.id
            )
        })?;
    if approve_all {
        terminal::warn(
            "--approve-all is on: deletions, sending and system changes will run without asking",
        );
    }

    if let Some(resume) = &job.resume {
        println!(
            "{DIM}Resuming task {} after {} turn{}: {}{DIM:#}",
            job.id,
            resume.turns,
            if resume.turns == 1 { "" } else { "s" },
            first_line(&job.prompt)
        );
    }
    println!(
        "{DIM}Kairos · {} ({}) · {}{DIM:#}\n",
        settings.model,
        settings.effort.as_str(),
        job.workdir.display()
    );

    let host = TerminalHost::new(approve_all);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start async runtime")?;
    // The model table first: the Models API (cached for a day) says what this account can use.
    if let Err(reason) = runtime.block_on(kairos_core::catalog::refresh(config)) {
        tracing::info!(%reason, "model catalog: using the built-in table");
    }
    let toolbox = runtime.block_on(Toolbox::from_config(config));
    describe_toolbox(&toolbox);
    let opener =
        job.resume.is_none().then(|| agent::plain_opener(&settings, &toolbox, &job.workdir));
    let task = Task {
        id: Some(&job.id),
        resume: job.resume,
        opener,
        ..Task::new(&job.prompt, &job.workdir)
    };
    let result = runtime.block_on(async {
        tokio::select! {
            result = agent::run(&client, &settings, &toolbox, &host, &dirs, task) => Some(result),
            _ = tokio::signal::ctrl_c() => None,
        }
    });
    host.finish_output();
    // Do not wait for a pending stdin read on exit.
    runtime.shutdown_background();

    let Some(result) = result else {
        println!("{BOLD}■ Stopped{BOLD:#} by Ctrl+C. Continue with `kairos resume {}`", job.id);
        return Ok(ExitCode::from(130));
    };
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            return Err(anyhow::Error::new(error)
                .context(format!("task stopped; continue with `kairos resume {}`", job.id)));
        }
    };

    let footer = format!(
        "{} turn{} · {} · {}",
        report.turns,
        if report.turns == 1 { "" } else { "s" },
        describe_cost(report.cost_usd),
        report.task_dir.join(Transcript::FILE).display()
    );
    let (headline, code) = match &report.outcome {
        Outcome::Completed { .. } => ("✓ Done".to_owned(), ExitCode::SUCCESS),
        Outcome::Partial { .. } => ("◐ Partly done".to_owned(), ExitCode::FAILURE),
        Outcome::Blocked { .. } => ("■ Blocked: it could not go on".to_owned(), ExitCode::FAILURE),
        Outcome::NeedsConfirmation { reason, .. } => {
            (format!("? Needs your confirmation: {}", confirm_reason(reason)), ExitCode::FAILURE)
        }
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
            (format!("■ Stopped after {turns} turns"), ExitCode::FAILURE)
        }
        Outcome::Checkpoint { spent_usd } => (
            format!("■ Checkpoint: about ${spent_usd:.2} spent; continue with `kairos resume`"),
            ExitCode::FAILURE,
        ),
        Outcome::Stopped { reason } => (format!("■ {reason}"), ExitCode::from(130)),
        Outcome::Paused => ("■ Paused".to_owned(), ExitCode::FAILURE),
    };
    println!("{BOLD}{headline}{BOLD:#}  {DIM}{footer}{DIM:#}");
    if let Some(work) = &report.work {
        print!("{}", describe_report(work));
    }
    if !matches!(report.outcome, Outcome::Completed { .. } | Outcome::Refused { .. }) {
        println!("{DIM}Continue with `kairos resume {}`{DIM:#}", job.id);
    }
    Ok(code)
}

/// Why a run needs the owner's confirmation, in a few words.
fn confirm_reason(reason: &ConfirmReason) -> String {
    match reason {
        ConfirmReason::NoReport => "it changed things but gave no report".to_owned(),
        ConfirmReason::Mismatch => "its report does not match the files".to_owned(),
        ConfirmReason::Question => "it ended with a question for you".to_owned(),
        ConfirmReason::ContextWindow => "the context window filled up".to_owned(),
        ConfirmReason::EarlyStop { stop_reason } => {
            format!("the model stopped early (stop reason {stop_reason})")
        }
        ConfirmReason::Empty => "it ended without saying anything".to_owned(),
        ConfirmReason::DeskLimit => "the desk reached its limit".to_owned(),
    }
}

/// The report as plain lines: what it did, what it checked, what it did not, what is left, and
/// where the harness found it wrong.
fn describe_report(work: &WorkReport) -> String {
    let mut out = format!("\nDid: {}\n", work.did);
    let mut section = |title: &str, items: &[String]| {
        if !items.is_empty() {
            out.push_str(&format!("{title}:\n"));
            for item in items {
                out.push_str(&format!("  - {item}\n"));
            }
        }
    };
    section("Evidence", &work.evidence);
    section("Not verified", &work.not_verified);
    section("Pending", &work.pending);
    section("Files", &work.files);
    let checks: Vec<String> = work
        .mismatches
        .iter()
        .map(|m| {
            let what = match m.kind {
                MismatchKind::MissingFile => "listed file does not exist",
                MismatchKind::UntouchedFile => "listed file was not changed in this run",
                MismatchKind::UnlistedChange => "file was changed but is not listed",
                MismatchKind::PendingWithDone => "reported done, but listed as pending",
                MismatchKind::UnverifiedWithDone => "reported done, but listed as not verified",
                MismatchKind::NoEvidence => "reported done after changes, with no evidence",
            };
            format!("{what}: {}", m.detail)
        })
        .collect();
    section("Checks that disagree", &checks);
    out
}

pub fn first_line(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let mut chars = line.chars();
    let short: String = chars.by_ref().take(60).collect();
    if chars.next().is_some() { format!("{short}…") } else { short }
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
    if toolbox.wsl.is_some() {
        parts.push("bash (WSL)".to_owned());
    }
    if let Some(connections) = &toolbox.mcp {
        for server in connections.hub().status() {
            match server.state {
                ConnState::Connected => {
                    parts.push(format!("{} ({} tools)", server.name, server.tools))
                }
                ConnState::Disabled => {}
                _ => {
                    if let Err(error) = server.result() {
                        terminal::warn(&format!(
                            "MCP server {} is unavailable: {error}",
                            server.name
                        ));
                    }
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
    fn the_report_is_printed_plainly_with_what_was_not_checked() {
        use kairos_core::agent::{Mismatch, ReportStatus};
        let work = WorkReport {
            status: ReportStatus::Partial,
            did: "Renamed two files.".to_owned(),
            evidence: vec!["ls shows both".to_owned()],
            not_verified: vec!["the third file".to_owned()],
            pending: vec!["rename the third".to_owned()],
            files: vec!["a.txt".to_owned()],
            mismatches: vec![Mismatch {
                kind: MismatchKind::MissingFile,
                detail: "ghost.txt".to_owned(),
            }],
        };
        let text = describe_report(&work);
        for expected in [
            "Did: Renamed two files.",
            "Evidence:\n  - ls shows both",
            "Not verified:\n  - the third file",
            "Pending:\n  - rename the third",
            "Files:\n  - a.txt",
            "Checks that disagree:\n  - listed file does not exist: ghost.txt",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        let bare = WorkReport {
            evidence: vec![],
            not_verified: vec![],
            pending: vec![],
            files: vec![],
            mismatches: vec![],
            ..work
        };
        assert_eq!(describe_report(&bare), "\nDid: Renamed two files.\n");
    }

    #[test]
    fn every_reason_has_a_sentence() {
        for reason in [
            ConfirmReason::NoReport,
            ConfirmReason::Mismatch,
            ConfirmReason::Question,
            ConfirmReason::ContextWindow,
            ConfirmReason::EarlyStop { stop_reason: "stop_sequence".to_owned() },
            ConfirmReason::Empty,
        ] {
            assert!(!confirm_reason(&reason).is_empty());
        }
    }

    #[test]
    fn first_line_is_trimmed_and_shortened() {
        assert_eq!(first_line("\n  hello\nworld"), "hello");
        assert_eq!(first_line(&"가".repeat(61)), format!("{}…", "가".repeat(60)));
    }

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
