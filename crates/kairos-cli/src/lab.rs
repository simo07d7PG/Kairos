//! `kairos lab`: experiments that check what this PC supports before
//! Kairos relies on it.

use std::{
    fs,
    process::ExitCode,
    sync::{Mutex, PoisonError},
};

use anyhow::Context;
use clap::Subcommand;
use kairos_core::{
    Config,
    agent::{self, AgentEvent, ApprovalRequest, Host, Outcome as TaskOutcome, Settings, Task},
    config::{DataDirs, Effort},
    secrets,
    toolbox::Toolbox,
    usage::Ledger,
};
use kairos_llm::{Client, ClientOptions};
use kairos_sandbox::{Check, LabOptions, Outcome};

#[derive(Debug, Subcommand)]
pub enum LabCommand {
    /// Check Microsoft Execution Containers (MXC): contained shell commands
    /// and, with --session, an isolated desktop session.
    Sandbox {
        /// Also try an isolated session. This creates and removes a
        /// temporary Windows account and briefly opens Notepad inside it.
        #[arg(long)]
        session: bool,
    },
    /// Make one tiny real request through the agent loop and check that
    /// streaming, the model, a shell tool call and cost tracking work. Needs
    /// an API key and spends a few cents at most.
    Api {
        /// Model to test.
        #[arg(long, default_value = API_MODEL)]
        model: String,
    },
}

const API_MODEL: &str = "claude-haiku-5-5";
/// Hard cap on what the API check may spend, whatever the configuration says.
const API_MAX_USD: f64 = 0.25;
const API_MAX_TURNS: u32 = 4;
const API_MARKER: &str = "kairos-lab-7f3a";

pub fn run(command: LabCommand, config: &Config) -> anyhow::Result<ExitCode> {
    match command {
        LabCommand::Sandbox { session } => sandbox(config, session),
        LabCommand::Api { model } => api(config, model),
    }
}

fn sandbox(config: &Config, session: bool) -> anyhow::Result<ExitCode> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let lab_dir = config.data_dirs().root.join("lab");
    let scratch = lab_dir.join(format!("mxc-{stamp}"));
    fs::create_dir_all(&scratch).with_context(|| format!("cannot create {}", scratch.display()))?;

    println!("Checking Microsoft Execution Containers. This can take a few minutes.");
    if session {
        println!(
            "The session check creates a temporary Windows account and removes it afterwards."
        );
    }
    println!();
    let checks = kairos_sandbox::run_lab(&scratch, LabOptions { session });
    let report = render(&checks);
    print!("{report}");

    let path = lab_dir.join(format!("mxc-{stamp}.txt"));
    let header = format!(
        "Kairos {} MXC lab report\nPlatform: {}\n\n",
        kairos_core::VERSION,
        std::env::consts::OS
    );
    fs::write(&path, format!("{header}{report}"))
        .with_context(|| format!("cannot write {}", path.display()))?;
    let _ = fs::remove_dir_all(&scratch);
    println!("\nReport saved to {}", path.display());

    let failed = checks.iter().any(|check| check.outcome == Outcome::Fail);
    Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

/// Records what the agent loop reported, for the checks.
#[derive(Default)]
struct Observed {
    text_chunks: usize,
    tool_calls: usize,
    shell_output: Option<String>,
}

#[derive(Default)]
struct LabHost(Mutex<Observed>);

impl Host for LabHost {
    fn event(&self, event: AgentEvent<'_>) {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            AgentEvent::Text(_) => seen.text_chunks += 1,
            AgentEvent::ToolStarted { .. } => seen.tool_calls += 1,
            AgentEvent::ToolFinished { ok: true, output } => {
                seen.shell_output = Some(output.to_owned());
            }
            _ => {}
        }
    }

    // Nothing here should need approval; if it does, that is a failure to report.
    async fn approve(&self, _request: &ApprovalRequest) -> bool {
        false
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
    }
}

