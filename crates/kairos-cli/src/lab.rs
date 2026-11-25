//! `kairos lab`: experiments that check what this PC supports before
//! Kairos relies on it. The check of the real API is `kairos eval --live`.

use std::{fs, process::ExitCode};

use anyhow::Context;
use clap::Subcommand;
use kairos_core::Config;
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
}

pub fn run(command: LabCommand, config: &Config) -> anyhow::Result<ExitCode> {
    match command {
        LabCommand::Sandbox { session } => sandbox(config, session),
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
