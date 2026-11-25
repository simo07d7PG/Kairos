//! Configuration loading and validation.
//!
//! The config file is optional. Without one, Kairos runs on the defaults
//! below. Secrets such as the API key never live in this file.

use std::{
    fmt, fs, io,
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
    pub tools: ToolsConfig,
    pub policy: PolicyConfig,
    pub mcp: McpConfig,
    pub app: AppConfig,
    pub notifications: NotificationsConfig,
    pub proactive: ProactiveConfig,
    pub agents: AgentsConfig,
    pub voice: VoiceConfig,
    pub remote: RemoteConfig,
}

/// Helper agents: how many may work at once and what they may spend effort on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentsConfig {
    /// Helpers that run at the same time.
    pub max_parallel: u32,
    /// Helpers one run may start in total.
    pub max_per_task: u32,
    /// Most model turns one helper may take.
    pub max_turns: u32,
    /// Model for helpers; empty means the task's own model.
    pub model: String,
    /// Effort for helpers: `same` (as the task) or `low`, `medium`, `high`, `xhigh`, `max`.
    pub effort: String,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self {
            max_parallel: 3,
            max_per_task: 8,
            max_turns: 25,
            model: String::new(),
            effort: "same".to_owned(),
        }
    }
}

impl AgentsConfig {
    /// The helper effort, or `None` to follow the task.
    pub fn effort_override(&self) -> Option<Effort> {
        self.effort.parse().ok()
    }
}

/// Whether and how far Kairos acts on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProactiveMode {
    /// No periodic check.
    Off,
    /// Checks now and then; may add suggestions and send one question or note.
    Suggest,
    /// Like `suggest`, and may also start a task itself (within tight limits).
    Act,
}

impl ProactiveMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Suggest => "suggest",
            Self::Act => "act",
        }
    }
}

/// The heartbeat: a periodic, cheap look at what changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProactiveConfig {
    pub mode: ProactiveMode,
    /// Minutes between checks (15 or more).
    pub interval_minutes: u32,
    /// Most the heartbeat itself may spend per day, in US dollars.
    pub daily_usd: f64,
    /// Suggestions plus questions or notes it may add per day.
    pub max_per_day: u32,
    /// Per-task budget for tasks it starts itself (`act` mode).
    pub act_task_usd: f64,
    /// Tasks it may start per day (`act` mode).
    pub act_max_per_day: u32,
    /// Per-task budget for watcher checks.
    pub check_task_usd: f64,
}

impl Default for ProactiveConfig {
    fn default() -> Self {
        Self {
            mode: ProactiveMode::Off,
            interval_minutes: 60,
            daily_usd: 0.50,
            max_per_day: 3,
            act_task_usd: 1.0,
            act_max_per_day: 2,
            check_task_usd: 0.50,
        }
    }
}

/// Languages voice input can be asked to listen in. `auto` follows the UI and the system.
pub const VOICE_LANGUAGES: &[&str] = &["auto", "ko-KR", "en-US"];

/// Voice input: speaking a task instead of typing it. Kairos itself handles no audio;
/// Windows voice typing (app) or the browser's speech recognition (browser) does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VoiceConfig {
    /// Show the microphone button in the input boxes.
    pub enabled: bool,
    /// `auto`, `ko-KR` or `en-US`. Windows voice typing uses the keyboard language of the
    /// system, so this applies to the browser route only.
    pub language: String,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self { enabled: true, language: "auto".to_owned() }
    }
}

/// How the remote listener protects the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteTls {
    /// A certificate Kairos makes for itself; the phone shows a warning once.
    #[default]
    SelfSigned,
    /// A certificate and key the user supplies (`cert_file`, `key_file`).
    Files,
    /// Plain HTTP. Only for use behind a VPN or tunnel that already encrypts the traffic.
    Off,
}

impl RemoteTls {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfSigned => "self_signed",
            Self::Files => "files",
            Self::Off => "off",
        }
    }
}

/// Access from a phone or another computer. Off by default: nothing then listens beyond loopback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteConfig {
    /// Listen for paired devices.
    pub enabled: bool,
    /// Address and port of the remote listener, separate from `server.bind`. All interfaces by
    /// default; use one interface's address (a VPN's, for example) to limit it.
    pub bind: SocketAddr,
    pub tls: RemoteTls,
    /// PEM certificate (chain) for `tls = "files"`.
    pub cert_file: String,
    /// PEM private key for `tls = "files"`.
    pub key_file: String,
    /// Host names besides IP addresses, `localhost` and this computer's name that the listener
    /// answers to (a VPN or tunnel name).
    pub hosts: Vec<String>,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 7879)),
            tls: RemoteTls::SelfSigned,
            cert_file: String::new(),
            key_file: String::new(),
            hosts: Vec::new(),
        }
    }
}

/// Whether `host` is a plausible DNS name for `remote.hosts`.
pub fn valid_host_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['.', '-'])
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
}

