//! The MXC checks on Windows.

use std::{fs, path::Path};

use mxc_sdk::v1::{
    self, ContainerRequest, ExecutionRequest, FilesystemPolicy, NetworkAction, NetworkEgressPolicy,
    NetworkPeerPolicy, NetworkPolicy, NetworkRulePolicy, ProvisionRequest, WaitResult, container,
};

use crate::{
    Check, ContainedCommand, ContainedOutput, LabOptions, Network, Outcome, encode_powershell,
    parse_facts,
};

const TIMEOUT_MS: u32 = 60_000;
const MARKER: &str = "kairos-mxc-ok";

pub(crate) fn run_lab(scratch: &Path, options: LabOptions) -> Vec<Check> {
    let mut checks = Vec::new();

    let backends = v1::available_backends();
    let names: Vec<String> = backends
        .iter()
        .map(|b| match &b.tier {
            Some(tier) => format!("{} ({tier})", b.backend),
            None => b.backend.clone(),
        })
        .collect();
    checks.push(Check::new(
        "backends",
        if names.is_empty() { Outcome::Fail } else { Outcome::Info },
        if names.is_empty() {
            "no MXC backend is available on this PC".to_owned()
        } else {
            names.join(", ")
        },
    ));

    let has =
        |name: &str| backends.iter().any(|b| b.backend.replace('_', "").eq_ignore_ascii_case(name));
    if has("processcontainer") {
        process_checks(scratch, &mut checks);
    } else {
        checks.push(Check::new(
            "process container",
            Outcome::Skip,
            "not available; it may need Settings > System > AI components > Experimental agentic features",
        ));
    }

    if !options.session {
        checks.push(Check::new(
            "isolated session",
            Outcome::Skip,
            "not requested (run with --session)",
        ));
    } else if has("isolationsession") {
        session_checks(&mut checks);
    } else {
        checks.push(Check::new("isolated session", Outcome::Skip, "not available on this PC"));
    }
    checks
}

fn describe(result: &Result<v1::ExecutionResult, v1::Error>) -> String {
    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let mut text = format!("{:?}", output.outcome);
            let out = stdout.trim();
            if !out.is_empty() {
                text.push_str(&format!("; stdout: {}", out.chars().take(300).collect::<String>()));
            }
            let err = stderr.trim();
            if !err.is_empty() {
                text.push_str(&format!("; stderr: {}", err.chars().take(300).collect::<String>()));
            }
            text
        }
        Err(error) => format!("error: {error}"),
    }
}

fn exited_ok(result: &Result<v1::ExecutionResult, v1::Error>) -> bool {
    matches!(result, Ok(output) if output.outcome == WaitResult::Exited(0))
}

fn request(command: String, scratch: &Path, network: Option<NetworkAction>) -> ContainerRequest {
    let workdir = scratch.display().to_string();
    ContainerRequest {
        working_directory: Some(workdir.clone()),
        timeout_ms: Some(TIMEOUT_MS),
        filesystem: Some(FilesystemPolicy { readwrite_paths: vec![workdir], ..Default::default() }),
        network: network.map(|default| NetworkPolicy {
            egress: Some(NetworkEgressPolicy { default: Some(default), ..Default::default() }),
            ..Default::default()
        }),
        ..ContainerRequest::new(command)
    }
}

fn powershell(script: &str) -> String {
    format!(
        "powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        encode_powershell(script)
    )
}

