//! `kairos doctor`: checks that this machine is ready to run Kairos.

use std::{fmt, fs, path::Path};

use kairos_core::{
    DataDirs,
    config::{self, ConfigSource},
    secrets::{self, KeySource},
};
use kairos_desktop::{Desktop, Support};
use kairos_tools::mcp::{ConnState, ServerSource, ServerStatus, TransportKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn has_failures(&self) -> bool {
        self.checks.iter().any(|check| check.status == Status::Fail)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for check in &self.checks {
            let label = match check.status {
                Status::Pass => "ok  ",
                Status::Warn => "warn",
                Status::Fail => "FAIL",
            };
            writeln!(f, "[{label}] {:<14} {}", check.name, check.detail)?;
        }
        let count = |status| self.checks.iter().filter(|check| check.status == status).count();
        writeln!(
            f,
            "\n{} passed, {} warnings, {} failed",
            count(Status::Pass),
            count(Status::Warn),
            count(Status::Fail)
        )
    }
}

/// Facts about the environment, gathered by the caller so the checks stay
/// free of global state.
pub struct Inputs<'a> {
    pub config_path: Option<&'a Path>,
    pub api_key: Option<KeySource>,
    pub desktop: &'a dyn Desktop,
    /// Connection state of every connected service.
    pub mcp: &'a [ServerStatus],
}

pub fn run(inputs: &Inputs<'_>) -> Report {
    let mut checks = Vec::new();

    let loaded = match config::load(inputs.config_path) {
        Ok(loaded) => {
            let detail = match &loaded.source {
                ConfigSource::Defaults => "no config file, using built-in defaults".to_owned(),
                ConfigSource::File(path) => format!("loaded {}", path.display()),
            };
            checks.push(check("config", Status::Pass, detail));
            Some(loaded)
        }
        Err(error) => {
            checks.push(check("config", Status::Fail, chain(error)));
            None
        }
    };

    // The data directory depends on the config, so it cannot be checked
    // when the config is broken.
    if let Some(loaded) = &loaded {
        let dirs = loaded.config.data_dirs();
        checks.push(match probe_writable(&dirs) {
            Ok(()) => check("data directory", Status::Pass, dirs.root.display().to_string()),
            Err(error) => check("data directory", Status::Fail, error),
        });
    }

    checks.push(match inputs.api_key {
        Some(source) => check("api key", Status::Pass, format!("found in {source}")),
        None => {
            let hint = if secrets::store_supported() {
                "run `kairos auth set` or set ANTHROPIC_API_KEY"
            } else {
                "set ANTHROPIC_API_KEY"
            };
            check("api key", Status::Warn, format!("not found; {hint} before running tasks"))
        }
    });

    let platform = inputs.desktop.platform();
    checks.push(match inputs.desktop.support() {
        Support::Ready => match inputs.desktop.screenshot() {
            Ok(shot) => check(
                "desktop",
                Status::Pass,
                format!(
                    "{platform}: screen capture works (sent as {}x{})",
                    shot.width, shot.height
                ),
            ),
            Err(error) => check(
                "desktop",
                Status::Fail,
                format!("{platform}: cannot capture the screen: {error}"),
            ),
        },
        Support::Planned => check(
            "desktop",
            Status::Pass,
            format!("{platform}: supported, desktop control not implemented yet"),
        ),
        Support::Unsupported => check(
            "desktop",
            Status::Warn,
            format!("{platform}: desktop control is only available on Windows"),
        ),
    });

    for server in inputs.mcp {
        checks.push(connection_check(server));
    }

    Report { checks }
}

/// One line for a connected service: its state, as the connections screen shows it.
fn connection_check(server: &ServerStatus) -> Check {
    let source = match server.source {
        ServerSource::Config => "config",
        ServerSource::WindowsRegistry => "Windows registry",
    };
    let transport = match server.transport {
        TransportKind::Stdio => "local",
        TransportKind::Http => "remote",
    };
    let who = format!("{} ({source}, {transport})", server.name);
    match &server.state {
        ConnState::Connected => {
            let off = server.tools_total.saturating_sub(server.tools);
            let note =
                if off > 0 { format!(", {off} switched off or refused") } else { String::new() };
            check(
                "connection",
                Status::Pass,
                format!("{who}: connected, {} tools{note}", server.tools),
            )
        }
        ConnState::Disabled => check("connection", Status::Pass, format!("{who}: switched off")),
        ConnState::Connecting => {
            check("connection", Status::Warn, format!("{who}: still connecting"))
        }
        ConnState::NeedsLogin(why) => check(
            "connection",
            Status::Warn,
            format!("{who}: sign-in needed ({why}); sign in from the Kairos window"),
        ),
        ConnState::LoggingIn(_) => check("connection", Status::Warn, format!("{who}: signing in")),
        ConnState::Failed(why) => {
            check("connection", Status::Warn, format!("{who}: failed: {why}"))
        }
    }
}

/// Renders an error together with its causes.
fn chain(error: kairos_core::Error) -> String {
    format!("{:#}", anyhow::Error::from(error))
}

fn check(name: &'static str, status: Status, detail: String) -> Check {
    Check { name, status, detail }
}