/// How the desktop app behaves around its window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    /// Closing the window hides it to the tray and tasks keep running.
    /// When off, closing the window quits.
    pub close_to_tray: bool,
    /// Start with Windows, hidden in the tray.
    pub autostart: bool,
    /// Global shortcut that opens the quick-entry window; empty turns it off.
    pub quick_shortcut: String,
    /// HTTPS address of a small JSON file that names the newest version. Empty (the default)
    /// means Kairos never looks for a new version and makes no request for it.
    pub update_url: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            autostart: false,
            quick_shortcut: "Ctrl+Alt+Space".to_owned(),
            update_url: String::new(),
        }
    }
}

/// Longest address accepted for `app.update_url` and for a download link in a manifest.
pub const MAX_URL_LEN: usize = 2048;

/// Whether `text` is a plain `https://host/...` address: no spaces or control characters, no
/// user name or password, a host, and a sane length. Anything else is refused.
pub fn check_https_url(text: &str) -> Result<(), &'static str> {
    let Some(rest) = text.strip_prefix("https://") else {
        return Err("https:// 로 시작하는 주소만 쓸 수 있습니다.");
    };
    if text.len() > MAX_URL_LEN {
        return Err("주소가 너무 깁니다.");
    }
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("주소에 공백이나 제어 문자를 쓸 수 없습니다.");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('.') || authority.starts_with(':') {
        return Err("주소에 호스트 이름이 없습니다.");
    }
    if authority.contains('@') {
        return Err("주소에 사용자 이름이나 비밀번호를 넣을 수 없습니다.");
    }
    Ok(())
}

/// When Kairos tells the user something with a toast (or a browser
/// notification).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationsConfig {
    /// Master switch.
    pub enabled: bool,
    /// An approval or a question is waiting.
    pub approvals: bool,
    /// A task finished.
    pub finished: bool,
    /// A task failed or stopped before finishing.
    pub failed: bool,
    /// Claude sent a note with the `notify` tool.
    pub notices: bool,
    /// The heartbeat has a suggestion, question or note.
    pub proactive: bool,
    /// `HH:MM-HH:MM` (may cross midnight); empty means no quiet hours.
    pub quiet_hours: String,
    /// Approvals and questions still notify during quiet hours.
    pub quiet_allow_asks: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            approvals: true,
            finished: true,
            failed: true,
            notices: true,
            proactive: true,
            quiet_hours: String::new(),
            quiet_allow_asks: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// Model ID sent to the Claude API.
    pub model: String,
    pub effort: Effort,
    /// API endpoint, without the `/v1/messages` path.
    pub base_url: String,
    /// Output limit per response, thinking included.
    pub max_tokens: u32,
    /// Most model turns one task may take.
    pub max_turns: u32,
    /// Retry a request on another model when safety classifiers decline it.
    pub refusal_fallback: bool,
    /// Summarize older turns once the input reaches this many tokens
    /// (at least 50000); 0 turns compaction off.
    pub compact_at_tokens: u32,
    /// Cheap model for small side requests such as conversation titles.
    pub small_model: String,
    /// Name new conversations with one small request to `small_model`. Off by default: the
    /// first line of the request is a good enough title, and a small request costs money.
    pub auto_title: bool,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            model: "claude-opus-5-5".to_owned(),
            effort: Effort::High,
            base_url: "https://api.anthropic.com".to_owned(),
            max_tokens: 64_000,
            max_turns: 60,
            refusal_fallback: true,
            compact_at_tokens: 150_000,
            small_model: "claude-haiku-5-5".to_owned(),
            auto_title: false,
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

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl std::str::FromStr for Effort {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            other => Err(format!("unknown effort {other:?}; use low, medium, high, xhigh or max")),
        }
    }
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
        Self { daily_usd: 20.0, per_task_usd: 5.0 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Address the API server listens on. Loopback by default.
    pub bind: SocketAddr,
    /// Most tasks that may run at the same time.
    pub max_running_tasks: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { bind: SocketAddr::from((Ipv4Addr::LOCALHOST, 7878)), max_running_tasks: 3 }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PathsConfig {
    /// Where memories, skills, workspaces, and logs are kept.
    /// Defaults to the OS-standard location when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
    /// Working directory for tasks started without one (e.g. from the web
    /// UI). Defaults to `Documents/Kairos`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_workdir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolsConfig {
    /// Default time limit for one shell command.
    pub shell_timeout_secs: u64,
    /// Offer web search and web fetch (run on Anthropic's servers).
    pub web: bool,
    /// Let Kairos see and control the screen (Windows only).
    pub desktop: bool,
    /// Keep notes (preferences, working procedures) across tasks.
    pub memory: bool,
    /// Save working procedures as skills and reuse them in later tasks.
    pub skills: bool,
    /// Time limit for one MCP tool call.
    pub mcp_timeout_secs: u64,
    /// With more connected tools than this, Claude searches for the ones it
    /// needs instead of receiving every definition. 0 always lists them all.
    pub mcp_search_after: usize,
    /// A `bash` tool through WSL, where the Windows Subsystem for Linux is installed.
    pub wsl: WslMode,
    /// Most images (screenshots and the like) a task keeps in its history.
    /// Past this, the oldest are replaced by a short note until half remain.
    pub max_images: usize,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            shell_timeout_secs: 120,
            web: true,
            desktop: true,
            memory: true,
            skills: true,
            mcp_timeout_secs: 300,
            mcp_search_after: 40,
            wsl: WslMode::Auto,
            max_images: 20,
        }
    }
}