fn process_checks(scratch: &Path, checks: &mut Vec<Check>) {
    let echo = request(format!("cmd.exe /c echo {MARKER}"), scratch, None);
    match v1::probe(Some(&echo)) {
        Ok(probe) => checks.push(Check::new(
            "process probe",
            if probe.tier.is_some() { Outcome::Info } else { Outcome::Fail },
            format!(
                "tier: {:?}; warnings: {:?}; error: {:?}",
                probe.tier, probe.warnings, probe.error
            ),
        )),
        Err(error) => {
            checks.push(Check::new("process probe", Outcome::Fail, format!("error: {error}")))
        }
    }

    let result = v1::run(echo, Default::default());
    let ok =
        matches!(&result, Ok(output) if String::from_utf8_lossy(&output.stdout).contains(MARKER));
    checks.push(Check::new(
        "process run",
        if ok { Outcome::Pass } else { Outcome::Fail },
        describe(&result),
    ));

    let inside = scratch.join("inside.txt");
    let result = v1::run(
        request(format!("cmd.exe /c echo inside> \"{}\"", inside.display()), scratch, None),
        Default::default(),
    );
    let ok = inside.is_file();
    checks.push(Check::new(
        "write inside workdir",
        if ok { Outcome::Pass } else { Outcome::Fail },
        format!("file created: {ok}; {}", describe(&result)),
    ));

    // Somewhere the user can write but the container must not.
    let outside = std::env::var_os("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| scratch.parent().unwrap_or(scratch).to_path_buf())
        .join("kairos-mxc-outside-test.txt");
    let _ = fs::remove_file(&outside);
    let result = v1::run(
        request(format!("cmd.exe /c echo outside> \"{}\"", outside.display()), scratch, None),
        Default::default(),
    );
    let escaped = outside.is_file();
    if escaped {
        let _ = fs::remove_file(&outside);
    }
    checks.push(Check::new(
        "write outside blocked",
        if escaped { Outcome::Fail } else { Outcome::Pass },
        format!("file created outside: {escaped}; {}", describe(&result)),
    ));

    let fetch = "try { $r = Invoke-WebRequest -Uri 'https://example.com' -UseBasicParsing -TimeoutSec 15; \"status=$($r.StatusCode)\" } catch { \"blocked=$($_.Exception.Message)\" }";
    for (name, action, want_blocked) in [
        ("network denied", NetworkAction::Deny, true),
        ("network allowed", NetworkAction::Allow, false),
    ] {
        let result = v1::run(request(powershell(fetch), scratch, Some(action)), Default::default());
        let stdout = result
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let reached = stdout.contains("status=200");
        let ok = if want_blocked { !reached } else { reached };
        checks.push(Check::new(
            name,
            if ok { Outcome::Pass } else { Outcome::Fail },
            describe(&result),
        ));
    }
}

const SESSION_SCRIPT: &str = r#"
"session=$((Get-Process -Id $PID).SessionId)"
"user=$([Environment]::UserName)"
try {
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  "screen=$($b.Width)x$($b.Height)"
  $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
  "capture=ok"
} catch { "capture=failed: $($_.Exception.Message)" }
try {
  Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class KairosInput { [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X; public int Y; } [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y); [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p); }'
  $set = [KairosInput]::SetCursorPos(50, 60)
  $p = New-Object KairosInput+POINT
  [void][KairosInput]::GetCursorPos([ref]$p)
  "input=set=$set pos=$($p.X),$($p.Y)"
} catch { "input=failed: $($_.Exception.Message)" }
try {
  $n = Start-Process notepad.exe -PassThru
  Start-Sleep -Seconds 3
  $n.Refresh()
  if ($n.MainWindowHandle -ne 0) { "window=ok" } else { "window=no window" }
  Stop-Process -Id $n.Id -Force
} catch { "window=failed: $($_.Exception.Message)" }
"#;

/// Removes the session (and its temporary account) even on early return.
struct Teardown(v1::ContainerId);

impl Drop for Teardown {
    fn drop(&mut self) {
        let _ = container::stop_container(&self.0, Default::default());
        let _ = container::deprovision_container(&self.0, Default::default());
    }
}

fn host_session() -> Option<String> {
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-Process -Id $PID).SessionId",
        ])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()).filter(|s| !s.is_empty())
}

fn session_checks(checks: &mut Vec<Check>) {
    let provisioned = match container::provision_container(
        ProvisionRequest::isolation_session(None),
        Default::default(),
    ) {
        Ok(provisioned) => provisioned,
        Err(error) => {
            checks.push(Check::new("session provision", Outcome::Fail, format!("error: {error}")));
            return;
        }
    };
    let teardown = Teardown(provisioned.container_id);
    checks.push(Check::new(
        "session provision",
        Outcome::Pass,
        format!("warnings: {:?}", provisioned.warnings),
    ));

    if let Err(error) = container::start_container(&teardown.0, Default::default()) {
        checks.push(Check::new("session start", Outcome::Fail, format!("error: {error}")));
        return;
    }

    let exec = ExecutionRequest {
        timeout_ms: Some(TIMEOUT_MS),
        ..ExecutionRequest::new(powershell(SESSION_SCRIPT))
    };
    let result = container::run_in_container(&teardown.0, exec, Default::default());
    let stdout = result
        .as_ref()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    if !exited_ok(&result) && stdout.is_empty() {
        checks.push(Check::new("session run", Outcome::Fail, describe(&result)));
        return;
    }
    let facts = parse_facts(&stdout);
    let fact = |key: &str| {
        facts.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_default()
    };

    let host = host_session().unwrap_or_default();
    let session = fact("session");
    let separate = !session.is_empty() && session != host;
    checks.push(Check::new(
        "separate session",
        if separate { Outcome::Pass } else { Outcome::Fail },
        format!("inside: {session} as {}; yours: {host}", fact("user")),
    ));
    let capture = fact("capture");
    checks.push(Check::new(
        "screen capture inside",
        if capture == "ok" { Outcome::Pass } else { Outcome::Fail },
        format!("{capture}; screen {}", fact("screen")),
    ));
    let input = fact("input");
    checks.push(Check::new(
        "mouse input inside",
        if input.contains("set=True") && input.contains("pos=50,60") {
            Outcome::Pass
        } else {
            Outcome::Fail
        },
        input,
    ));
    let window = fact("window");
    checks.push(Check::new(
        "open a window inside",
        if window == "ok" { Outcome::Pass } else { Outcome::Fail },
        window,
    ));
    drop(teardown);
    checks.push(Check::new("session cleanup", Outcome::Info, "stopped and removed"));
}

