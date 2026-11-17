//! Configuration loading and validation.
//!
//! The config file is optional. Without one, Kairos runs on the defaults
//! below. Secrets such as the API key never live in this file.

use std::{
    fs, io,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
};

use directories::BaseDirs;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Environment variable that overrides the config file location.
pub const CONFIG_ENV: &str = "KAIROS_CONFIG";

const CONFIG_FILE: &str = "config.toml";

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub llm: LlmConfig,
    pub budget: BudgetConfig,
    pub server: ServerConfig,
    pub paths: PathsConfig,
    pub policy: PolicyConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// Model ID sent to the Claude API.
    pub model: String,
    pub effort: Effort,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            model: "claude-opus-5-5".to_owned(),
            effort: Effort::High,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// Spending limits in US dollars. Work pauses when a limit is reached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetConfig {
    pub daily_usd: f64,
    pub per_task_usd: f64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            daily_usd: 20.0,
            per_task_usd: 5.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Address the API server listens on. Loopback by default.
    pub bind: SocketAddr,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from((Ipv4Addr::LOCALHOST, 7878)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PathsConfig {
    /// Where memories, skills, workspaces, and logs are kept.
    /// Defaults to the OS-standard location when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    /// Kinds of action that always wait for the user's approval.
    pub require_approval: Vec<ApprovalCategory>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        use ApprovalCategory::*;
        Self {
            require_approval: vec![Delete, Send, Payment, Publish, SystemSettings],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalCategory {
    Delete,
    Send,
    Payment,
    Publish,
    SystemSettings,
}

/// Where the active configuration came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    Defaults,
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadedConfig {
    pub config: Config,
    pub source: ConfigSource,
}

impl Config {
    /// Parses and validates a config from TOML text.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigTextError> {
        let config: Self = toml::from_str(text).map_err(ConfigTextError::Parse)?;
        config.validate().map_err(ConfigTextError::Invalid)?;
        Ok(config)
    }

    /// Checks values that the type system cannot express.
    pub fn validate(&self) -> Result<(), String> {
        if self.llm.model.trim().is_empty() {
            return Err("llm.model must not be empty".to_owned());
        }
        for (name, value) in [
            ("budget.daily_usd", self.budget.daily_usd),
            ("budget.per_task_usd", self.budget.per_task_usd),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(format!("{name} must be a positive number, got {value}"));
            }
        }
        if self.budget.per_task_usd > self.budget.daily_usd {
            return Err(format!(
                "budget.per_task_usd ({}) must not exceed budget.daily_usd ({})",
                self.budget.per_task_usd, self.budget.daily_usd
            ));
        }
        Ok(())
    }

    /// Resolved data directory layout.
    pub fn data_dirs(&self) -> DataDirs {
        DataDirs::new(self.paths.data_dir.clone().unwrap_or_else(default_data_dir))
    }
}

/// Failure to turn TOML text into a valid [`Config`].
#[derive(Debug)]
pub enum ConfigTextError {
    Parse(toml::de::Error),
    Invalid(String),
}

/// Directory layout under the data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub root: PathBuf,
    pub memories: PathBuf,
    pub skills: PathBuf,
    pub workspaces: PathBuf,
    pub logs: PathBuf,
}

impl DataDirs {
    pub fn new(root: PathBuf) -> Self {
        Self {
            memories: root.join("memories"),
            skills: root.join("skills"),
            workspaces: root.join("workspaces"),
            logs: root.join("logs"),
            root,
        }
    }