/// Whether the WSL `bash` tool is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WslMode {
    /// Offer it when WSL is installed.
    Auto,
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    /// Kinds of action that always wait for the user's approval.
    pub require_approval: Vec<ApprovalCategory>,
    /// When shell commands need approval.
    pub shell: ShellApproval,
    /// When screen control needs approval.
    pub desktop: DesktopApproval,
    /// Window titles (or parts of them) where every mouse or keyboard
    /// action needs approval, e.g. password managers and banking.
    pub sensitive_windows: Vec<String>,
    /// When writes to the memory directory need approval.
    pub memory: MemoryApproval,
    /// How closely shell commands are read for risky actions.
    pub classifier: ClassifierMode,
    /// Commands that touch Kairos's own state (data folder, config file,
    /// access token, local API) always need approval.
    pub protect_state: bool,
    /// Compare the files that grant power (rules, schedules, watchers,
    /// config, skills, memory) after commands that run code.
    pub tamper_check: bool,
    /// Run shell commands in process isolation where this PC supports it.
    pub isolation: IsolationMode,
    /// What isolated commands may reach on the network.
    pub isolation_network: IsolationNetwork,
    /// Hosts allowed when `isolation_network` is `listed`.
    pub isolation_hosts: Vec<String>,
}

/// How closely shell commands are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClassifierMode {
    /// Also reads inline code, encoded commands and scripts the task wrote.
    Extended,
    /// Only well-known programs and phrases.
    Basic,
}

/// Whether shell commands run in process isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IsolationMode {
    /// Use it when this PC supports it.
    Auto,
    Off,
}

/// Network access for isolated commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IsolationNetwork {
    Allow,
    /// Only the hosts in `isolation_hosts`.
    Listed,
    Deny,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        use ApprovalCategory::*;
        Self {
            require_approval: vec![Delete, Send, Payment, Publish, SystemSettings],
            shell: ShellApproval::Auto,
            desktop: DesktopApproval::AskOnce,
            sensitive_windows: [
                "1Password",
                "Bitwarden",
                "KeePass",
                "LastPass",
                "Dashlane",
                "Keeper",
                "Credential Manager",
                "자격 증명 관리자",
                "Windows Security",
                "Windows 보안",
                "Banking",
                "뱅킹",
                "PayPal",
                "결제",
                "Checkout",
            ]
            .map(str::to_owned)
            .to_vec(),
            memory: MemoryApproval::Guarded,
            classifier: ClassifierMode::Extended,
            protect_state: true,
            tamper_check: true,
            isolation: IsolationMode::Auto,
            isolation_network: IsolationNetwork::Allow,
            isolation_hosts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryApproval {
    /// Ask once the task has read web pages, connected-tool results or the
    /// screen, since those may carry planted instructions.
    Guarded,
    /// Ask before every write.
    Ask,
    /// Never ask.
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopApproval {
    /// Ask once per task before the first screen action.
    AskOnce,
    /// Ask before every action that clicks or types.
    Ask,
    /// Never ask (sensitive windows still ask).
    Auto,
}

/// MCP servers Kairos connects to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// Also use servers registered in the Windows on-device agent registry.
    pub windows_registry: bool,
    /// Approval for registry servers.
    pub windows_registry_approval: McpApproval,
    pub servers: Vec<McpServerConfig>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            windows_registry: true,
            windows_registry_approval: McpApproval::ReadOnly,
            servers: Vec::new(),
        }
    }
}

/// One connected service. Non-secret settings only: secret values live in
/// the credential store, and only their names are listed here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// Short name, shown in tool names (`mcp__<name>__<tool>`).
    pub name: String,
    /// The program of a local server. Empty for a remote one.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// The address of a remote (streamable HTTP) server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Fixed request headers of a remote server (not secret).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Names of environment variables whose values are in the credential store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env: Vec<String>,
    /// Names of headers whose values are in the credential store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_headers: Vec<String>,
    /// A remote server that needs the user to sign in (OAuth).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub oauth: bool,
    /// Off keeps the entry but does not connect.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Tools the user switched off (their names on the server).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
    #[serde(default = "McpApproval::default_for_servers")]
    pub approval: McpApproval,
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

impl McpServerConfig {
    /// A local server started with `command`.
    pub fn local(name: &str, command: &str) -> Self {
        Self {
            name: name.to_owned(),
            command: command.to_owned(),
            args: Vec::new(),
            env: Default::default(),
            url: None,
            headers: Default::default(),
            secret_env: Vec::new(),
            secret_headers: Vec::new(),
            oauth: false,
            enabled: true,
            disabled_tools: Vec::new(),
            approval: McpApproval::ReadOnly,
        }
    }

    /// A remote server at `url`.
    pub fn remote(name: &str, url: &str) -> Self {
        Self { url: Some(url.to_owned()), ..Self::local(name, "") }
    }

