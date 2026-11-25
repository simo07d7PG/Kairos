//! Process isolation for shell commands: whether this PC supports it, and
//! running one PowerShell script inside it.
//!
//! The probe is injectable ([`Prober`]) so the plumbing (available,
//! unavailable, too slow) is tested without MXC. Only Windows has a real
//! backend; elsewhere nothing is contained.

use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

/// What the probe found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolationStatus {
    /// Commands can run contained; the text says which backend.
    Available { detail: String },
    /// They cannot, and why.
    Unavailable { reason: String },
    /// The probe did not answer in time, so isolation is not used.
    TimedOut,
}

impl IsolationStatus {
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

/// Checks whether contained execution works here. May block.
pub trait Prober: Send + Sync + 'static {
    /// `Ok(detail)` when it works, `Err(reason)` when it does not.
    fn probe(&self) -> Result<String, String>;
}

/// Runs the probe on its own thread and waits at most `timeout`. A probe that
/// is still running afterwards is left behind and counts as not available.
pub fn probe_bounded(prober: Arc<dyn Prober>, timeout: Duration) -> IsolationStatus {
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("isolation-probe".to_owned()).spawn(move || {
        let _ = sender.send(prober.probe());
    });
    if let Err(error) = spawned {
        return IsolationStatus::Unavailable { reason: format!("cannot start the check: {error}") };
    }
    match receiver.recv_timeout(timeout) {
        Ok(Ok(detail)) => IsolationStatus::Available { detail },
        Ok(Err(reason)) => IsolationStatus::Unavailable { reason },
        Err(_) => IsolationStatus::TimedOut,
    }
}

/// The real probe: MXC's process container on Windows.
pub struct SystemProber;

impl Prober for SystemProber {
    fn probe(&self) -> Result<String, String> {
        #[cfg(windows)]
        {
            crate::windows::probe()
        }
        #[cfg(not(windows))]
        {
            Err("process isolation (MXC) is only available on Windows 11".to_owned())
        }
    }
}

/// What a contained command may reach on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Network {
    Allow,
    Deny,
    /// Only these hosts (resolved to addresses when the command starts).
    Only(Vec<String>),
}

/// One PowerShell script and the limits to run it under.
#[derive(Debug, Clone)]
pub struct ContainedCommand {
    pub script: String,
    pub workdir: PathBuf,
    /// Folders the command may write.
    pub writable: Vec<PathBuf>,
    /// Folders it may neither read nor write.
    pub denied: Vec<PathBuf>,
    pub network: Network,
    pub timeout: Duration,
    /// The whole environment of the command; nothing else is inherited.
    pub environment: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainedOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

/// Runs the script contained. Blocks until it ends or the timeout passes.
pub fn run_contained(command: &ContainedCommand) -> Result<ContainedOutput, String> {
    #[cfg(windows)]
    {
        crate::windows::run_contained(command)
    }
    #[cfg(not(windows))]
    {
        let _ = command;
        Err("process isolation (MXC) is only available on Windows 11".to_owned())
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

    struct Slow;
    impl Prober for Slow {
        fn probe(&self) -> Result<String, String> {
            std::thread::sleep(Duration::from_secs(5));
            Ok("late".to_owned())
        }
    }

    #[test]
    fn an_injected_prober_decides_the_status() {
        let ok =
            probe_bounded(Arc::new(Fixed(Ok("process container".into()))), Duration::from_secs(2));
        assert_eq!(ok, IsolationStatus::Available { detail: "process container".into() });
        assert!(ok.is_available());
        let no = probe_bounded(Arc::new(Fixed(Err("no backend".into()))), Duration::from_secs(2));
        assert_eq!(no, IsolationStatus::Unavailable { reason: "no backend".into() });
        assert!(!no.is_available());
    }

    #[test]
    fn a_slow_probe_times_out() {
        let started = std::time::Instant::now();
        let status = probe_bounded(Arc::new(Slow), Duration::from_millis(100));
        assert_eq!(status, IsolationStatus::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn other_platforms_have_no_backend() {
        if !cfg!(windows) {
            assert!(SystemProber.probe().is_err());
            let command = ContainedCommand {
                script: "echo hi".into(),
                workdir: PathBuf::from("."),
                writable: Vec::new(),
                denied: Vec::new(),
                network: Network::Allow,
                timeout: Duration::from_secs(1),
                environment: Vec::new(),
            };
            assert!(run_contained(&command).is_err());
        }
    }
}
