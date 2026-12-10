//! Configuration loading and validation.
//!
//! The config file is optional. Without one, Kairos runs on the defaults
//! below. Secrets such as the API key never live in this file.

use std::{
    fmt, fs, io,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
};

use directories::{BaseDirs, UserDirs};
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
    pub voice: VoiceConfig,
    pub owner: OwnerConfig,
    pub initiative: InitiativeConfig,
    /// Telegram of earlier versions; removed.
    #[serde(skip_serializing)]
    pub telegram: Retired,
    /// The heartbeat of earlier versions; removed.
    #[serde(skip_serializing)]
    pub proactive: Retired,
    /// Helper agents (`delegate`) of earlier versions; removed.
    #[serde(skip_serializing)]
    pub agents: Retired,
    /// Phone access over the LAN of earlier versions; removed.
    #[serde(skip_serializing)]
    pub remote: Retired,
}

/// A section or key of a config file written by an earlier version that this one no longer
/// uses. It still parses (the sections deny unknown keys), whatever it holds, and nothing
/// reads it; saving through the settings leaves it in the file as it was.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Retired;

impl<'de> Deserialize<'de> for Retired {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer)?;
        Ok(Self)
    }
}

impl Serialize for Retired {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_none()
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

/// About the one person Kairos works for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OwnerConfig {
    /// How Kairos addresses him, in the conversation and on the screens. Changes are kept in
    /// the data directory's `address-history.jsonl` (see [`crate::address`]).
    pub address: String,
}

impl Default for OwnerConfig {
    fn default() -> Self {
        Self { address: crate::address::DEFAULT.to_owned() }
    }
}

/// How the desktop app behaves around its window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    /// Closing the window hides it to the tray and tasks keep running.
    /// When off, closing the window quits.
    pub close_to_tray: bool,
    /// Start with Windows, hidden in the tray (on by default, so promises are kept from the
    /// morning on).
    pub autostart: bool,
    /// Global shortcut that opens the quick-entry window; empty turns it off.
    pub quick_shortcut: String,
    /// Look for a new version of the app by itself (a minute after starting, then once a day).
    /// Installing always waits for the owner.
    pub update_check: bool,
    /// The update notice address of earlier versions; removed.
    #[serde(skip_serializing)]
    pub update_url: Retired,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            autostart: true,
            quick_shortcut: "Ctrl+Alt+Space".to_owned(),
            update_check: true,
            update_url: Retired,
        }
    }
}

/// Most plan reviews a day.
pub const MAX_REVIEW_TIMES: usize = 6;

/// Initiative: at set local times the main model looks over his goals and what is open, and
/// may propose at most three next steps on a card; his first presence of a day brings a plan for
/// the day the same way. Nothing of it runs without an active goal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InitiativeConfig {
    /// Plan reviews and the day's plan.
    pub enabled: bool,
    /// Local times of the plan reviews, `HH:MM`; an empty list turns the reviews off (the day's
    /// plan at his first presence stays).
    pub review_times: Vec<String>,
    /// The most unattended initiative may spend in a day, in US dollars. Reached, the reviews
    /// of that day are skipped.
    pub daily_usd: f64,
}

impl Default for InitiativeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            review_times: vec!["09:00".to_owned(), "14:00".to_owned()],
            daily_usd: 1.5,
        }
    }
}

impl InitiativeConfig {
    /// The review times that parse, earliest first and without repeats.
    pub fn times(&self) -> Vec<chrono::NaiveTime> {
        let mut times: Vec<chrono::NaiveTime> =
            self.review_times.iter().filter_map(|text| parse_review_time(text)).collect();
        times.sort();
        times.dedup();
        times
    }
}