    pub fn is_remote(&self) -> bool {
        self.url.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpApproval {
    /// Run tools the server marks read-only; ask for the rest.
    ReadOnly,
    /// Ask before every call.
    Ask,
    /// Never ask.
    Auto,
}

impl McpApproval {
    fn default_for_servers() -> Self {
        Self::ReadOnly
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellApproval {
    /// Ask only for commands that look like an action in `require_approval`.
    Auto,
    /// Ask before every command.
    Ask,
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

impl fmt::Display for ApprovalCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Delete => "delete",
            Self::Send => "send",
            Self::Payment => "payment",
            Self::Publish => "publish",
            Self::SystemSettings => "system settings",
        })
    }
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

impl LoadedConfig {
    /// The file settings are saved to: the one loaded, or the standard
    /// location (created on the first save) when running on defaults.
    pub fn file_path(&self) -> Option<PathBuf> {
        match &self.source {
            ConfigSource::File(path) => Some(path.clone()),
            ConfigSource::Defaults => default_config_path(),
        }
    }
}

/// One problem with a setting's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    /// Dotted setting name, e.g. `budget.daily_usd`.
    pub key: &'static str,
    pub message: String,
}

impl Config {
    /// Parses and validates a config from TOML text.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigTextError> {
        let config: Self = toml::from_str(text).map_err(ConfigTextError::Parse)?;
        config.validate().map_err(ConfigTextError::Invalid)?;
        Ok(config)
    }

    /// The problems in config text that parses but has invalid values.
    pub fn issues_in_toml_str(text: &str) -> Vec<ConfigIssue> {
        toml::from_str::<Self>(text).map(|config| config.issues()).unwrap_or_default()
    }

    /// Checks values that the type system cannot express.
    pub fn validate(&self) -> Result<(), String> {
        match self.issues().into_iter().next() {
            Some(issue) => Err(issue.message),
            None => Ok(()),
        }
    }

