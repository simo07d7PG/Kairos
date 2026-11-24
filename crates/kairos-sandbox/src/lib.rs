//! Contained execution through Microsoft Execution Containers (MXC).
//!
//! M3.5 uses this crate to find out, on the user's own PC, what MXC can do
//! for Kairos: run shell commands in a process container that can only
//! touch the working directory, and run screen work in an isolated session
//! with its own desktop. [`run_lab`] performs those checks and returns a
//! report. [`probe_bounded`] and [`run_contained`] are what shell commands use.

use std::path::Path;

mod isolation;
#[cfg(windows)]
mod windows;

pub use isolation::{
    ContainedCommand, ContainedOutput, IsolationStatus, Network, Prober, SystemProber,
    probe_bounded, run_contained,
};

/// Result of one lab check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub outcome: Outcome,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Behaved as Kairos needs.
    Pass,
    /// Did not behave as Kairos needs.
    Fail,
    /// Could not be checked here, e.g. the backend is missing.
    Skip,
    /// Facts to report, not judged.
    Info,
}

impl Check {
    pub fn new(name: &str, outcome: Outcome, detail: impl Into<String>) -> Self {
        Self { name: name.to_owned(), outcome, detail: detail.into() }
    }
}

/// Which lab checks to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabOptions {
    /// Also provision an isolated session. This creates and removes a
    /// temporary Windows account and briefly opens Notepad inside it.
    pub session: bool,
}

/// Runs the MXC checks. `scratch` must be an empty, writable directory used
/// as the container's working directory. Blocks for up to a few minutes.
pub fn run_lab(scratch: &Path, options: LabOptions) -> Vec<Check> {
    #[cfg(windows)]
    {
        windows::run_lab(scratch, options)
    }
    #[cfg(not(windows))]
    {
        let _ = (scratch, options);
        vec![Check::new("platform", Outcome::Skip, "MXC checks only run on Windows 11")]
    }
}

/// Encodes a PowerShell script for `-EncodedCommand` (UTF-16LE, base64),
/// which avoids every quoting problem of passing scripts on a command line.
pub fn encode_powershell(script: &str) -> String {
    use base64::Engine;
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Parses `key=value` lines printed by the lab scripts.
pub fn parse_facts(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .filter(|(key, _)| !key.is_empty() && !key.contains(' '))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_powershell_as_utf16le_base64() {
        // "hi" in UTF-16LE is 68 00 69 00.
        assert_eq!(encode_powershell("hi"), "aABpAA==");
        assert!(!encode_powershell("Write-Output '한글'").is_empty());
    }

    #[test]
    fn parses_key_value_facts() {
        let facts =
            parse_facts("session=3\r\ncapture=ok\nnoise line\ninput=set=True pos=50,60\n=bad\n");
        assert_eq!(
            facts,
            [
                ("session".to_owned(), "3".to_owned()),
                ("capture".to_owned(), "ok".to_owned()),
                ("input".to_owned(), "set=True pos=50,60".to_owned()),
            ]
        );
    }

    #[test]
    fn other_platforms_skip() {
        if !cfg!(windows) {
            let dir = tempfile::tempdir().expect("temp dir");
            let checks = run_lab(dir.path(), LabOptions { session: true });
            assert_eq!(checks.len(), 1);
            assert_eq!(checks[0].outcome, Outcome::Skip);
        }
    }
}