    /// Creates every directory that does not exist yet.
    pub fn ensure(&self) -> Result<()> {
        for path in [
            &self.root,
            &self.memories,
            &self.skills,
            &self.workspaces,
            &self.logs,
        ] {
            fs::create_dir_all(path).map_err(|source| Error::Directory {
                path: path.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

/// Config file path from [`CONFIG_ENV`], if set and non-empty.
pub fn path_from_env() -> Option<PathBuf> {
    std::env::var_os(CONFIG_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// OS-standard config file location.
///
/// Windows: `%LOCALAPPDATA%\Kairos\config.toml`. Elsewhere: the platform
/// config directory, e.g. `~/.config/kairos/config.toml`.
pub fn default_config_path() -> Option<PathBuf> {
    app_dirs().map(|(config_dir, _)| config_dir.join(CONFIG_FILE))
}

/// OS-standard data directory. Falls back to `./.kairos` when the home
/// directory cannot be determined.
pub fn default_data_dir() -> PathBuf {
    app_dirs().map_or_else(|| PathBuf::from(".kairos"), |(_, data_dir)| data_dir)
}

fn app_dirs() -> Option<(PathBuf, PathBuf)> {
    let base = BaseDirs::new()?;
    if cfg!(windows) {
        let root = base.data_local_dir().join("Kairos");
        Some((root.clone(), root))
    } else {
        Some((
            base.config_dir().join("kairos"),
            base.data_dir().join("kairos"),
        ))
    }
}

/// Loads the configuration.
///
/// With an explicit path the file must exist. Without one, the default
/// location is used and a missing file means built-in defaults.
pub fn load(explicit: Option<&Path>) -> Result<LoadedConfig> {
    if let Some(path) = explicit {
        let text = fs::read_to_string(path).map_err(|source| Error::ConfigRead {
            path: path.to_owned(),
            source,
        })?;
        return parse_file(path, &text);
    }

    let Some(path) = default_config_path() else {
        return Ok(defaults());
    };
    match fs::read_to_string(&path) {
        Ok(text) => parse_file(&path, &text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(defaults()),
        Err(source) => Err(Error::ConfigRead { path, source }),
    }
}

fn defaults() -> LoadedConfig {
    LoadedConfig {
        config: Config::default(),
        source: ConfigSource::Defaults,
    }
}

fn parse_file(path: &Path, text: &str) -> Result<LoadedConfig> {
    match Config::from_toml_str(text) {
        Ok(config) => Ok(LoadedConfig {
            config,
            source: ConfigSource::File(path.to_owned()),
        }),
        Err(ConfigTextError::Parse(source)) => Err(Error::ConfigParse {
            path: path.to_owned(),
            source: Box::new(source),
        }),
        Err(ConfigTextError::Invalid(message)) => Err(Error::ConfigInvalid(format!(
            "{}: {message}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, ConfigTextError> {
        Config::from_toml_str(text)
    }

    #[test]
    fn defaults_are_valid_and_match_the_plan() {
        let config = Config::default();
        assert_eq!(config.validate(), Ok(()));
        assert_eq!(config.llm.model, "claude-opus-5-5");
        assert_eq!(config.llm.effort, Effort::High);
        assert_eq!(config.budget.daily_usd, 20.0);
        assert_eq!(config.budget.per_task_usd, 5.0);
        assert_eq!(config.server.bind.to_string(), "127.0.0.1:7878");
        assert!(config.server.bind.ip().is_loopback());
        assert_eq!(config.policy.require_approval.len(), 5);
    }

    #[test]
    fn empty_file_equals_defaults() {
        assert_eq!(parse("").ok(), Some(Config::default()));
    }

    #[test]
    fn partial_override_keeps_other_defaults() {
        let config = parse(
            r#"
            [llm]
            effort = "xhigh"

            [budget]
            daily_usd = 50

            [policy]
            require_approval = ["payment", "system_settings"]
            "#,
        )
        .expect("valid config");

        assert_eq!(config.llm.effort, Effort::Xhigh);
        assert_eq!(config.llm.model, LlmConfig::default().model);
        assert_eq!(config.budget.daily_usd, 50.0);
        assert_eq!(config.budget.per_task_usd, 5.0);
        assert_eq!(
            config.policy.require_approval,
            [ApprovalCategory::Payment, ApprovalCategory::SystemSettings]
        );
        assert_eq!(config.server, ServerConfig::default());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(matches!(
            parse("[llm]\nmodle = \"x\""),
            Err(ConfigTextError::Parse(_))
        ));
        assert!(matches!(
            parse("[typo]\nvalue = 1"),
            Err(ConfigTextError::Parse(_))
        ));
    }

    #[test]
    fn invalid_values_are_rejected() {
        assert!(matches!(
            parse("[budget]\ndaily_usd = -1"),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(
            parse("[budget]\nper_task_usd = 0"),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(
            parse("[budget]\ndaily_usd = 1\nper_task_usd = 2"),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(
            parse("[llm]\nmodel = \" \""),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(
            parse("[llm]\neffort = \"extreme\""),
            Err(ConfigTextError::Parse(_))
        ));
        assert!(matches!(
            parse("[server]\nbind = \"not-an-address\""),
            Err(ConfigTextError::Parse(_))
        ));
        assert!(matches!(
            parse("[policy]\nrequire_approval = [\"everything\"]"),
            Err(ConfigTextError::Parse(_))
        ));
    }

    #[test]
    fn config_round_trips_through_toml() {
        let mut config = Config::default();
        config.paths.data_dir = Some(PathBuf::from("data"));
        let text = toml::to_string_pretty(&config).expect("serializable");
        assert_eq!(parse(&text).ok(), Some(config));

        let text = toml::to_string_pretty(&Config::default()).expect("serializable");
        assert_eq!(parse(&text).ok(), Some(Config::default()));
    }

    #[test]
    fn explicit_path_must_exist() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("missing.toml");
        assert!(matches!(
            load(Some(&missing)),
            Err(Error::ConfigRead { .. })
        ));
    }

    #[test]
    fn explicit_path_is_loaded_and_reported() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");
        fs::write(&path, "[server]\nbind = \"127.0.0.1:9000\"\n").expect("write config");

        let loaded = load(Some(&path)).expect("valid config");
        assert_eq!(loaded.source, ConfigSource::File(path));
        assert_eq!(loaded.config.server.bind.port(), 9000);
    }

    #[test]
    fn file_errors_name_the_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");

        fs::write(&path, "[budget]\ndaily_usd = -5\n").expect("write config");
        let message = load(Some(&path)).expect_err("invalid value").to_string();
        assert!(
            message.contains("config.toml") && message.contains("daily_usd"),
            "{message}"
        );

        fs::write(&path, "nonsense = true\n").expect("write config");
        let error = load(Some(&path)).expect_err("unknown key");
        assert!(error.to_string().contains("config.toml"), "{error}");
        let cause = std::error::Error::source(&error).expect("parse error as cause");
        assert!(cause.to_string().contains("nonsense"), "{cause}");
    }

    #[test]
    fn data_dirs_follow_config_and_can_be_created() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("data");
        let mut config = Config::default();
        config.paths.data_dir = Some(root.clone());

        let dirs = config.data_dirs();
        assert_eq!(dirs.root, root);
        dirs.ensure().expect("create dirs");
        for path in [&dirs.memories, &dirs.skills, &dirs.workspaces, &dirs.logs] {
            assert!(path.is_dir(), "{} should exist", path.display());
            assert!(path.starts_with(&root));
        }
        dirs.ensure().expect("idempotent");
    }
}