/// A review time, `HH:MM` (`9:00` is read as `09:00`).
pub fn parse_review_time(text: &str) -> Option<chrono::NaiveTime> {
    let text = text.trim();
    let (hours, minutes) = text.split_once(':')?;
    if hours.is_empty() || hours.len() > 2 || minutes.len() != 2 {
        return None;
    }
    let hours: u32 = hours.parse().ok()?;
    let minutes: u32 = minutes.parse().ok()?;
    chrono::NaiveTime::from_hms_opt(hours, minutes, 0)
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
    /// A promise came due, or what a promise watches changed.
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
    /// The turn cap of earlier versions; jobs have none and the desk has its own limits.
    #[serde(skip_serializing)]
    pub max_turns: Retired,
    /// Retry a request on another model when safety classifiers decline it.
    pub refusal_fallback: bool,
    /// Summarize older turns once the input reaches this many tokens
    /// (at least 50000); 0 turns compaction off.
    pub compact_at_tokens: u32,
    /// How much of the conversation the desk carries before it closes the session with a
    /// handoff note and opens a new one.
    pub conversation_context: ConversationContext,
    /// The title model of earlier versions; removed.
    #[serde(skip_serializing)]
    pub small_model: Retired,
    /// Generated conversation titles of earlier versions; removed.
    #[serde(skip_serializing)]
    pub auto_title: Retired,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            model: "claude-opus-5-5".to_owned(),
            effort: Effort::High,
            base_url: "https://api.anthropic.com".to_owned(),
            max_tokens: 64_000,
            max_turns: Retired,
            refusal_fallback: true,
            compact_at_tokens: 150_000,
            conversation_context: ConversationContext::Standard,
            small_model: Retired,
            auto_title: Retired,
        }
    }
}

