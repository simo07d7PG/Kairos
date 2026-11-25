//! Runs shell commands: PowerShell on Windows, bash (or sh) elsewhere.
//!
//! Every call starts a fresh process in the given directory with no
//! standard input, so a command that waits for input fails instead of
//! hanging. The process is killed when the timeout passes.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::process::Command;

use crate::{
    output::{DEFAULT_LIMIT, truncate_middle},
    wsl,
};

/// Process creation flag: no console window for the child.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Environment variables that hold Kairos's own credentials. No process started for the agent
/// (shell and WSL commands, contained commands, MCP servers) inherits them: whatever a command
/// prints goes into the conversation and its stored transcript.
pub const SECRET_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// Removes Kairos's credentials from what `command` inherits.
pub fn scrub(command: &mut Command) -> &mut Command {
    for name in SECRET_ENV {
        command.env_remove(name);
    }
    command
}

/// This process's environment without Kairos's credentials, for a child that is given its
/// environment whole.
pub fn environment() -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(name, _)| !SECRET_ENV.iter().any(|secret| secret.eq_ignore_ascii_case(name)))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl ShellOutput {
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }

    /// Text sent back to the model.
    pub fn render(&self, timeout: Duration) -> String {
        let mut out = String::new();
        if !self.stdout.is_empty() {
            out.push_str(&self.stdout);
        }
        if !self.stderr.is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("[stderr]\n");
            out.push_str(&self.stderr);
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if self.timed_out {
            out.push_str(&format!("[killed after {} s timeout]", timeout.as_secs()));
        } else {
            match self.exit_code {
                Some(code) => out.push_str(&format!("[exit code {code}]")),
                None => out.push_str("[terminated by signal]"),
            }
        }
        truncate_middle(&out, DEFAULT_LIMIT)
    }
}

/// The shell used on this platform, e.g. `PowerShell` or `bash`.
pub fn shell_name() -> &'static str {
    shell_program().1
}

/// Program and display name.
fn shell_program() -> (PathBuf, &'static str) {
    if cfg!(windows) {
        match find_in_path("pwsh.exe") {
            Some(path) => (path, "PowerShell 7"),
            None => (PathBuf::from("powershell.exe"), "Windows PowerShell"),
        }
    } else {
        match find_in_path("bash") {
            Some(path) => (path, "bash"),
            None => (PathBuf::from("/bin/sh"), "sh"),
        }
    }
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|candidate| candidate.is_file())
}

/// The PowerShell script that runs `command`: UTF-8 output first, so
/// non-ASCII output (e.g. Korean file names) survives.
pub fn powershell_script(command: &str) -> String {
    format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; {command}"
    )
}

fn build(command: &str) -> Command {
    let (program, _) = shell_program();
    let mut cmd = Command::new(program);
    if cfg!(windows) {
        let script = powershell_script(command);
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ]);
    } else {
        cmd.args(["-c", command]);
    }
    // The app has no console of its own; without this a console window flashes per command and
    // can take focus away from the screen the agent is working on.
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    scrub(&mut cmd);
    cmd
}

/// Runs `command` in `cwd`, killing it after `timeout`.
pub async fn run(command: &str, cwd: &Path, timeout: Duration) -> std::io::Result<ShellOutput> {
    run_process(build(command), cwd, timeout).await
}

/// Runs `command` with bash in the given WSL distro, starting in `cwd`
/// (translated to its Linux path). Same limits and output as [`run`].
pub async fn run_wsl(
    distro: &str,
    command: &str,
    cwd: &Path,
    timeout: Duration,
) -> std::io::Result<ShellOutput> {
    let linux_cwd = wsl::to_wsl_path(&cwd.display().to_string()).ok_or_else(|| {
        std::io::Error::other(format!(
            "the working folder {} cannot be reached from WSL",
            cwd.display()
        ))
    })?;
    let (program, args) = wsl::command_line(distro, &linux_cwd, command, timeout.as_secs().max(1));
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    scrub(&mut cmd);
    // The time limit is also enforced inside the distro; this one leaves it a little time to act.
    let mut output = run_process(cmd, cwd, timeout + Duration::from_secs(4)).await?;
    if output.exit_code == Some(wsl::TIMEOUT_EXIT) {
        output.timed_out = true;
        output.exit_code = None;
    }
    Ok(output)
}

