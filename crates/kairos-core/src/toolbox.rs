//! The optional tools a task can use besides the shell and file editor:
//! screen control, MCP servers and Anthropic's web tools.

use std::{path::PathBuf, sync::Arc, time::Duration};

use kairos_desktop::{Desktop, Support};
use kairos_tools::mcp::{McpHub, ServerSource, ServerSpec};

use crate::config::Config;

/// Shared by every task in a process.
#[derive(Clone)]
pub struct Toolbox {
    /// Present only where screen control works and is enabled.
    pub desktop: Option<Arc<dyn Desktop>>,
    /// Held by the task that is using the screen, so tasks take turns.
    pub desktop_lock: Arc<tokio::sync::Mutex<()>>,
    pub mcp: Option<Arc<McpHub>>,
    /// Offer web search and web fetch.
    pub web: bool,
    /// Directory behind the memory tool, when memory is on.
    pub memory: Option<PathBuf>,
    /// Directory behind the skill tool, when skills are on.
    pub skills: Option<PathBuf>,
    /// Offer the backlog, schedule and watcher tools.
    pub proactive: bool,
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
            .finish()
    }
}

impl Default for Toolbox {
    /// Only the shell and file editor.
    fn default() -> Self {
        Self {
            desktop: None,
            desktop_lock: Arc::default(),
            mcp: None,
            web: false,
            memory: None,
            skills: None,
            proactive: false,
        }
    }
}

/// How long MCP servers get to start (some download on first use).
pub const MCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(90);

impl Toolbox {
    /// Builds the toolbox from the config: connects MCP servers and checks
    /// whether this machine supports screen control.
    pub async fn from_config(config: &Config) -> Self {
        let desktop = config
            .tools
            .desktop
            .then(kairos_desktop::current)
            .filter(|d| d.support() == Support::Ready);
        let specs = mcp_specs(config).await;
        let mcp = if specs.is_empty() {
            None
        } else {
            Some(Arc::new(McpHub::connect(specs, MCP_CONNECT_TIMEOUT).await))
        };
        let dirs = config.data_dirs();
        let memory = config.tools.memory.then_some(dirs.memories);
        let skills = config.tools.skills.then_some(dirs.skills);
        Self {
            desktop,
            desktop_lock: Arc::default(),
            mcp,
            web: config.tools.web,
            memory,
            skills,
            proactive: true,
        }
    }
}

/// MCP servers from the config, plus the Windows registry when enabled.
pub async fn mcp_specs(config: &Config) -> Vec<ServerSpec> {
    let mut specs: Vec<ServerSpec> = config
        .mcp
        .servers
        .iter()
        .map(|server| ServerSpec {
            name: server.name.clone(),
            command: server.command.clone(),
            args: server.args.clone(),
            env: server.env.clone(),
            source: ServerSource::Config,
        })
        .collect();
    if config.mcp.windows_registry {
        for spec in kairos_tools::mcp::discover_windows_registry().await {
            if !specs.iter().any(|existing| existing.name.eq_ignore_ascii_case(&spec.name)) {
                specs.push(spec);
            }
        }
    }
    specs
}