    /// Every problem [`Config::validate`] would find, each with the setting it is about.
    pub fn issues(&self) -> Vec<ConfigIssue> {
        let mut issues = Vec::new();
        let mut add =
            |key: &'static str, message: String| issues.push(ConfigIssue { key, message });
        if self.llm.model.trim().is_empty() {
            add("llm.model", "llm.model must not be empty".to_owned());
        }
        let base_url = self.llm.base_url.trim();
        if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            add(
                "llm.base_url",
                format!("llm.base_url must start with https:// or http://, got {base_url:?}"),
            );
        }
        if !(1..=128_000).contains(&self.llm.max_tokens) {
            add(
                "llm.max_tokens",
                format!("llm.max_tokens must be between 1 and 128000, got {}", self.llm.max_tokens),
            );
        }
        if self.server.max_running_tasks == 0 {
            add(
                "server.max_running_tasks",
                "server.max_running_tasks must be at least 1".to_owned(),
            );
        }
        if self.llm.max_turns == 0 {
            add("llm.max_turns", "llm.max_turns must be at least 1".to_owned());
        }
        if !(1..=16).contains(&self.agents.max_parallel) {
            add(
                "agents.max_parallel",
                format!(
                    "agents.max_parallel must be between 1 and 16, got {}",
                    self.agents.max_parallel
                ),
            );
        }
        if !(1..=64).contains(&self.agents.max_per_task) {
            add(
                "agents.max_per_task",
                format!(
                    "agents.max_per_task must be between 1 and 64, got {}",
                    self.agents.max_per_task
                ),
            );
        }
        if !(1..=1000).contains(&self.agents.max_turns) {
            add(
                "agents.max_turns",
                format!(
                    "agents.max_turns must be between 1 and 1000, got {}",
                    self.agents.max_turns
                ),
            );
        }
        if self.agents.effort != "same" && self.agents.effort.parse::<Effort>().is_err() {
            add(
                "agents.effort",
                format!(
                    "agents.effort must be same, low, medium, high, xhigh or max, got {:?}",
                    self.agents.effort
                ),
            );
        }
        if self.llm.compact_at_tokens != 0 && self.llm.compact_at_tokens < 50_000 {
            add(
                "llm.compact_at_tokens",
                format!(
                    "llm.compact_at_tokens must be 0 (off) or at least 50000, got {}",
                    self.llm.compact_at_tokens
                ),
            );
        }
        if !(1..=3600).contains(&self.tools.mcp_timeout_secs) {
            add(
                "tools.mcp_timeout_secs",
                format!(
                    "tools.mcp_timeout_secs must be between 1 and 3600, got {}",
                    self.tools.mcp_timeout_secs
                ),
            );
        }
        let mut names = std::collections::HashSet::new();
        for server in &self.mcp.servers {
            let valid = (1..=32).contains(&server.name.len())
                && server.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !valid {
                add(
                    "mcp.servers",
                    format!(
                        "mcp.servers name {:?} must be 1-32 letters, digits, '-' or '_'",
                        server.name
                    ),
                );
            } else if !names.insert(server.name.to_ascii_lowercase()) {
                add("mcp.servers", format!("mcp.servers name {:?} is used twice", server.name));
            }
            match &server.url {
                None if server.command.trim().is_empty() => {
                    add(
                        "mcp.servers",
                        format!("mcp.servers {:?} needs a command or a url", server.name),
                    );
                }
                Some(_) if !server.command.trim().is_empty() => add(
                    "mcp.servers",
                    format!("mcp.servers {:?} has both a command and a url", server.name),
                ),
                Some(url) if !(url.starts_with("https://") || url.starts_with("http://")) => add(
                    "mcp.servers",
                    format!(
                        "mcp.servers {:?} url must start with https:// or http://",
                        server.name
                    ),
                ),
                _ => {}
            }
            if server.oauth && server.url.is_none() {
                add(
                    "mcp.servers",
                    format!("mcp.servers {:?} uses oauth without a url", server.name),
                );
            }
            let secret_overlap = server.secret_env.iter().any(|name| server.env.contains_key(name))
                || server
                    .secret_headers
                    .iter()
                    .any(|name| server.headers.keys().any(|have| have.eq_ignore_ascii_case(name)));
            if secret_overlap {
                add(
                    "mcp.servers",
                    format!(
                        "mcp.servers {:?} lists a setting as both secret and plain",
                        server.name
                    ),
                );
            }
        }
        if self.tools.max_images < 2 {
            add(
                "tools.max_images",
                format!("tools.max_images must be at least 2, got {}", self.tools.max_images),
            );
        }
        if !(1..=3600).contains(&self.tools.shell_timeout_secs) {
            add(
                "tools.shell_timeout_secs",
                format!(
                    "tools.shell_timeout_secs must be between 1 and 3600, got {}",
                    self.tools.shell_timeout_secs
                ),
            );
        }
        let host_ok = |host: &str| {
            !host.is_empty()
                && host.len() <= 253
                && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
        };
        if !self.policy.isolation_hosts.iter().all(|host| host_ok(host)) {
            add(
                "policy.isolation_hosts",
                "policy.isolation_hosts must be host names (letters, digits, '-' and '.')"
                    .to_owned(),
            );
        }
        if !VOICE_LANGUAGES.contains(&self.voice.language.as_str()) {
            add("voice.language", "voice.language must be auto, ko-KR or en-US".to_owned());
        }
        if self.remote.enabled
            && self.remote.bind.port() == self.server.bind.port()
            && (self.remote.bind.ip().is_unspecified()
                || self.server.bind.ip().is_unspecified()
                || self.remote.bind.ip() == self.server.bind.ip())
        {
            add("remote.bind", "remote.bind must use a different port than server.bind".to_owned());
        }
        if self.remote.tls == RemoteTls::Files
            && (self.remote.cert_file.trim().is_empty() || self.remote.key_file.trim().is_empty())
        {
            add(
                "remote.cert_file",
                "remote.cert_file and remote.key_file are needed for tls = \"files\"".to_owned(),
            );
        }
        if !self.remote.hosts.iter().all(|host| valid_host_name(host)) {
            add(
                "remote.hosts",
                "remote.hosts must be host names (letters, digits, '-' and '.')".to_owned(),
            );
        }
        if let Err(message) = crate::notify::parse_shortcut(&self.app.quick_shortcut) {
            add("app.quick_shortcut", format!("app.quick_shortcut: {message}"));
        }
        if !self.app.update_url.is_empty()
            && let Err(message) = check_https_url(&self.app.update_url)
        {
            add("app.update_url", format!("app.update_url: {message}"));
        }
        if let Err(message) = crate::notify::QuietHours::parse(&self.notifications.quiet_hours) {
            add("notifications.quiet_hours", format!("notifications.quiet_hours: {message}"));
        }
        if !(15..=1440).contains(&self.proactive.interval_minutes) {
            add(
                "proactive.interval_minutes",
                format!(
                    "proactive.interval_minutes must be between 15 and 1440, got {}",
                    self.proactive.interval_minutes
                ),
            );
        }
        if !(1..=20).contains(&self.proactive.max_per_day) {
            add(
                "proactive.max_per_day",
                "proactive.max_per_day must be between 1 and 20".to_owned(),
            );
        }
        if !(1..=20).contains(&self.proactive.act_max_per_day) {
            add(
                "proactive.act_max_per_day",
                "proactive.act_max_per_day must be between 1 and 20".to_owned(),
            );
        }
        for (name, value) in [
            ("proactive.daily_usd", self.proactive.daily_usd),
            ("proactive.act_task_usd", self.proactive.act_task_usd),
            ("proactive.check_task_usd", self.proactive.check_task_usd),
            ("budget.daily_usd", self.budget.daily_usd),
            ("budget.per_task_usd", self.budget.per_task_usd),
        ] {
            if !value.is_finite() || value <= 0.0 {
                add(name, format!("{name} must be a positive number, got {value}"));
            }
        }
        if self.budget.per_task_usd > self.budget.daily_usd {
            add(
                "budget.per_task_usd",
                format!(
                    "budget.per_task_usd ({}) must not exceed budget.daily_usd ({})",
                    self.budget.per_task_usd, self.budget.daily_usd
                ),
            );
        }
        issues
    }

    /// Working directory for tasks that do not name one.
    pub fn default_workdir(&self) -> PathBuf {
        if let Some(dir) = &self.paths.default_workdir {
            return dir.clone();
        }
        directories::UserDirs::new()
            .and_then(|dirs| dirs.document_dir().map(|docs| docs.join("Kairos")))
            .unwrap_or_else(|| self.data_dirs().root.join("files"))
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
    pub usage: PathBuf,
}

