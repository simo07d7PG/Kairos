//! `kairos` command-line entry point.

mod auth;
mod delete;
mod doctor;
mod doctor_live;
mod eval;
mod history;
mod lab;
mod run;
mod serve;
mod terminal;

use std::{path::PathBuf, process::ExitCode};

use anyhow::Context;
use clap::{Parser, Subcommand};
use kairos_core::{
    LoadedConfig,
    config::{self, ConfigSource},
    logging::{self, LogOptions},
    secrets,
};

#[derive(Debug, Parser)]
#[command(name = "kairos", version = kairos_core::LONG_VERSION, about = "Kairos personal assistant core")]
struct Cli {
    /// Config file to use instead of the default location.
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Log at debug level.
    #[arg(long, short, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect the configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Carry out a task, e.g. `kairos run "summarize the PDFs in this folder"`.
    Run(run::RunArgs),
    /// List recent tasks.
    Tasks {
        /// How many to show.
        #[arg(long, short = 'n', default_value_t = 20)]
        limit: usize,
    },
    /// Continue a task that stopped before finishing, or follow up on a finished one.
    Resume(run::ResumeArgs),
    /// Delete task records (transcripts and backups).
    Delete(delete::DeleteArgs),
    /// Manage the Claude API key.
    Auth {
        #[command(subcommand)]
        command: auth::AuthCommand,
    },
    /// Check that this machine is ready to run Kairos, and, with an API key, that the API does
    /// what Kairos relies on.
    Doctor(doctor_live::DoctorArgs),
    /// Experiments that check what this PC supports.
    Lab {
        #[command(subcommand)]
        command: lab::LabCommand,
    },
    /// The evaluation: scenarios graded by their assertions, on the scripted API (--mock) or the real one (--live).
    Eval(eval::EvalArgs),
    /// Run the web UI and API server.
    Serve {
        /// Open the web UI in the default browser.
        #[arg(long)]
        open: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print the active configuration and where it came from.
    Show,
}

fn main() -> ExitCode {
    kairos_desktop::init_process();
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let config_path = cli.config.or_else(config::path_from_env);
    let log_options = LogOptions {
        filter: std::env::var(logging::LOG_ENV).ok(),
        verbose: cli.verbose,
        log_dir: None,
    };

    match cli.command {
        Command::Config { command: ConfigCommand::Show } => {
            let _guard = logging::init(log_options)?;
            let loaded = config::load(config_path.as_deref())?;
            print!("{}", render_config(&loaded)?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Doctor(args) => {
            let _guard = logging::init(log_options)?;
            let loaded = config::load(config_path.as_deref());
            let mcp = match &loaded {
                Ok(loaded) => mcp_status(&loaded.config)?,
                Err(_) => Vec::new(),
            };
            let isolation = {
                use kairos_tools::isolation::Isolation;
                kairos_tools::isolation::SystemIsolation::probe().status()
            };
            let desktop = kairos_desktop::current();
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let models = match &loaded {
                Ok(loaded) => runtime.block_on(kairos_core::catalog::refresh(&loaded.config)),
                Err(_) => Err("the config does not load".to_owned()),
            };
            let report = doctor::run(&doctor::Inputs {
                config_path: config_path.as_deref(),
                api_key: secrets::api_key().map(|(_, source)| source),
                desktop: desktop.as_ref(),
                mcp: &mcp,
                isolation: &isolation,
                models,
            });
            print!("{report}");
            let mut failed = report.has_failures();
            if let Ok(loaded) = &loaded {
                let live = runtime.block_on(doctor_live::run(&loaded.config, &args));
                print!("{}", doctor_live::render(&live));
                failed |= live.has_failures();
            }
            Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
        }
        Command::Run(args) => {
            let loaded = config::load(config_path.as_deref())?;
            let dirs = loaded.config.data_dirs();
            dirs.ensure()?;
            // Keep the console for the task itself; details go to the log file.
            let filter =
                log_options.filter.clone().or_else(|| (!cli.verbose).then(|| "warn".to_owned()));
            let _guard =
                logging::init(LogOptions { filter, log_dir: Some(dirs.logs), ..log_options })?;
            run::run(args, loaded.config)
        }
        Command::Tasks { limit } => {
            let _guard = logging::init(log_options)?;
            let loaded = config::load(config_path.as_deref())?;
            print!(
                "{}",
                history::render(&history::list(&loaded.config.data_dirs().workspaces, limit))
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Resume(args) => {
            let loaded = config::load(config_path.as_deref())?;
            let dirs = loaded.config.data_dirs();
            dirs.ensure()?;
            let filter =
                log_options.filter.clone().or_else(|| (!cli.verbose).then(|| "warn".to_owned()));
            let _guard =
                logging::init(LogOptions { filter, log_dir: Some(dirs.logs), ..log_options })?;
            run::resume(args, loaded.config)
        }
        Command::Delete(args) => {
            let _guard = logging::init(log_options)?;
            let loaded = config::load(config_path.as_deref())?;
            delete::run(args, &loaded.config.data_dirs().workspaces)
        }
        Command::Lab { command } => {
            let _guard = logging::init(log_options)?;
            let loaded = config::load(config_path.as_deref())?;
            lab::run(command, &loaded.config)
        }
        Command::Eval(args) => {
            let _guard = logging::init(log_options)?;
            let loaded = config::load(config_path.as_deref())?;
            eval::run(args, loaded.config)
        }
        Command::Auth { command } => {
            auth::run(command)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Serve { open } => {
            let loaded = config::load(config_path.as_deref())?;
            let dirs = loaded.config.data_dirs();
            dirs.ensure()?;
            let _guard = logging::init(LogOptions { log_dir: Some(dirs.logs), ..log_options })?;
            tracing::info!(
                version = kairos_core::VERSION,
                config = %describe_source(&loaded.source),
                "starting kairos"
            );
            serve::run(loaded.config.clone(), loaded.file_path(), open, shutdown_signal())
        }
    }
}

/// Starts the connected services once to report whether they work, the way
/// the Kairos window lists them. Secrets come from the credential store.
fn mcp_status(
    config: &kairos_core::Config,
) -> anyhow::Result<Vec<kairos_tools::mcp::ServerStatus>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start async runtime")?;
    Ok(runtime.block_on(async {
        let connections =
            kairos_core::connections::Connections::new(config, secrets::system_vault());
        connections.discover_registry(config).await;
        connections.settle(kairos_core::toolbox::MCP_CONNECT_TIMEOUT).await;
        let status = connections.hub().status();
        connections.hub().clone().shutdown().await;
        status
    }))
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "cannot listen for Ctrl+C; stopping");
    }
}

fn describe_source(source: &ConfigSource) -> String {
    match source {
        ConfigSource::Defaults => "built-in defaults".to_owned(),
        ConfigSource::File(path) => path.display().to_string(),
    }
}

fn render_config(loaded: &LoadedConfig) -> anyhow::Result<String> {
    let body = toml::to_string_pretty(&loaded.config).context("cannot render config")?;
    let mut out = format!("# source: {}\n", describe_source(&loaded.source));
    if matches!(loaded.source, ConfigSource::Defaults)
        && let Some(path) = config::default_config_path()
    {
        out.push_str(&format!("# create {} to override\n", path.display()));
    }
    out.push_str(&format!("# data directory: {}\n\n", loaded.config.data_dirs().root.display()));
    out.push_str(&body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use kairos_core::Config;

    use super::*;

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn global_flags_work_after_the_subcommand() {
        let cli = Cli::try_parse_from(["kairos", "config", "show", "--config", "x.toml", "-v"])
            .expect("parses");
        assert_eq!(cli.config, Some(PathBuf::from("x.toml")));
        assert!(cli.verbose);
        assert!(matches!(cli.command, Command::Config { command: ConfigCommand::Show }));
    }

    #[test]
    fn rendered_config_is_valid_toml_for_the_same_config() {
        let loaded = LoadedConfig { config: Config::default(), source: ConfigSource::Defaults };
        let text = render_config(&loaded).expect("renders");
        assert!(text.starts_with("# source: built-in defaults\n"), "{text}");
        assert_eq!(Config::from_toml_str(&text).ok(), Some(Config::default()));
    }
}