fn has_process_container() -> bool {
    v1::available_backends()
        .iter()
        .any(|b| b.backend.replace('_', "").eq_ignore_ascii_case("processcontainer"))
}

/// Proves the process container works by running a trivial command in it.
pub(crate) fn probe() -> Result<String, String> {
    if !has_process_container() {
        return Err("this PC has no process container (Settings > System > AI components > \
                    Experimental agentic features may turn it on)"
            .to_owned());
    }
    let scratch = std::env::temp_dir().join(format!("kairos-probe-{}", std::process::id()));
    fs::create_dir_all(&scratch).map_err(|error| format!("cannot prepare the check: {error}"))?;
    let echo = request(format!("cmd.exe /c echo {MARKER}"), &scratch, None);
    let result = v1::run(echo, Default::default());
    let _ = fs::remove_dir_all(&scratch);
    match &result {
        Ok(output) if String::from_utf8_lossy(&output.stdout).contains(MARKER) => {
            Ok("process container".to_owned())
        }
        other => Err(describe(other)),
    }
}

/// Addresses of `hosts`, as one rule per address; hosts that do not resolve are skipped.
fn allowed_peers(hosts: &[String]) -> Vec<NetworkRulePolicy> {
    use std::net::ToSocketAddrs;
    hosts
        .iter()
        .flat_map(|host| (host.as_str(), 443).to_socket_addrs().into_iter().flatten())
        .map(|addr| NetworkRulePolicy {
            to: Some(vec![NetworkPeerPolicy::new(match addr.ip() {
                std::net::IpAddr::V4(ip) => format!("{ip}/32"),
                std::net::IpAddr::V6(ip) => format!("{ip}/128"),
            })]),
            ports: None,
        })
        .collect()
}

pub(crate) fn run_contained(command: &ContainedCommand) -> Result<ContainedOutput, String> {
    let paths = |list: &[std::path::PathBuf]| -> Vec<String> {
        list.iter().map(|p| p.display().to_string()).collect()
    };
    let egress = match &command.network {
        Network::Allow => {
            NetworkEgressPolicy { default: Some(NetworkAction::Allow), ..Default::default() }
        }
        Network::Deny => {
            NetworkEgressPolicy { default: Some(NetworkAction::Deny), ..Default::default() }
        }
        Network::Only(hosts) => NetworkEgressPolicy {
            default: Some(NetworkAction::Deny),
            allow: Some(allowed_peers(hosts)),
            ..Default::default()
        },
    };
    let line = format!(
        "powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
        encode_powershell(&command.script)
    );
    let request = ContainerRequest {
        working_directory: Some(command.workdir.display().to_string()),
        timeout_ms: Some(u32::try_from(command.timeout.as_millis()).unwrap_or(u32::MAX)),
        filesystem: Some(FilesystemPolicy {
            readwrite_paths: paths(&command.writable),
            denied_paths: paths(&command.denied),
            ..Default::default()
        }),
        network: Some(NetworkPolicy { egress: Some(egress), ..Default::default() }),
        environment: Some(command.environment.clone()),
        inherit_default_environment: Some(false),
        ..ContainerRequest::new(line)
    };
    let output = v1::run(request, Default::default()).map_err(|error| error.to_string())?;
    let (exit_code, timed_out) = match output.outcome {
        WaitResult::Exited(code) => (Some(code), false),
        _ => (None, true),
    };
    Ok(ContainedOutput { exit_code, stdout: output.stdout, stderr: output.stderr, timed_out })
}