impl DataDirs {
    pub fn new(root: PathBuf) -> Self {
        Self {
            memories: root.join("memories"),
            skills: root.join("skills"),
            workspaces: root.join("workspaces"),
            logs: root.join("logs"),
            usage: root.join("usage"),
            root,
        }
    }

    /// Creates every directory that does not exist yet.
    pub fn ensure(&self) -> Result<()> {
        for path in
            [&self.root, &self.memories, &self.skills, &self.workspaces, &self.logs, &self.usage]
        {
            fs::create_dir_all(path)
                .map_err(|source| Error::Directory { path: path.clone(), source })?;
        }
        Ok(())
    }
}

/// Config file path from [`CONFIG_ENV`], if set and non-empty.
pub fn path_from_env() -> Option<PathBuf> {
    std::env::var_os(CONFIG_ENV).filter(|value| !value.is_empty()).map(PathBuf::from)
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
        Some((base.config_dir().join("kairos"), base.data_dir().join("kairos")))
    }
}

/// Loads the configuration.
///
/// With an explicit path the file must exist. Without one, the default
/// location is used and a missing file means built-in defaults.
pub fn load(explicit: Option<&Path>) -> Result<LoadedConfig> {
    if let Some(path) = explicit {
        let text = fs::read_to_string(path)
            .map_err(|source| Error::ConfigRead { path: path.to_owned(), source })?;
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
    LoadedConfig { config: Config::default(), source: ConfigSource::Defaults }
}

fn parse_file(path: &Path, text: &str) -> Result<LoadedConfig> {
    match Config::from_toml_str(text) {
        Ok(config) => Ok(LoadedConfig { config, source: ConfigSource::File(path.to_owned()) }),
        Err(ConfigTextError::Parse(source)) => {
            Err(Error::ConfigParse { path: path.to_owned(), source: Box::new(source) })
        }
        Err(ConfigTextError::Invalid(message)) => {
            Err(Error::ConfigInvalid(format!("{}: {message}", path.display())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, ConfigTextError> {
        Config::from_toml_str(text)
    }

    #[test]
    fn remote_access_is_off_by_default_and_old_configs_still_load() {
        let config = Config::default();
        assert!(!config.remote.enabled);
        assert_eq!(config.remote.tls, RemoteTls::SelfSigned);
        assert_ne!(config.remote.bind.port(), config.server.bind.port());
        assert_eq!(config.validate(), Ok(()));
        // A file from before the section existed.
        let old = parse("[server]\nbind = \"127.0.0.1:9000\"").expect("parses");
        assert!(!old.remote.enabled);
        let on = parse(
            "[remote]\nenabled = true\nbind = \"192.168.0.5:8443\"\ntls = \"off\"\nhosts = [\"pc.tailnet.example\"]",
        )
        .expect("parses");
        assert!(on.remote.enabled);
        assert_eq!(on.remote.tls, RemoteTls::Off);
        assert_eq!(on.remote.hosts, ["pc.tailnet.example"]);
    }

    #[test]
    fn remote_settings_are_checked() {
        let same = Config::issues_in_toml_str("[remote]\nenabled = true\nbind = \"0.0.0.0:7878\"");
        assert_eq!(same.len(), 1);
        assert_eq!(same[0].key, "remote.bind");
        let files = Config::issues_in_toml_str("[remote]\ntls = \"files\"");
        assert_eq!(files[0].key, "remote.cert_file");
        assert!(
            parse("[remote]\ntls = \"files\"\ncert_file = \"a.pem\"\nkey_file = \"b.pem\"").is_ok()
        );
        let host = Config::issues_in_toml_str("[remote]\nhosts = [\"bad host\"]");
        assert_eq!(host[0].key, "remote.hosts");
        assert!(parse("[remote]\ntls = \"plain\"").is_err());
    }

    #[test]
    fn voice_input_is_on_by_default_and_checks_its_language() {
        let config = Config::default();
        assert!(config.voice.enabled);
        assert_eq!(config.voice.language, "auto");
        assert!(parse("[voice]\nenabled = false\nlanguage = \"ko-KR\"").is_ok());
        let issues = Config::issues_in_toml_str("[voice]\nlanguage = \"fr-FR\"");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].key, "voice.language");
        assert!(parse("[voice]\nlanguage = \"fr-FR\"").is_err());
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
        assert_eq!(config.policy.shell, ShellApproval::Auto);
        assert_eq!(config.llm.max_tokens, 64_000);
        assert!(config.llm.refusal_fallback);
        assert_eq!(config.llm.small_model, "claude-haiku-5-5");
        // The side requests to the small model are opt-in.
        assert!(!config.llm.auto_title);
        assert!(parse("[llm]\nauto_title = true").expect("parses").llm.auto_title);
        assert_eq!(config.proactive.mode, ProactiveMode::Off);
        assert_eq!(config.tools.shell_timeout_secs, 120);
        assert_eq!(config.tools.max_images, 20);
        assert_eq!(config.policy.memory, MemoryApproval::Guarded);
        assert!(config.tools.skills && config.tools.memory);
        assert!(!parse("[tools]\nskills = false").expect("parses").tools.skills);
    }

    #[test]
    fn safety_settings_default_on_and_old_files_still_load() {
        let config = Config::default();
        assert_eq!(config.policy.classifier, ClassifierMode::Extended);
        assert!(config.policy.protect_state && config.policy.tamper_check);
        assert_eq!(config.policy.isolation, IsolationMode::Auto);
        assert_eq!(config.policy.isolation_network, IsolationNetwork::Allow);
        assert!(config.policy.isolation_hosts.is_empty());
        // A file from before these settings existed.
        let old = parse("[policy]\nshell = \"ask\"\nrequire_approval = [\"delete\"]\n")
            .expect("old file");
        assert_eq!(old.policy.shell, ShellApproval::Ask);
        assert_eq!(old.policy.classifier, ClassifierMode::Extended);
        assert!(old.policy.protect_state);
        let custom = parse(
            "[policy]\nclassifier = \"basic\"\nprotect_state = false\ntamper_check = false\nisolation = \"off\"\nisolation_network = \"listed\"\nisolation_hosts = [\"github.com\"]\n",
        )
        .expect("new settings");
        assert_eq!(custom.policy.classifier, ClassifierMode::Basic);
        assert!(!custom.policy.protect_state && !custom.policy.tamper_check);
        assert_eq!(custom.policy.isolation, IsolationMode::Off);
        assert_eq!(custom.policy.isolation_network, IsolationNetwork::Listed);
        assert_eq!(custom.policy.isolation_hosts, ["github.com"]);
        assert!(parse("[policy]\nisolation_hosts = [\"bad host!\"]").is_err());
        assert!(parse("[policy]\nisolation = \"maybe\"").is_err());
    }

    #[test]
    fn default_workdir_can_be_configured() {
        let config = parse("[paths]\ndefault_workdir = \"tasks\"").expect("valid");
        assert_eq!(config.default_workdir(), PathBuf::from("tasks"));
        assert!(
            Config::default().default_workdir().ends_with("Kairos")
                || Config::default().default_workdir().ends_with("files")
        );
    }

    #[test]
    fn mcp_servers_parse_with_defaults() {
        let config = parse(
            r#"
            [mcp]
            windows_registry = false

            [[mcp.servers]]
            name = "windows-mcp"
            command = "uvx"
            args = ["windows-mcp"]

            [[mcp.servers]]
            name = "notes"
            command = "notes-server"
            env = { NOTES_DIR = "D:/notes" }
            approval = "auto"
            "#,
        )
        .expect("valid");
        assert!(!config.mcp.windows_registry);
        assert_eq!(config.mcp.servers.len(), 2);
        assert_eq!(config.mcp.servers[0].approval, McpApproval::ReadOnly);
        assert_eq!(config.mcp.servers[0].args, ["windows-mcp"]);
        assert_eq!(config.mcp.servers[1].approval, McpApproval::Auto);
        assert_eq!(config.mcp.servers[1].env["NOTES_DIR"], "D:/notes");
        assert_eq!(config.policy.desktop, DesktopApproval::AskOnce);
        assert!(config.policy.sensitive_windows.iter().any(|w| w == "Bitwarden"));
        assert!(config.tools.web && config.tools.desktop);
    }

    #[test]
    fn effort_parses_from_text() {
        assert_eq!("xhigh".parse::<Effort>(), Ok(Effort::Xhigh));
        assert!("extreme".parse::<Effort>().is_err());
        for effort in [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max] {
            assert_eq!(effort.as_str().parse::<Effort>(), Ok(effort));
        }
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
    fn app_and_notification_defaults() {
        let config = Config::default();
        assert!(config.app.close_to_tray);
        assert!(!config.app.autostart);
        assert_eq!(config.app.quick_shortcut, "Ctrl+Alt+Space");
        let notes = &config.notifications;
        assert!(
            notes.enabled && notes.approvals && notes.finished && notes.failed && notes.notices
        );
        assert_eq!(notes.quiet_hours, "");
        assert!(notes.quiet_allow_asks);
    }

    #[test]
    fn update_url_is_empty_by_default_and_must_be_https() {
        assert_eq!(Config::default().app.update_url, "");
        let ok = parse("[app]\nupdate_url = \"https://example.com/kairos/latest.json\"")
            .expect("https is fine");
        assert_eq!(ok.app.update_url, "https://example.com/kairos/latest.json");
        assert!(parse("[app]\nupdate_url = \"\"").is_ok());
        for bad in [
            "http://example.com/latest.json",
            "ftp://example.com/latest.json",
            "https://",
            "https:///latest.json",
            "https://user:pw@example.com/latest.json",
            "https://example.com/a b.json",
            "example.com/latest.json",
        ] {
            let text = format!("[app]\nupdate_url = \"{bad}\"");
            assert!(matches!(parse(&text), Err(ConfigTextError::Invalid(_))), "{bad}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        assert!(check_https_url(&long).is_err());
    }

    #[test]
    fn files_from_before_the_app_settings_still_load() {
        let old = "[llm]\nmodel = \"claude-opus-5-5\"\n[budget]\ndaily_usd = 10.0\n[tools]\ndesktop = false\n";
        let config = parse(old).expect("old file loads");
        assert_eq!(config.app, AppConfig::default());
        assert_eq!(config.notifications, NotificationsConfig::default());
    }

    #[test]
    fn app_and_notification_values_are_checked() {
        let config = parse(
            "[app]\nclose_to_tray = false\nautostart = true\nquick_shortcut = \"alt+shift+k\"\n[notifications]\nquiet_hours = \"22:00-08:00\"\nquiet_allow_asks = false",
        )
        .expect("valid");
        assert!(!config.app.close_to_tray && config.app.autostart);
        assert!(!config.notifications.quiet_allow_asks);
        // An empty shortcut turns it off and is allowed.
        assert!(parse("[app]\nquick_shortcut = \"\"").is_ok());
        for bad in [
            "[app]\nquick_shortcut = \"Space\"",
            "[app]\nquick_shortcut = \"Ctrl+Alt+Esc\"",
            "[notifications]\nquiet_hours = \"late\"",
            "[notifications]\nquiet_hours = \"08:00-08:00\"",
        ] {
            assert!(matches!(parse(bad), Err(ConfigTextError::Invalid(_))), "{bad}");
        }
        let issues = Config::issues_in_toml_str("[app]\nquick_shortcut = \"Space\"");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].key, "app.quick_shortcut");
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(matches!(parse("[llm]\nmodle = \"x\""), Err(ConfigTextError::Parse(_))));
        assert!(matches!(parse("[typo]\nvalue = 1"), Err(ConfigTextError::Parse(_))));
    }

    #[test]
    fn invalid_values_are_rejected() {
        assert!(matches!(parse("[budget]\ndaily_usd = -1"), Err(ConfigTextError::Invalid(_))));
        assert!(matches!(parse("[budget]\nper_task_usd = 0"), Err(ConfigTextError::Invalid(_))));
        assert!(matches!(
            parse("[budget]\ndaily_usd = 1\nper_task_usd = 2"),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(parse("[llm]\nmodel = \" \""), Err(ConfigTextError::Invalid(_))));
        assert!(matches!(parse("[llm]\nmax_tokens = 0"), Err(ConfigTextError::Invalid(_))));
        assert!(matches!(parse("[llm]\nmax_turns = 0"), Err(ConfigTextError::Invalid(_))));
        assert!(matches!(
            parse("[server]\nmax_running_tasks = 0"),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(
            parse("[llm]\ncompact_at_tokens = 1000"),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(parse("[llm]\ncompact_at_tokens = 0").is_ok());
        assert!(matches!(parse("[llm]\nbase_url = \"ftp://x\""), Err(ConfigTextError::Invalid(_))));
        assert!(matches!(
            parse("[tools]\nshell_timeout_secs = 0"),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(parse("[policy]\nshell = \"never\""), Err(ConfigTextError::Parse(_))));
        assert!(matches!(parse("[tools]\nmax_images = 1"), Err(ConfigTextError::Invalid(_))));
        assert!(matches!(parse("[policy]\nmemory = \"never\""), Err(ConfigTextError::Parse(_))));
        assert_eq!(
            parse("[policy]\nmemory = \"ask\"").map(|c| c.policy.memory).ok(),
            Some(MemoryApproval::Ask)
        );
        assert!(matches!(
            parse("[policy]\ndesktop = \"sometimes\""),
            Err(ConfigTextError::Parse(_))
        ));
        assert!(matches!(
            parse("[[mcp.servers]]\nname = \"bad name\"\ncommand = \"x\""),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(
            parse(
                "[[mcp.servers]]\nname = \"a\"\ncommand = \"x\"\n[[mcp.servers]]\nname = \"A\"\ncommand = \"y\""
            ),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(
            parse("[[mcp.servers]]\nname = \"a\"\ncommand = \" \""),
            Err(ConfigTextError::Invalid(_))
        ));
        assert!(matches!(parse("[llm]\neffort = \"extreme\""), Err(ConfigTextError::Parse(_))));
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
        assert!(matches!(load(Some(&missing)), Err(Error::ConfigRead { .. })));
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
        assert!(message.contains("config.toml") && message.contains("daily_usd"), "{message}");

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
        for path in [&dirs.memories, &dirs.skills, &dirs.workspaces, &dirs.logs, &dirs.usage] {
            assert!(path.is_dir(), "{} should exist", path.display());
            assert!(path.starts_with(&root));
        }
        dirs.ensure().expect("idempotent");
    }
}