async fn run_process(
    mut command: Command,
    cwd: &Path,
    timeout: Duration,
) -> std::io::Result<ShellOutput> {
    let child = command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(output) => {
            let output = output?;
            Ok(ShellOutput {
                exit_code: output.status.code(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                timed_out: false,
            })
        }
        // Dropping the future drops the child, which kills it.
        Err(_) => Ok(ShellOutput {
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn captures_output_and_exit_code() {
        let dir = tempfile::tempdir().expect("temp dir");
        let command = if cfg!(windows) {
            "Write-Output 'hello 안녕'; [Console]::Error.WriteLine('oops'); exit 3"
        } else {
            "echo 'hello 안녕'; echo oops >&2; exit 3"
        };
        let output = run(command, dir.path(), LONG).await.expect("runs");
        assert_eq!(output.exit_code, Some(3));
        assert!(output.stdout.contains("hello 안녕"), "{output:?}");
        assert!(output.stderr.contains("oops"), "{output:?}");
        assert!(!output.success());

        let text = output.render(LONG);
        assert!(text.contains("[stderr]") && text.ends_with("[exit code 3]"), "{text}");
    }

    #[tokio::test]
    async fn runs_in_the_given_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("marker.txt"), "x").expect("write");
        let command = if cfg!(windows) { "Get-ChildItem -Name" } else { "ls" };
        let output = run(command, dir.path(), LONG).await.expect("runs");
        assert!(output.success(), "{output:?}");
        assert!(output.stdout.contains("marker.txt"), "{output:?}");
    }

    #[tokio::test]
    async fn kills_commands_that_time_out() {
        let dir = tempfile::tempdir().expect("temp dir");
        let command = if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" };
        let started = std::time::Instant::now();
        let output = run(command, dir.path(), Duration::from_millis(500)).await.expect("runs");
        assert!(output.timed_out);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(output.render(Duration::from_millis(500)).contains("timeout"));
    }

    #[tokio::test]
    async fn commands_do_not_inherit_the_api_key() {
        // Every command the agent runs is built with the credentials removed.
        for command in [build("echo"), {
            let mut wsl = Command::new("wsl.exe");
            scrub(&mut wsl);
            wsl
        }] {
            let removed: Vec<String> = command
                .as_std()
                .get_envs()
                .filter(|(_, value)| value.is_none())
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect();
            for secret in SECRET_ENV {
                assert!(removed.iter().any(|name| name == secret), "{removed:?}");
            }
        }
        // A child given the key anyway sees nothing once scrubbed; other variables pass.
        let dir = tempfile::tempdir().expect("temp dir");
        let line = if cfg!(windows) {
            "Write-Output \"key=[$env:ANTHROPIC_API_KEY] token=[$env:ANTHROPIC_AUTH_TOKEN] other=[$env:KAIROS_TEST_VISIBLE]\""
        } else {
            "echo \"key=[$ANTHROPIC_API_KEY] token=[$ANTHROPIC_AUTH_TOKEN] other=[$KAIROS_TEST_VISIBLE]\""
        };
        let mut command = build(line);
        command.env("ANTHROPIC_API_KEY", "sk-ant-test-secret").env("ANTHROPIC_AUTH_TOKEN", "t");
        command.env("KAIROS_TEST_VISIBLE", "yes");
        scrub(&mut command);
        let output = run_process(command, dir.path(), LONG).await.expect("runs");
        assert!(output.stdout.contains("key=[] token=[]"), "{output:?}");
        assert!(output.stdout.contains("other=[yes]"), "{output:?}");
        let names: Vec<String> = environment().into_iter().map(|(name, _)| name).collect();
        assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("ANTHROPIC_API_KEY")));
    }

    #[tokio::test]
    async fn commands_cannot_read_stdin() {
        let dir = tempfile::tempdir().expect("temp dir");
        let command = if cfg!(windows) {
            "$x = [Console]::In.ReadLine(); Write-Output \"got:$x\""
        } else {
            "read x; echo \"got:$x\""
        };
        let output = run(command, dir.path(), Duration::from_secs(30)).await.expect("runs");
        assert!(!output.timed_out, "should not wait for input");
    }
}