/// Creates the data directories and proves a file can be written there.
fn probe_writable(dirs: &DataDirs) -> Result<(), String> {
    dirs.ensure().map_err(chain)?;
    let probe = dirs.root.join(format!(".write-test-{}", std::process::id()));
    fs::write(&probe, b"kairos")
        .and_then(|()| fs::remove_file(&probe))
        .map_err(|error| format!("{} is not writable: {error}", dirs.root.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeDesktop(Support);

    impl Desktop for FakeDesktop {
        fn platform(&self) -> &'static str {
            "TestOS"
        }

        fn support(&self) -> Support {
            self.0
        }

        fn screenshot(&self) -> Result<kairos_desktop::Screenshot, kairos_desktop::DesktopError> {
            Ok(kairos_desktop::Screenshot { png: Vec::new(), width: 1430, height: 804 })
        }
    }

    fn status_of(report: &Report, name: &str) -> Option<Status> {
        report.checks.iter().find(|check| check.name == name).map(|check| check.status)
    }

    /// Writes a config whose data directory lives inside `dir`.
    fn write_config(dir: &Path, extra: &str) -> std::path::PathBuf {
        let path = dir.join("config.toml");
        let data = toml::Value::String(dir.join("data").display().to_string());
        fs::write(&path, format!("{extra}\n[paths]\ndata_dir = {data}\n")).expect("write config");
        path
    }

    #[test]
    fn healthy_environment_passes_everything() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = write_config(dir.path(), "");
        let report = run(&Inputs {
            config_path: Some(&config),
            api_key: Some(KeySource::Environment),
            desktop: &FakeDesktop(Support::Ready),
            mcp: &[],
        });

        assert!(!report.has_failures(), "{report}");
        assert!(report.checks.iter().all(|check| check.status == Status::Pass), "{report}");
        assert!(dir.path().join("data/logs").is_dir());
        let leftovers: Vec<_> = fs::read_dir(dir.path().join("data"))
            .expect("data dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".write-test"))
            .collect();
        assert!(leftovers.is_empty(), "probe file was left behind");
        assert!(report.to_string().ends_with("4 passed, 0 warnings, 0 failed\n"), "{report}");
    }

    #[test]
    fn missing_key_and_unsupported_os_warn_without_failing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = write_config(dir.path(), "");
        let report = run(&Inputs {
            config_path: Some(&config),
            api_key: None,
            desktop: &FakeDesktop(Support::Unsupported),
            mcp: &[],
        });

        assert!(!report.has_failures(), "{report}");
        assert_eq!(status_of(&report, "api key"), Some(Status::Warn));
        assert_eq!(status_of(&report, "desktop"), Some(Status::Warn));
    }

    #[test]
    fn broken_config_fails_and_skips_the_data_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = write_config(dir.path(), "[budget]\ndaily_usd = -1\n");
        let report = run(&Inputs {
            config_path: Some(&config),
            api_key: Some(KeySource::Environment),
            desktop: &FakeDesktop(Support::Ready),
            mcp: &[],
        });

        assert!(report.has_failures());
        assert_eq!(status_of(&report, "config"), Some(Status::Fail));
        assert!(report.to_string().contains("daily_usd"), "{report}");
        assert_eq!(status_of(&report, "data directory"), None);
        assert!(!dir.path().join("data").exists(), "nothing should be created");
    }

    #[test]
    fn unusable_data_directory_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        // A file where the data directory should be makes it impossible to create.
        fs::write(dir.path().join("data"), b"in the way").expect("write blocker");
        let config = write_config(dir.path(), "");
        let report = run(&Inputs {
            config_path: Some(&config),
            api_key: Some(KeySource::Environment),
            desktop: &FakeDesktop(Support::Ready),
            mcp: &[],
        });

        assert_eq!(status_of(&report, "config"), Some(Status::Pass));
        assert_eq!(status_of(&report, "data directory"), Some(Status::Fail));
        assert!(report.has_failures());
    }

    #[test]
    fn connection_states_are_reported_like_the_connections_screen() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = write_config(dir.path(), "");
        let status = |name: &str, source, transport, state, tools, total| ServerStatus {
            name: name.to_owned(),
            source,
            transport,
            state,
            tools,
            tools_total: total,
            signed_in: None,
        };
        let mcp = [
            status("files", ServerSource::Config, TransportKind::Stdio, ConnState::Connected, 3, 5),
            status(
                "broken",
                ServerSource::Config,
                TransportKind::Stdio,
                ConnState::Failed("cannot start `nope`".to_owned()),
                0,
                0,
            ),
            status(
                "notion",
                ServerSource::Config,
                TransportKind::Http,
                ConnState::NeedsLogin("sign-in needed".to_owned()),
                0,
                0,
            ),
            status("old", ServerSource::Config, TransportKind::Http, ConnState::Disabled, 0, 0),
            status(
                "windows-files",
                ServerSource::WindowsRegistry,
                TransportKind::Stdio,
                ConnState::Connected,
                9,
                9,
            ),
        ];
        let report = run(&Inputs {
            config_path: Some(&config),
            api_key: Some(KeySource::Environment),
            desktop: &FakeDesktop(Support::Ready),
            mcp: &mcp,
        });
        let text = report.to_string();
        assert!(
            text.contains("files (config, local): connected, 3 tools, 2 switched off or refused"),
            "{text}"
        );
        assert!(text.contains("broken (config, local): failed: cannot start `nope`"), "{text}");
        assert!(text.contains("notion (config, remote): sign-in needed"), "{text}");
        assert!(text.contains("old (config, remote): switched off"), "{text}");
        assert!(
            text.contains("windows-files (Windows registry, local): connected, 9 tools"),
            "{text}"
        );
        assert!(!report.has_failures(), "{text}");
    }
}