/// Where the desk's conversation session rolls over. Every request re-reads the whole session,
/// so a wider one remembers more detail and costs more per answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationContext {
    /// 150k tokens, or less where the model's window or price list calls for it.
    #[default]
    Standard,
    /// 400k tokens.
    Wide,
    /// As much of the model's window as leaves room for a turn and the handoff note.
    Max,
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
    /// The hard ceiling for one day, in US dollars.
    pub daily_usd: f64,
    /// A job stops at each multiple of this and asks whether to go on (the checkpoint).
    pub per_task_usd: f64,
    /// Won per US dollar, for the amounts Kairos says aloud. Only an estimate.
    pub won_per_usd: f64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self { daily_usd: 20.0, per_task_usd: 5.0, won_per_usd: 1400.0 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Address the API server listens on. Loopback by default.
    pub bind: SocketAddr,
    /// Concurrent tasks of earlier versions; one job runs at a time now.
    #[serde(skip_serializing)]
    pub max_running_tasks: Retired,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { bind: SocketAddr::from((Ipv4Addr::LOCALHOST, 7878)), max_running_tasks: Retired }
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
    /// Window titles (or parts of them) of mail, messengers and browsers, where Enter or
    /// Ctrl+Enter would send or submit: those keys wait for a card there.
    pub submit_windows: Vec<String>,
    /// When writes to the memory directory need approval.
    pub memory: MemoryApproval,
    /// How closely shell commands are read for risky actions.
    pub classifier: ClassifierMode,
    /// Commands that touch Kairos's own state (data folder, config file,
    /// access token, local API) always need approval.
    pub protect_state: bool,
    /// Compare the files that grant power (rules, schedules, config, skills,
    /// memory) after commands that run code.
    pub tamper_check: bool,
    /// Process isolation of earlier versions; removed: Kairos works on his PC, not in a box.
    #[serde(skip_serializing)]
    pub isolation: Retired,
    #[serde(skip_serializing)]
    pub isolation_network: Retired,
    #[serde(skip_serializing)]
    pub isolation_hosts: Retired,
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
            submit_windows: [
                "Outlook",
                "Gmail",
                "Thunderbird",
                "메일",
                "Mail",
                "카카오톡",
                "KakaoTalk",
                "Slack",
                "Teams",
                "Telegram",
                "LINE",
                "Chrome",
                "Edge",
                "Firefox",
                "Whale",
                "Opera",
            ]
            .map(str::to_owned)
            .to_vec(),
            memory: MemoryApproval::Guarded,
            classifier: ClassifierMode::Extended,
            protect_state: true,
            tamper_check: true,
            isolation: Retired,
            isolation_network: Retired,
            isolation_hosts: Retired,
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
    /// The id of an OAuth client he registered himself, for authorization servers without
    /// dynamic registration (Google). Its secret is in the credential store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
    /// Scopes the sign-in asks for; empty lets the server decide.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oauth_scopes: Vec<String>,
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
            oauth_client_id: None,
            oauth_scopes: Vec::new(),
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
        if !VOICE_LANGUAGES.contains(&self.voice.language.as_str()) {
            add("voice.language", "voice.language must be auto, ko-KR or en-US".to_owned());
        }
        if let Err(problem) = crate::address::normalize(&self.owner.address) {
            add("owner.address", format!("owner.address: {problem}"));
        }
        if let Err(message) = crate::notify::parse_shortcut(&self.app.quick_shortcut) {
            add("app.quick_shortcut", format!("app.quick_shortcut: {message}"));
        }
        if let Err(message) = crate::notify::QuietHours::parse(&self.notifications.quiet_hours) {
            add("notifications.quiet_hours", format!("notifications.quiet_hours: {message}"));
        }
        let times = &self.initiative.review_times;
        if let Some(bad) = times.iter().find(|text| parse_review_time(text).is_none()) {
            add(
                "initiative.review_times",
                format!("initiative.review_times: {bad:?} is not a time like 09:00"),
            );
        } else if times.len() > MAX_REVIEW_TIMES {
            add(
                "initiative.review_times",
                format!("initiative.review_times: at most {MAX_REVIEW_TIMES} times"),
            );
        } else if self.initiative.times().len() != times.len() {
            add(
                "initiative.review_times",
                "initiative.review_times: a time is listed twice".to_owned(),
            );
        }
        for (name, value) in [
            ("budget.daily_usd", self.budget.daily_usd),
            ("budget.per_task_usd", self.budget.per_task_usd),
            ("budget.won_per_usd", self.budget.won_per_usd),
            ("initiative.daily_usd", self.initiative.daily_usd),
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

/// His own folders: Desktop, Documents and Downloads, where the system says they are (on
/// Windows the known folders, which follow a move to OneDrive). Missing ones are left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserFolders {
    pub desktop: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
}

impl UserFolders {
    pub fn system() -> Self {
        let Some(dirs) = UserDirs::new() else { return Self::default() };
        Self {
            desktop: dirs.desktop_dir().map(Path::to_path_buf),
            documents: dirs.document_dir().map(Path::to_path_buf),
            downloads: dirs.download_dir().map(Path::to_path_buf),
        }
    }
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

    /// A config file as an earlier version wrote it, with every section and key this one
    /// retired: it loads, and the retired parts change nothing.
    const BEFORE_WP3: &str = r#"
[llm]
model = "claude-opus-5-5"
max_turns = 80
small_model = "claude-haiku-5-5"
auto_title = true
[server]
bind = "127.0.0.1:7878"
max_running_tasks = 3
[policy]
isolation = "auto"
isolation_network = "listed"
isolation_hosts = ["github.com"]
[app]
update_url = "https://example.com/kairos/latest.json"
[proactive]
mode = "act"
interval_minutes = 30
daily_usd = 0.5
[agents]
max_parallel = 4
effort = "same"
[remote]
enabled = true
bind = "0.0.0.0:7879"
tls = "self_signed"
hosts = ["pc.tailnet.example"]
"#;

    #[test]
    fn a_config_from_before_the_sessions_package_still_loads() {
        let old = parse(BEFORE_WP3).expect("the old file loads");
        assert_eq!(old.llm.model, "claude-opus-5-5");
        assert_eq!(old.server.bind.to_string(), "127.0.0.1:7878");
        let mut expected = Config::default();
        expected.llm.model = old.llm.model.clone();
        assert_eq!(old, expected, "retired keys change nothing");
        assert!(Config::issues_in_toml_str(BEFORE_WP3).is_empty());
        // Saving never writes them back.
        let saved = toml::to_string(&old).expect("serializes");
        for gone in ["[proactive]", "[agents]", "[remote]", "update_url", "max_turns", "isolation"]
        {
            assert!(!saved.contains(gone), "{gone} in {saved}");
        }
        // Unknown keys are still refused inside a live section.
        assert!(parse("[llm]\nmodle = \"x\"").is_err());
    }

    #[test]
    fn a_telegram_section_of_an_earlier_version_still_loads() {
        let text = "[telegram]\nenabled = true\n";
        let old = parse(text).expect("the old file loads");
        assert_eq!(old, Config::default(), "the retired section changes nothing");
        assert!(Config::issues_in_toml_str(text).is_empty());
        let saved = toml::to_string(&old).expect("serializes");
        assert!(!saved.contains("[telegram]"), "{saved}");
    }

    #[test]
    fn the_owner_is_addressed_as_daepyonim_until_he_sets_another_word() {
        assert_eq!(Config::default().owner.address, "대표님");
        // A file from before the setting still loads, with the default.
        assert_eq!(
            parse("[llm]\nmodel = \"claude-opus-5-5\"").expect("old").owner.address,
            "대표님"
        );
        assert_eq!(parse("[owner]\naddress = \"호영님\"").expect("set").owner.address, "호영님");
        for bad in ["[owner]\naddress = \"  \"", "[owner]\naddress = \"a\\nb\""] {
            let issues = Config::issues_in_toml_str(bad);
            assert_eq!(issues.len(), 1, "{bad}");
            assert_eq!(issues[0].key, "owner.address");
        }
        assert!(parse("[owner]\nname = \"x\"").is_err());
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
        assert_eq!(config.budget.won_per_usd, 1400.0);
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
        // A file from before these settings existed.
        let old = parse("[policy]\nshell = \"ask\"\nrequire_approval = [\"delete\"]\n")
            .expect("old file");
        assert_eq!(old.policy.shell, ShellApproval::Ask);
        assert_eq!(old.policy.classifier, ClassifierMode::Extended);
        assert!(old.policy.protect_state);
        let custom = parse(
            "[policy]\nclassifier = \"basic\"\nprotect_state = false\ntamper_check = false\n",
        )
        .expect("new settings");
        assert_eq!(custom.policy.classifier, ClassifierMode::Basic);
        assert!(!custom.policy.protect_state && !custom.policy.tamper_check);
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
        assert!(config.app.autostart, "on by default; the settings turn it off");
        assert_eq!(config.app.quick_shortcut, "Ctrl+Alt+Space");
        assert!(config.app.update_check, "looks for updates unless turned off");
        let notes = &config.notifications;
        assert!(
            notes.enabled && notes.approvals && notes.finished && notes.failed && notes.notices
        );
        assert_eq!(notes.quiet_hours, "");
        assert!(notes.quiet_allow_asks);
    }

    #[test]
    fn initiative_is_on_twice_a_day_and_old_files_load_without_it() {
        let config = Config::default();
        assert!(config.initiative.enabled);
        assert_eq!(config.initiative.review_times, ["09:00", "14:00"]);
        assert_eq!(config.initiative.daily_usd, 1.5);
        let old = parse("[llm]\nmodel = \"claude-opus-5-5\"\n").expect("old file");
        assert_eq!(old.initiative, InitiativeConfig::default());
        let off = parse("[initiative]\nenabled = false\nreview_times = []\n").expect("off");
        assert!(!off.initiative.enabled && off.initiative.times().is_empty());
        let late = parse("[initiative]\nreview_times = [\"18:30\", \"9:05\"]\n").expect("times");
        let times: Vec<String> =
            late.initiative.times().iter().map(|t| t.format("%H:%M").to_string()).collect();
        assert_eq!(times, ["09:05", "18:30"], "earliest first");
        for bad in [
            "[initiative]\nreview_times = [\"25:00\"]",
            "[initiative]\nreview_times = [\"nine\"]",
            "[initiative]\nreview_times = [\"09:00\", \"9:00\"]",
            "[initiative]\ndaily_usd = 0",
        ] {
            assert!(matches!(parse(bad), Err(ConfigTextError::Invalid(_))), "{bad}");
        }
        let issues = Config::issues_in_toml_str("[initiative]\nreview_times = [\"x\"]");
        assert_eq!(issues[0].key, "initiative.review_times");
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
            "[app]\nclose_to_tray = false\nautostart = false\nquick_shortcut = \"alt+shift+k\"\n[notifications]\nquiet_hours = \"22:00-08:00\"\nquiet_allow_asks = false",
        )
        .expect("valid");
        assert!(!config.app.close_to_tray && !config.app.autostart, "the off switch holds");
        assert!(!config.notifications.quiet_allow_asks);
        let config =
            parse("[app]\nupdate_check = false\nupdate_url = \"https://example.com/x.json\"")
                .expect("the switch and the retired address load together");
        assert!(!config.app.update_check);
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
    fn the_conversation_context_defaults_to_standard_and_old_files_still_load() {
        assert_eq!(Config::default().llm.conversation_context, ConversationContext::Standard);
        let old = parse("[llm]\nmodel = \"claude-opus-5-5\"\n").expect("old file");
        assert_eq!(old.llm.conversation_context, ConversationContext::Standard);
        for (text, choice) in [
            ("standard", ConversationContext::Standard),
            ("wide", ConversationContext::Wide),
            ("max", ConversationContext::Max),
        ] {
            let config = parse(&format!("[llm]\nconversation_context = \"{text}\"\n"))
                .expect("a known choice");
            assert_eq!(config.llm.conversation_context, choice);
            let saved = toml::to_string(&config).expect("serializes");
            assert_eq!(parse(&saved).ok(), Some(config), "round trip of {text}");
        }
        assert!(matches!(
            parse("[llm]\nconversation_context = \"huge\""),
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
