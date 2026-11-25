//! Shell commands inside process isolation, where this PC has it.
//!
//! The probe runs once per launch and is bounded in time. When it passes,
//! commands that do not need to leave run contained: the working folder is
//! writable, the rest of the user profile is not, and the Kairos data folder
//! cannot be read. When it does not pass, nothing changes: commands run as
//! before. Isolation is one line of defense among several, never the only one.

use std::{
    fmt,
    io::Result as IoResult,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
pub use kairos_sandbox::{IsolationStatus, Network, Prober};

use crate::shell::ShellOutput;

/// How long the startup probe may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// One command to run contained.
#[derive(Debug, Clone)]
pub struct IsolatedRun<'a> {
    pub command: &'a str,
    pub workdir: &'a Path,
    /// Folders it may write (the working folder).
    pub writable: Vec<PathBuf>,
    /// Folders it may not even read (the Kairos data folder).
    pub denied: Vec<PathBuf>,
    pub network: Network,
    pub timeout: Duration,
}

/// Runs commands contained, and says whether it can.
#[async_trait]
pub trait Isolation: Send + Sync + fmt::Debug {
    fn status(&self) -> IsolationStatus;

    /// Runs the command contained. Only called when [`Isolation::status`] is available.
    async fn run(&self, request: IsolatedRun<'_>) -> IoResult<ShellOutput>;
}

/// No isolation, for a PC without it or when it is turned off.
#[derive(Debug, Clone)]
pub struct Unavailable(pub IsolationStatus);

impl Unavailable {
    pub fn because(reason: &str) -> Self {
        Self(IsolationStatus::Unavailable { reason: reason.to_owned() })
    }
}

#[async_trait]
impl Isolation for Unavailable {
    fn status(&self) -> IsolationStatus {
        self.0.clone()
    }

    async fn run(&self, _request: IsolatedRun<'_>) -> IoResult<ShellOutput> {
        Err(std::io::Error::other("process isolation is not available"))
    }
}

/// MXC process isolation, probed once.
#[derive(Debug, Clone)]
pub struct SystemIsolation {
    status: IsolationStatus,
}

impl SystemIsolation {
    /// Probes this PC now (blocks for at most [`PROBE_TIMEOUT`]).
    pub fn probe() -> Self {
        Self::with_prober(Arc::new(kairos_sandbox::SystemProber), PROBE_TIMEOUT)
    }

    /// Probes with `prober`, for tests.
    pub fn with_prober(prober: Arc<dyn Prober>, timeout: Duration) -> Self {
        Self { status: kairos_sandbox::probe_bounded(prober, timeout) }
    }
}

#[async_trait]
impl Isolation for SystemIsolation {
    fn status(&self) -> IsolationStatus {
        self.status.clone()
    }

    async fn run(&self, request: IsolatedRun<'_>) -> IoResult<ShellOutput> {
        let command = kairos_sandbox::ContainedCommand {
            script: crate::shell::powershell_script(request.command),
            workdir: request.workdir.to_path_buf(),
            writable: request.writable,
            denied: request.denied,
            network: request.network,
            timeout: request.timeout,
            environment: crate::shell::environment(),
        };
        let timeout = request.timeout;
        let run = tokio::task::spawn_blocking(move || kairos_sandbox::run_contained(&command));
        // The container enforces the limit too; this one covers a stuck call.
        let waited = tokio::time::timeout(timeout + Duration::from_secs(10), run).await;
        match waited {
            Ok(Ok(Ok(output))) => Ok(ShellOutput {
                exit_code: output.exit_code,
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                timed_out: output.timed_out,
            }),
            Ok(Ok(Err(error))) => Err(std::io::Error::other(error)),
            Ok(Err(error)) => Err(std::io::Error::other(error.to_string())),
            Err(_) => Ok(ShellOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Result<String, String>);
    impl Prober for Fixed {
        fn probe(&self) -> Result<String, String> {
            self.0.clone()
        }
    }

    struct Hangs;
    impl Prober for Hangs {
        fn probe(&self) -> Result<String, String> {
            std::thread::sleep(Duration::from_secs(5));
            Ok("late".to_owned())
        }
    }

    #[test]
    fn the_probe_result_is_kept_for_the_launch() {
        let available = SystemIsolation::with_prober(
            Arc::new(Fixed(Ok("process container".into()))),
            Duration::from_secs(2),
        );
        assert_eq!(
            available.status(),
            IsolationStatus::Available { detail: "process container".into() }
        );
        let unavailable = SystemIsolation::with_prober(
            Arc::new(Fixed(Err("no backend".into()))),
            Duration::from_secs(2),
        );
        assert_eq!(
            unavailable.status(),
            IsolationStatus::Unavailable { reason: "no backend".into() }
        );
        let slow = SystemIsolation::with_prober(Arc::new(Hangs), Duration::from_millis(100));
        assert_eq!(slow.status(), IsolationStatus::TimedOut);
        assert!(!slow.status().is_available());
    }

    #[tokio::test]
    async fn an_unavailable_backend_refuses_to_run() {
        let none = Unavailable::because("off");
        assert!(!none.status().is_available());
        let run = IsolatedRun {
            command: "echo hi",
            workdir: Path::new("."),
            writable: Vec::new(),
            denied: Vec::new(),
            network: Network::Allow,
            timeout: Duration::from_secs(1),
        };
        assert!(none.run(run).await.is_err());
    }
}
