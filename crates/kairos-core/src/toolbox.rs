//! The optional tools a task can use besides the shell and file editor:
//! screen control, MCP servers and Anthropic's web tools.

use std::{path::PathBuf, sync::Arc, time::Duration};

use kairos_desktop::{Desktop, Support};
use kairos_tools::{
    isolation::{Isolation, SystemIsolation, Unavailable},
    mcp::vault::Vault,
    wsl::Wsl,
};

use crate::{
    clock::Clock,
    config::{Config, IsolationMode, WslMode},
    connections::Connections,
    secrets,
};

/// Shared by every task in a process.
#[derive(Clone)]
pub struct Toolbox {
    /// Present only where screen control works and is enabled.
    pub desktop: Option<Arc<dyn Desktop>>,
    /// Held by the task that is using the screen, so tasks take turns.
    pub desktop_lock: Arc<tokio::sync::Mutex<()>>,
    /// The connected services. Tasks take a snapshot of their tools when they start.
    pub mcp: Option<Arc<Connections>>,
    /// Offer web search and web fetch.
    pub web: bool,
    /// Directory behind the memory tool, when memory is on.
    pub memory: Option<PathBuf>,
    /// Directory behind the skill tool, when skills are on.
    pub skills: Option<PathBuf>,
    /// Offer the backlog, schedule and watcher tools.
    pub proactive: bool,
    /// The WSL distro behind the `bash` tool, when it is offered.
    pub wsl: Option<Wsl>,
    /// Process isolation for shell commands: probed once at start.
    pub isolation: Arc<dyn Isolation>,
    /// Where the current time comes from; fixed in tests.
    pub clock: Clock,
}

impl std::fmt::Debug for Toolbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Toolbox")
            .field("desktop", &self.desktop.as_ref().map(|d| d.platform()))
            .field("mcp", &self.mcp)
            .field("web", &self.web)
            .field("memory", &self.memory)
            .field("skills", &self.skills)
            .field("proactive", &self.proactive)
            .field("wsl", &self.wsl)
            .field("isolation", &self.isolation.status())
            .field("clock", &self.clock)
            .finish()
    }
}

impl Default for Toolbox {
    /// Only the shell and file editor, on the system clock. Tests start from
    /// `testing::toolbox()` instead, which keeps the clock still.
    fn default() -> Self {
        Self {
            desktop: None,
            desktop_lock: Arc::default(),
            mcp: None,
            web: false,
            memory: None,
            skills: None,
            proactive: false,
            wsl: None,
            isolation: Arc::new(Unavailable::because("not checked")),
            clock: Clock::default(),
        }
    }
}

/// How long MCP servers get to start (some download on first use).
pub const MCP_CONNECT_TIMEOUT: Duration = crate::connections::CONNECT_TIMEOUT;

impl Toolbox {
    /// Builds the toolbox from the config and waits for the connected
    /// services to start. For one-off runs (`kairos run`, `kairos doctor`).
    pub async fn from_config(config: &Config) -> Self {
        let toolbox = Self::start(config, secrets::system_vault(), Duration::ZERO).await;
        if let Some(connections) = &toolbox.mcp {
            connections.discover_registry(config).await;
            connections.settle(MCP_CONNECT_TIMEOUT).await;
        }
        toolbox
    }

    /// Builds the toolbox: starts the connected services, and checks whether
    /// this machine supports screen control. Waits up to `wait` for the
    /// services to start; the ones still starting keep connecting in the
    /// background, and tasks see them once they are up.
    pub async fn start(config: &Config, vault: Arc<dyn Vault>, wait: Duration) -> Self {
        let desktop = config
            .tools
            .desktop
            .then(kairos_desktop::current)
            .filter(|d| d.support() == Support::Ready);
        let connections = Connections::new(config, vault);
        // Also reads the Windows registry, in the background.
        connections.sync(config);
        connections.settle(wait).await;
        let wsl = match config.tools.wsl {
            WslMode::Auto => kairos_tools::wsl::detect_installed().await,
            WslMode::Off => None,
        };
        let dirs = config.data_dirs();
        // Probed once per launch, off the async runtime, within a bounded time.
        let isolation: Arc<dyn Isolation> = match config.policy.isolation {
            IsolationMode::Off => Arc::new(Unavailable::because("turned off in the settings")),
            IsolationMode::Auto => tokio::task::spawn_blocking(SystemIsolation::probe)
                .await
                .map(|found| Arc::new(found) as Arc<dyn Isolation>)
                .unwrap_or_else(|_| Arc::new(Unavailable::because("the check failed"))),
        };
        let memory = config.tools.memory.then_some(dirs.memories);
        let skills = config.tools.skills.then_some(dirs.skills);
        Self {
            desktop,
            desktop_lock: Arc::default(),
            mcp: Some(connections),
            web: config.tools.web,
            memory,
            skills,
            proactive: true,
            wsl,
            isolation,
            clock: Clock::default(),
        }
    }
}