fn api(config: &Config, model: String) -> anyhow::Result<ExitCode> {
    let Some((key, source)) = secrets::api_key() else {
        println!("[FAIL] api key              none found; set ANTHROPIC_API_KEY");
        return Ok(ExitCode::FAILURE);
    };
    println!("Using the API key from {source:?}. Model {model}, at most ${API_MAX_USD:.2}.");
    let client = Client::new(
        key,
        ClientOptions { base_url: config.llm.base_url.clone(), ..ClientOptions::default() },
    )?;

    // Everything lives in a scratch folder, so the check never touches real data.
    let scratch = std::env::temp_dir().join(format!("kairos-lab-api-{}", std::process::id()));
    let workdir = scratch.join("work");
    fs::create_dir_all(&workdir).with_context(|| format!("cannot create {}", workdir.display()))?;
    let dirs = DataDirs::new(scratch.join("data"));
    dirs.ensure()?;

    let mut settings = Settings::from_config(config);
    settings.model = model;
    settings.effort = Effort::Low;
    settings.max_turns = API_MAX_TURNS;
    settings.max_tokens = settings.max_tokens.min(4096);
    settings.per_task_usd = API_MAX_USD;
    settings.daily_usd = API_MAX_USD;
    let prompt = format!(
        "Run this exact shell command with the shell tool: echo {API_MARKER}\n\
         Then reply with one short sentence saying what it printed."
    );

    let host = LabHost::default();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start async runtime")?;
    let result = runtime.block_on(agent::run(
        &client,
        &settings,
        &Toolbox::default(),
        &host,
        &dirs,
        Task::new(&prompt, &workdir),
    ));
    let seen = host.0.lock().unwrap_or_else(PoisonError::into_inner);
    let ledger_total = Ledger::new(dirs.usage.clone()).today();

    let mut checks = Vec::new();
    match &result {
        Ok(report) => {
            let answered = matches!(report.outcome, TaskOutcome::Completed { .. });
            checks.push(Check::new(
                "model answers",
                if answered { Outcome::Pass } else { Outcome::Fail },
                format!("{:?} after {} turn(s)", report.outcome, report.turns),
            ));
            checks.push(Check::new(
                "usage recorded",
                if report.cost_usd > 0.0 && ledger_total > 0.0 {
                    Outcome::Pass
                } else {
                    Outcome::Fail
                },
                format!("task ${:.4}, ledger ${ledger_total:.4}", report.cost_usd),
            ));
        }
        Err(error) => {
            checks.push(Check::new("model answers", Outcome::Fail, error.to_string()));
            checks.push(Check::new("usage recorded", Outcome::Skip, "the request failed"));
        }
    }
    checks.insert(
        0,
        Check::new(
            "streaming",
            if seen.text_chunks > 0 { Outcome::Pass } else { Outcome::Fail },
            format!("{} text chunk(s) received", seen.text_chunks),
        ),
    );
    let round_trip = seen.shell_output.as_deref().is_some_and(|out| out.contains(API_MARKER));
    checks.push(Check::new(
        "shell tool round trip",
        if round_trip { Outcome::Pass } else { Outcome::Fail },
        format!("{} tool call(s); output seen: {round_trip}", seen.tool_calls),
    ));
    drop(seen);
    let _ = fs::remove_dir_all(&scratch);

    print!("\n{}", render(&checks));
    let failed = checks.iter().any(|check| check.outcome == Outcome::Fail);
    Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

fn render(checks: &[Check]) -> String {
    let mut out = String::new();
    for check in checks {
        let label = match check.outcome {
            Outcome::Pass => "pass",
            Outcome::Fail => "FAIL",
            Outcome::Skip => "skip",
            Outcome::Info => "info",
        };
        out.push_str(&format!("[{label}] {:<24} {}\n", check.name, check.detail));
    }
    let count = |outcome| checks.iter().filter(|check| check.outcome == outcome).count();
    out.push_str(&format!(
        "\n{} passed, {} failed, {} skipped\n",
        count(Outcome::Pass),
        count(Outcome::Fail),
        count(Outcome::Skip)
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_summary() {
        let report = render(&[
            Check::new("backends", Outcome::Info, "processcontainer (base-container)"),
            Check::new("process run", Outcome::Pass, "Exited(0)"),
            Check::new("write outside blocked", Outcome::Fail, "file created outside: true"),
            Check::new("isolated session", Outcome::Skip, "not requested"),
        ]);
        assert!(report.contains("[FAIL] write outside blocked"));
        assert!(report.ends_with("1 passed, 1 failed, 1 skipped\n"), "{report}");
    }
}
