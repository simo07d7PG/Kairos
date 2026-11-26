//! Connects to MCP servers (through the official `rmcp` SDK) and exposes
//! their tools to the agent.
//!
//! Servers come from two places: the user's config file, and on Windows the
//! on-device agent registry (`odr.exe`), which lists connectors such as the
//! File Explorer tools that ship with Windows.

pub mod meta;
pub mod oauth;
pub mod vault;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use rmcp::{
    RoleClient, ServiceExt,
    model::CallToolRequestParams,
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, TokioChildProcess, auth::AuthClient,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use self::{
    oauth::BrowserOpener,
    vault::{NoVault, Vault},
};
use crate::output::{DEFAULT_LIMIT, truncate_middle};

/// Prefix of the tool names Kairos gives MCP tools.
pub const TOOL_PREFIX: &str = "mcp__";

const MAX_TOOL_NAME: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerSource {
    /// Listed in the Kairos config file.
    Config,
    /// Registered in the Windows on-device agent registry.
    WindowsRegistry,
}

/// How to reach one MCP server.
#[derive(Clone, PartialEq, Eq)]
pub enum Transport {
    /// A program started by Kairos, spoken to over standard input and output.
    Stdio { command: String, args: Vec<String> },
    /// A remote server (streamable HTTP).
    Http { url: String, headers: BTreeMap<String, String> },
}

impl Transport {
    pub fn kind(&self) -> TransportKind {
        match self {
            Self::Stdio { .. } => TransportKind::Stdio,
            Self::Http { .. } => TransportKind::Http,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Stdio,
    Http,
}

/// How to connect to one MCP server. Holds resolved secret values, so it
/// never prints them.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub transport: Transport,
    pub env: BTreeMap<String, String>,
    pub source: ServerSource,
    /// Sign in with OAuth (HTTP servers).
    pub oauth: bool,
    /// His own OAuth client, where the authorization server registers none (Google).
    pub oauth_client: Option<oauth::Client>,
    /// Switched off by the user: listed, but not connected.
    pub enabled: bool,
    /// Tools the user switched off (their names on the server).
    pub disabled_tools: BTreeSet<String>,
}

impl ServerSpec {
    pub fn stdio(name: &str, command: &str, args: &[&str]) -> Self {
        Self {
            name: name.to_owned(),
            transport: Transport::Stdio {
                command: command.to_owned(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            },
            env: BTreeMap::new(),
            source: ServerSource::Config,
            oauth: false,
            oauth_client: None,
            enabled: true,
            disabled_tools: BTreeSet::new(),
        }
    }

    pub fn http(name: &str, url: &str) -> Self {
        Self {
            name: name.to_owned(),
            transport: Transport::Http { url: url.to_owned(), headers: BTreeMap::new() },
            env: BTreeMap::new(),
            source: ServerSource::Config,
            oauth: false,
            oauth_client: None,
            enabled: true,
            disabled_tools: BTreeSet::new(),
        }
    }

    /// The same connection, whatever tools are switched off.
    fn same_connection(&self, other: &Self) -> bool {
        self.name == other.name
            && self.transport == other.transport
            && self.env == other.env
            && self.source == other.source
            && self.oauth == other.oauth
            && self.oauth_client == other.oauth_client
            && self.enabled == other.enabled
    }
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stdio { command, args } => {
                f.debug_struct("Stdio").field("command", command).field("args", args).finish()
            }
            Self::Http { url, headers } => f
                .debug_struct("Http")
                .field("url", url)
                .field("headers", &headers.keys().collect::<Vec<_>>())
                .finish(),
        }
    }
}

impl std::fmt::Debug for ServerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerSpec")
            .field("name", &self.name)
            .field("transport", &self.transport)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("source", &self.source)
            .field("oauth", &self.oauth)
            .field("oauth_client", &self.oauth_client)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// A tool offered by a connected server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub server: String,
    /// The tool's own name on its server.
    pub name: String,
    /// Name shown to Claude: `mcp__<server>__<tool>`.
    pub qualified: String,
    /// Cleaned and capped.
    pub description: String,
    pub input_schema: Value,
    /// The server marks the tool as not changing anything.
    pub read_only: bool,
}

impl McpTool {
    /// Definition for the request's `tools` array.
    pub fn definition(&self) -> Value {
        json!({
            "name": self.qualified,
            "description": meta::description_for_model(&self.description, &self.name, &self.server),
            "input_schema": self.input_schema,
        })
    }

    /// Rough size of the definition in tokens, for deciding when to search instead of listing.
    pub fn estimated_tokens(&self) -> usize {
        self.definition().to_string().len() / 4
    }
}

/// One tool as the connections screen lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolInfo {
    pub name: String,
    pub qualified: String,
    pub description: String,
    pub read_only: bool,
    /// Offered to Claude (not switched off, not refused).
    pub enabled: bool,
    /// Why the tool cannot be used, when it was refused.
    pub rejected: Option<String>,
}

/// Result of a tool call, converted to Claude content blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct CallOutput {
    pub content: Vec<Value>,
    pub is_error: bool,
}

/// Where a server is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Connecting,
    Connected,
    Failed(String),
    /// Needs the user to sign in (the reason is shown).
    NeedsLogin(String),
    /// The browser sign-in is under way; the address is known once it was made.
    LoggingIn(Option<String>),
    Disabled,
}

/// Connection state of one server, for status displays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub name: String,
    pub source: ServerSource,
    pub transport: TransportKind,
    pub state: ConnState,
    /// Tools offered to Claude.
    pub tools: usize,
    /// Tools the server has, including switched off and refused ones.
    pub tools_total: usize,
    /// Signed in with OAuth; `None` for servers that do not use it.
    pub signed_in: Option<bool>,
}

impl ServerStatus {
    /// Number of tools, or why the server cannot be used. Disabled and
    /// connecting servers count as having no tools yet.
    pub fn result(&self) -> Result<usize, String> {
        match &self.state {
            ConnState::Connected => Ok(self.tools),
            ConnState::Failed(why) | ConnState::NeedsLogin(why) => Err(why.clone()),
            ConnState::LoggingIn(_) => Err("signing in".to_owned()),
            ConnState::Connecting => Err("still connecting".to_owned()),
            ConnState::Disabled => Err("switched off".to_owned()),
        }
    }
}

struct Connected {
    service: RunningService<RoleClient, ()>,
    tools: Vec<ToolEntry>,
}

/// A tool as listed by a server, after cleaning.
#[derive(Debug, Clone)]
pub struct ToolEntry {
    pub tool: McpTool,
    /// Refused for this reason.
    pub rejected: Option<String>,
}

enum State {
    Connecting,
    Ready(Arc<Connected>),
    Failed(String),
    NeedsLogin(String),
    LoggingIn(Option<String>),
    Disabled,
}

struct Entry {
    spec: ServerSpec,
    state: Mutex<State>,
    /// Switched off tools; changes without reconnecting.
    disabled: Mutex<BTreeSet<String>>,
    /// The connection or sign-in attempt in flight.
    task: Mutex<Option<tokio::task::AbortHandle>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Entry {
    fn new(spec: ServerSpec) -> Arc<Self> {
        let state = if spec.enabled { State::Connecting } else { State::Disabled };
        Arc::new(Self {
            disabled: Mutex::new(spec.disabled_tools.clone()),
            spec,
            state: Mutex::new(state),
            task: Mutex::new(None),
        })
    }

    fn abort_task(&self) {
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.abort_task();
    }
}

struct Options {
    timeout: Duration,
    /// Names no tool of a server may take (Kairos's own tools).
    reserved: HashSet<String>,
    /// Search instead of listing when more tools than this are connected (0: never).
    search_after: usize,
}

struct Inner {
    entries: Mutex<Vec<Arc<Entry>>>,
    vault: Arc<dyn Vault>,
    options: Mutex<Options>,
}

/// All MCP servers Kairos uses, shared by tasks. Servers can be added,
/// changed and removed while it runs; a task takes a [`McpSnapshot`] when it
/// starts and keeps working with that.
#[derive(Clone)]
pub struct McpHub {
    inner: Arc<Inner>,
}

impl Default for McpHub {
    fn default() -> Self {
        Self::new(Arc::new(NoVault))
    }
}

impl std::fmt::Debug for McpHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.status()).finish()
    }
}

/// A tool as a server listed it, before cleaning.
#[derive(Debug, Clone)]
pub struct RawTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
}

impl McpHub {
    /// A hub without servers. `vault` holds sign-ins.
    pub fn new(vault: Arc<dyn Vault>) -> Self {
        Self {
            inner: Arc::new(Inner {
                entries: Mutex::new(Vec::new()),
                vault,
                options: Mutex::new(Options {
                    timeout: Duration::from_secs(90),
                    reserved: HashSet::new(),
                    search_after: 0,
                }),
            }),
        }
    }

    /// Starts every server and waits until each is up or has failed. A server
    /// that fails is recorded with its error and skipped; the others stay usable.
    pub async fn connect(specs: Vec<ServerSpec>, timeout: Duration) -> Self {
        let hub = Self::default();
        hub.set_timeout(timeout);
        hub.apply(specs);
        hub.settle(timeout + Duration::from_secs(5)).await;
        hub
    }

    pub fn set_timeout(&self, timeout: Duration) {
        lock(&self.inner.options).timeout = timeout;
    }

    /// Names that tools of servers may never take.
    pub fn set_reserved_names(&self, names: impl IntoIterator<Item = String>) {
        lock(&self.inner.options).reserved = names.into_iter().collect();
    }

    /// Search instead of listing when more tools than this are connected (0: never).
    pub fn set_search_after(&self, tools: usize) {
        lock(&self.inner.options).search_after = tools;
    }

    pub fn vault(&self) -> &Arc<dyn Vault> {
        &self.inner.vault
    }

    /// Makes the set of servers match `specs`: new ones start, removed ones stop,
    /// changed ones restart, and unchanged ones are left alone. Does not wait.
    pub fn apply(&self, specs: Vec<ServerSpec>) {
        let mut entries = lock(&self.inner.entries);
        let mut next = Vec::with_capacity(specs.len());
        for spec in specs {
            let existing = entries.iter().find(|entry| entry.spec.name == spec.name);
            match existing {
                Some(entry) if entry.spec.same_connection(&spec) => {
                    *lock(&entry.disabled) = spec.disabled_tools.clone();
                    next.push(entry.clone());
                }
                _ => next.push(self.start(spec)),
            }
        }
        *entries = next;
    }

    /// Adds a server, or replaces the one with the same name, and starts it.
    pub fn upsert(&self, spec: ServerSpec) {
        let mut entries = lock(&self.inner.entries);
        let entry = self.start(spec);
        match entries.iter().position(|e| e.spec.name == entry.spec.name) {
            Some(index) => entries[index] = entry,
            None => entries.push(entry),
        }
    }

    /// Stops and forgets a server. Returns whether there was one.
    pub fn remove(&self, name: &str) -> bool {
        let mut entries = lock(&self.inner.entries);
        let before = entries.len();
        entries.retain(|entry| entry.spec.name != name);
        entries.len() != before
    }

    /// Connects again from scratch, with the same settings.
    pub fn reconnect(&self, name: &str) -> bool {
        let spec =
            lock(&self.inner.entries).iter().find(|entry| entry.spec.name == name).map(|entry| {
                let mut spec = entry.spec.clone();
                spec.disabled_tools = lock(&entry.disabled).clone();
                spec
            });
        match spec {
            Some(spec) => {
                self.upsert(spec);
                true
            }
            None => false,
        }
    }

    /// Switches tools of a server on or off without reconnecting.
    pub fn set_disabled_tools(&self, name: &str, tools: BTreeSet<String>) -> bool {
        match lock(&self.inner.entries).iter().find(|entry| entry.spec.name == name) {
            Some(entry) => {
                *lock(&entry.disabled) = tools;
                true
            }
            None => false,
        }
    }

    /// Connects a server that runs inside this process, over `stream`. For tests in other crates.
    #[doc(hidden)]
    pub fn attach_stream(&self, spec: ServerSpec, stream: tokio::io::DuplexStream) {
        let entry = Entry::new(spec);
        let target = entry.clone();
        let handle = tokio::spawn(async move {
            let outcome = match ().serve(stream).await {
                Ok(service) => finish_connect(&target.spec, service).await,
                Err(error) => Err(ConnectError::Failed(format!("handshake failed: {error}"))),
            };
            *lock(&target.state) = match outcome {
                Ok(connected) => State::Ready(Arc::new(connected)),
                Err(ConnectError::NeedsLogin(why)) => State::NeedsLogin(why),
                Err(ConnectError::Failed(why)) => State::Failed(why),
            };
        });
        *lock(&entry.task) = Some(handle.abort_handle());
        let mut entries = lock(&self.inner.entries);
        match entries.iter().position(|e| e.spec.name == entry.spec.name) {
            Some(index) => entries[index] = entry,
            None => entries.push(entry),
        }
    }

    fn start(&self, spec: ServerSpec) -> Arc<Entry> {
        let entry = Entry::new(spec);
        self.spawn_connect(&entry);
        entry
    }

    fn spawn_connect(&self, entry: &Arc<Entry>) {
        if !entry.spec.enabled {
            return;
        }
        let timeout = lock(&self.inner.options).timeout;
        let vault = self.inner.vault.clone();
        let target = entry.clone();
        let handle = tokio::spawn(async move {
            let attempt = connect_one(&target.spec, &vault);
            let outcome = match tokio::time::timeout(timeout, attempt).await {
                Ok(outcome) => outcome,
                Err(_) => Err(ConnectError::Failed(format!(
                    "did not answer within {} s",
                    timeout.as_secs()
                ))),
            };
            let state = match outcome {
                Ok(connected) => State::Ready(Arc::new(connected)),
                Err(ConnectError::NeedsLogin(why)) => State::NeedsLogin(why),
                Err(ConnectError::Failed(why)) => {
                    tracing::warn!(server = %target.spec.name, error = %why, "MCP server unavailable");
                    State::Failed(why)
                }
            };
            *lock(&target.state) = state;
        });
        *lock(&entry.task) = Some(handle.abort_handle());
    }

    /// Waits until no server is still connecting (or `limit` passes).
    pub async fn settle(&self, limit: Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let busy = lock(&self.inner.entries)
                .iter()
                .any(|entry| matches!(*lock(&entry.state), State::Connecting));
            if !busy || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the server is in a settled state (not connecting, not signing in).
    pub async fn settle_server(&self, name: &str, limit: Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let busy =
                lock(&self.inner.entries).iter().find(|entry| entry.spec.name == name).is_some_and(
                    |entry| matches!(*lock(&entry.state), State::Connecting | State::LoggingIn(_)),
                );
            if !busy || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Starts the browser sign-in of an OAuth server. Returns at once; the
    /// state shows `LoggingIn`, then `Connecting` and `Connected`, or `NeedsLogin`
    /// with the reason.
    pub fn login(
        &self,
        name: &str,
        opener: Arc<dyn BrowserOpener>,
        timeout: Duration,
    ) -> Result<(), String> {
        let entry = lock(&self.inner.entries)
            .iter()
            .find(|entry| entry.spec.name == name)
            .cloned()
            .ok_or_else(|| format!("no server named `{name}`"))?;
        let Transport::Http { url, .. } = &entry.spec.transport else {
            return Err("only remote servers can sign in".to_owned());
        };
        if !entry.spec.oauth {
            return Err("the server is not set up for sign-in".to_owned());
        }
        if !self.inner.vault.supported() {
            return Err("there is no credential store to keep a sign-in".to_owned());
        }
        entry.abort_task();
        *lock(&entry.state) = State::LoggingIn(None);
        let hub = self.clone();
        let vault = self.inner.vault.clone();
        let url = url.clone();
        let target = entry.clone();
        let handle = tokio::spawn(async move {
            let shown = target.clone();
            let on_url =
                move |url: &str| *lock(&shown.state) = State::LoggingIn(Some(url.to_owned()));
            let result = oauth::login(
                &url,
                &target.spec.name,
                &vault,
                opener.as_ref(),
                timeout,
                &on_url,
                target.spec.oauth_client.as_ref(),
            )
            .await;
            match result {
                Ok(()) => {
                    *lock(&target.state) = State::Connecting;
                    hub.spawn_connect(&target);
                }
                Err(error) => {
                    tracing::warn!(server = %target.spec.name, %error, "sign-in did not complete");
                    *lock(&target.state) = State::NeedsLogin(error.to_string());
                }
            }
        });
        // The sign-in task starts the connection task and replaces the handle in that case.
        let mut task = lock(&entry.task);
        if task.is_none() {
            *task = Some(handle.abort_handle());
        }
        Ok(())
    }

    /// Gives up a sign-in that is waiting for the browser.
    pub fn cancel_login(&self, name: &str) {
        let entry = lock(&self.inner.entries).iter().find(|e| e.spec.name == name).cloned();
        if let Some(entry) = entry {
            let waiting = matches!(*lock(&entry.state), State::LoggingIn(_));
            if waiting {
                entry.abort_task();
                *lock(&entry.state) = State::NeedsLogin("sign-in was cancelled".to_owned());
            }
        }
    }

    /// Removes the stored sign-in and drops the connection.
    pub fn logout(&self, name: &str) -> Result<(), String> {
        let entry = lock(&self.inner.entries)
            .iter()
            .find(|entry| entry.spec.name == name)
            .cloned()
            .ok_or_else(|| format!("no server named `{name}`"))?;
        entry.abort_task();
        oauth::sign_out(self.inner.vault.as_ref(), name)?;
        if entry.spec.enabled && entry.spec.oauth {
            *lock(&entry.state) = State::NeedsLogin("signed out".to_owned());
        }
        Ok(())
    }

    pub fn status(&self) -> Vec<ServerStatus> {
        let resolved = self.resolved();
        resolved
            .into_iter()
            .map(|view| {
                let state = match &*lock(&view.entry.state) {
                    State::Connecting => ConnState::Connecting,
                    State::Ready(_) => ConnState::Connected,
                    State::Failed(why) => ConnState::Failed(why.clone()),
                    State::NeedsLogin(why) => ConnState::NeedsLogin(why.clone()),
                    State::LoggingIn(url) => ConnState::LoggingIn(url.clone()),
                    State::Disabled => ConnState::Disabled,
                };
                let spec = &view.entry.spec;
                ServerStatus {
                    name: spec.name.clone(),
                    source: spec.source,
                    transport: spec.transport.kind(),
                    tools: view.tools.iter().filter(|t| t.enabled).count(),
                    tools_total: view.tools.len(),
                    signed_in: (spec.oauth && spec.transport.kind() == TransportKind::Http)
                        .then(|| oauth::is_signed_in(self.inner.vault.as_ref(), &spec.name)),
                    state,
                }
            })
            .collect()
    }

    /// The tools of one server as the connections screen lists them.
    pub fn server_tools(&self, name: &str) -> Vec<ToolInfo> {
        self.resolved()
            .into_iter()
            .find(|view| view.entry.spec.name == name)
            .map(|view| view.tools)
            .unwrap_or_default()
    }

    /// Tools of every connected server that are offered to Claude.
    pub fn tools(&self) -> Vec<McpTool> {
        self.snapshot().tools()
    }

    /// What a task starts with. Later changes to the hub do not reach it.
    pub fn snapshot(&self) -> McpSnapshot {
        let search_after = lock(&self.inner.options).search_after;
        let servers = self
            .resolved()
            .into_iter()
            .filter_map(|view| {
                let connected = view.connected?;
                let tools = view
                    .tools
                    .iter()
                    .filter(|info| info.enabled)
                    .filter_map(|info| {
                        connected
                            .tools
                            .iter()
                            .find(|entry| entry.tool.qualified == info.qualified)
                            .map(|entry| entry.tool.clone())
                    })
                    .collect();
                Some(SnapServer { connected, tools })
            })
            .collect();
        McpSnapshot { servers, search_after }
    }

    /// Every server with its tools after the checks that look across servers
    /// (names taken by Kairos itself or by an earlier server are refused).
    fn resolved(&self) -> Vec<View> {
        let reserved = lock(&self.inner.options).reserved.clone();
        let entries = lock(&self.inner.entries).clone();
        let mut taken: HashSet<String> = reserved;
        let mut views = Vec::with_capacity(entries.len());
        for entry in entries {
            let connected = match &*lock(&entry.state) {
                State::Ready(connected) => Some(connected.clone()),
                _ => None,
            };
            let disabled = lock(&entry.disabled).clone();
            let mut tools = Vec::new();
            if let Some(connected) = &connected {
                for listed in &connected.tools {
                    let mut rejected = listed.rejected.clone();
                    if rejected.is_none() && !taken.insert(listed.tool.qualified.clone()) {
                        rejected = Some(
                            "its name is already used by Kairos or another connected server"
                                .to_owned(),
                        );
                    }
                    let tool = &listed.tool;
                    tools.push(ToolInfo {
                        name: tool.name.clone(),
                        qualified: tool.qualified.clone(),
                        description: tool.description.clone(),
                        read_only: tool.read_only,
                        enabled: rejected.is_none() && !disabled.contains(&tool.name),
                        rejected,
                    });
                }
            }
            views.push(View { entry, connected, tools });
        }
        views
    }

    /// Stops every server process.
    pub async fn shutdown(self) {
        let entries = std::mem::take(&mut *lock(&self.inner.entries));
        for entry in entries {
            entry.abort_task();
            let state = std::mem::replace(&mut *lock(&entry.state), State::Disabled);
            if let State::Ready(connected) = state
                && let Ok(connected) = Arc::try_unwrap(connected)
            {
                let _ = connected.service.cancel().await;
            }
        }
    }
}

struct View {
    entry: Arc<Entry>,
    connected: Option<Arc<Connected>>,
    tools: Vec<ToolInfo>,
}

struct SnapServer {
    connected: Arc<Connected>,
    tools: Vec<McpTool>,
}

/// The connected tools as they were when a task started.
#[derive(Clone, Default)]
pub struct McpSnapshot {
    servers: Vec<SnapServer>,
    search_after: usize,
}

impl Clone for SnapServer {
    fn clone(&self) -> Self {
        Self { connected: self.connected.clone(), tools: self.tools.clone() }
    }
}

impl std::fmt::Debug for McpSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpSnapshot").field("tools", &self.tools().len()).finish()
    }
}

/// Estimated definition size above which tools are searched instead of listed.
pub const SEARCH_AFTER_TOKENS: usize = 20_000;

impl McpSnapshot {
    pub fn is_empty(&self) -> bool {
        self.servers.iter().all(|server| server.tools.is_empty())
    }

    /// Tools offered to Claude, in server order.
    pub fn tools(&self) -> Vec<McpTool> {
        self.servers.iter().flat_map(|server| server.tools.iter().cloned()).collect()
    }

    /// Names of the servers with at least one tool.
    pub fn server_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for server in &self.servers {
            if let Some(tool) = server.tools.first()
                && !names.contains(&tool.server)
            {
                names.push(tool.server.clone());
            }
        }
        names
    }

    /// Whether the definitions are too many to send on every request: more
    /// tools than the setting, or an estimate past [`SEARCH_AFTER_TOKENS`].
    pub fn wants_search(&self) -> bool {
        let tools = self.tools();
        let by_count = self.search_after > 0 && tools.len() > self.search_after;
        by_count
            || (self.search_after > 0
                && tools.iter().map(McpTool::estimated_tokens).sum::<usize>() > SEARCH_AFTER_TOKENS)
    }

    pub fn find(&self, qualified: &str) -> Option<McpTool> {
        self.servers
            .iter()
            .flat_map(|server| server.tools.iter())
            .find(|tool| tool.qualified == qualified)
            .cloned()
    }

    /// Calls a tool by its qualified name.
    pub async fn call(
        &self,
        qualified: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<CallOutput, String> {
        let (server, tool) = self
            .servers
            .iter()
            .find_map(|server| {
                server.tools.iter().find(|tool| tool.qualified == qualified).map(|t| (server, t))
            })
            .ok_or_else(|| format!("No connected MCP tool named `{qualified}`."))?;

        let mut params = CallToolRequestParams::new(tool.name.clone());
        match arguments {
            Value::Object(map) => params = params.with_arguments(map.clone()),
            Value::Null => {}
            _ => return Err("Tool arguments must be a JSON object.".to_owned()),
        }
        let shown = meta::clean_text(&tool.name, 80);
        let result = tokio::time::timeout(timeout, server.connected.service.call_tool(params))
            .await
            .map_err(|_| format!("`{shown}` did not finish within {} s.", timeout.as_secs()))?
            .map_err(|error| format!("`{shown}` failed: {error}"))?;
        let value = serde_json::to_value(&result)
            .map_err(|error| format!("Unreadable tool result: {error}"))?;
        Ok(convert_result(&value))
    }
}

enum ConnectError {
    Failed(String),
    NeedsLogin(String),
}

impl From<String> for ConnectError {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

async fn connect_one(spec: &ServerSpec, vault: &Arc<dyn Vault>) -> Result<Connected, ConnectError> {
    let service = match &spec.transport {
        Transport::Stdio { command, args } => connect_stdio(spec, command, args).await?,
        Transport::Http { url, headers } => connect_http(spec, url, headers, vault).await?,
    };
    finish_connect(spec, service).await
}

/// Lists the tools of a server that answered the handshake.
async fn finish_connect(
    spec: &ServerSpec,
    service: RunningService<RoleClient, ()>,
) -> Result<Connected, ConnectError> {
    let listed =
        service.list_all_tools().await.map_err(|error| format!("cannot list tools: {error}"))?;
    let raw = listed
        .into_iter()
        .map(|tool| RawTool {
            read_only: tool.annotations.as_ref().and_then(|a| a.read_only_hint).unwrap_or(false),
            name: tool.name.to_string(),
            description: tool.description.map(|d| d.to_string()).unwrap_or_default(),
            input_schema: Value::Object((*tool.input_schema).clone()),
        })
        .collect();
    let tools = process_tools(&spec.name, raw);
    tracing::info!(server = %spec.name, "MCP server connected");
    Ok(Connected { service, tools })
}

async fn connect_stdio(
    spec: &ServerSpec,
    command_name: &str,
    args: &[String],
) -> Result<RunningService<RoleClient, ()>, ConnectError> {
    let program = resolve_program(command_name);
    let mut command = tokio::process::Command::new(&program);
    // A server gets Kairos's own credentials only when its configuration names them itself.
    crate::shell::scrub(&mut command);
    command.args(args).envs(&spec.env).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start `{command_name}`: {error}"))?;
    if let Some(stderr) = stderr {
        let name = spec.name.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(server = %name, "{line}");
            }
        });
    }
    ().serve(transport)
        .await
        .map_err(|error| ConnectError::Failed(format!("handshake failed: {error}")))
}

async fn connect_http(
    spec: &ServerSpec,
    url: &str,
    headers: &BTreeMap<String, String>,
    vault: &Arc<dyn Vault>,
) -> Result<RunningService<RoleClient, ()>, ConnectError> {
    let mut map = HashMap::new();
    for (name, value) in headers {
        let name = http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("`{name}` is not a valid header name"))?;
        let mut value = http::HeaderValue::from_str(value)
            .map_err(|_| format!("the value of header `{name}` is not valid"))?;
        value.set_sensitive(true);
        map.insert(name, value);
    }
    let config = StreamableHttpClientTransportConfig::with_uri(url.to_owned()).custom_headers(map);
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| format!("cannot create the HTTP client: {error}"))?;

    let served = if spec.oauth {
        let mut manager = oauth::manager_for(url, vault, &spec.name)
            .await
            .map_err(|error| format!("cannot prepare sign-in: {error}"))?;
        let signed_in = manager
            .initialize_from_store()
            .await
            .map_err(|error| format!("cannot use the saved sign-in: {error}"))?;
        if !signed_in {
            return Err(ConnectError::NeedsLogin("sign-in needed".to_owned()));
        }
        // A client he registered himself needs its secret again to refresh the token.
        if let Some(client) = &spec.oauth_client {
            oauth::reuse_client(&mut manager, client)
                .map_err(|error| format!("cannot use the saved sign-in: {error}"))?;
        }
        let transport =
            StreamableHttpClientTransport::with_client(AuthClient::new(http, manager), config);
        ().serve(transport).await
    } else {
        ().serve(StreamableHttpClientTransport::with_client(http, config)).await
    };
    served.map_err(|error| {
        let text = error.to_string();
        let lower = text.to_ascii_lowercase();
        let wants_login = lower.contains("auth required")
            || lower.contains("authorization required")
            || lower.contains("refresh token was rejected");
        if wants_login && !spec.oauth && headers.is_empty() {
            ConnectError::NeedsLogin("the server asks you to sign in".to_owned())
        } else if wants_login && spec.oauth {
            ConnectError::NeedsLogin("the saved sign-in no longer works".to_owned())
        } else if wants_login {
            ConnectError::Failed("the server rejected the configured headers (401)".to_owned())
        } else {
            ConnectError::Failed(format!("handshake failed: {text}"))
        }
    })
}

/// Hides the console window a server would otherwise open on Windows.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Cleans what a server listed and gives each tool a unique name Claude
/// accepts (`^[a-zA-Z0-9_-]{1,64}$`). Tools that cannot be used are kept,
/// marked with the reason, so the screen can show them.
pub fn process_tools(server: &str, raw: Vec<RawTool>) -> Vec<ToolEntry> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (index, tool) in raw.into_iter().enumerate() {
        let mut rejected = None;
        if index >= meta::MAX_TOOLS_PER_SERVER {
            rejected = Some("the server lists too many tools".to_owned());
        } else if let Err(why) = meta::valid_tool_name(&tool.name) {
            rejected = Some(why.to_owned());
        }
        let qualified = qualified_name(server, &tool.name);
        if rejected.is_none() && !seen.insert(qualified.clone()) {
            rejected = Some("another tool of this server has the same name".to_owned());
        }
        out.push(ToolEntry {
            tool: McpTool {
                server: server.to_owned(),
                name: tool.name.clone(),
                qualified,
                description: meta::clean_text(&tool.description, meta::MAX_DESCRIPTION),
                input_schema: meta::clean_schema(&tool.input_schema),
                read_only: tool.read_only,
            },
            rejected,
        });
    }
    out
}

/// `mcp__<server>__<tool>` with unusable characters replaced, at most 64 long.
pub fn qualified_name(server: &str, tool: &str) -> String {
    format!("{TOOL_PREFIX}{}__{}", sanitize(server), sanitize(tool))
        .chars()
        .take(MAX_TOOL_NAME)
        .collect()
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// Converts an MCP `CallToolResult` (as JSON) into Claude content blocks.
pub fn convert_result(result: &Value) -> CallOutput {
    let is_error = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let mut content = Vec::new();
    let mut text_budget = DEFAULT_LIMIT;
    let mut push_text = |content: &mut Vec<Value>, text: String| {
        let text = truncate_middle(&text, text_budget.max(200));
        text_budget = text_budget.saturating_sub(text.chars().count());
        content.push(json!({"type": "text", "text": text}));
    };

    for item in result.get("content").and_then(Value::as_array).into_iter().flatten() {
        let field = |name: &str| item.get(name).and_then(Value::as_str).unwrap_or("");
        match field("type") {
            "text" => push_text(&mut content, field("text").to_owned()),
            "image" => {
                let mime = field("mimeType");
                if matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
                    content.push(json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": mime, "data": field("data")},
                    }));
                } else {
                    push_text(
                        &mut content,
                        format!("[image in unsupported format {mime} omitted]"),
                    );
                }
            }
            "resource" => {
                let resource = item.get("resource").cloned().unwrap_or(Value::Null);
                let uri = resource.get("uri").and_then(Value::as_str).unwrap_or("");
                match resource.get("text").and_then(Value::as_str) {
                    Some(text) => push_text(&mut content, format!("[{uri}]\n{text}")),
                    None => push_text(&mut content, format!("[binary resource {uri} omitted]")),
                }
            }
            "resource_link" => {
                push_text(&mut content, format!("[link: {} {}]", field("name"), field("uri")))
            }
            "audio" => push_text(&mut content, "[audio content omitted]".to_owned()),
            other => {
                push_text(&mut content, format!("[unsupported content type {other:?} omitted]"))
            }
        }
    }
    if content.is_empty() {
        let text = match result.get("structuredContent") {
            Some(structured) if !structured.is_null() => structured.to_string(),
            _ => "(no output)".to_owned(),
        };
        push_text(&mut content, text);
    }
    CallOutput { content, is_error }
}

/// Finds a program on `PATH`, trying Windows executable extensions such as
/// `.cmd` (needed for `npx` and `uvx` launchers on Windows).
fn resolve_program(command: &str) -> PathBuf {
    let path = PathBuf::from(command);
    if !cfg!(windows) || path.extension().is_some() || path.components().count() > 1 {
        return path;
    }
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .flat_map(|dir| {
            extensions
                .split(';')
                .filter(|ext| !ext.is_empty())
                .map(move |ext| dir.join(format!("{command}{}", ext.to_lowercase())))
                .collect::<Vec<_>>()
        })
        .find(|candidate| candidate.is_file())
        .unwrap_or(path)
}

/// MCP servers registered in the Windows on-device agent registry, read
/// with `odr.exe`. Returns nothing where the registry is not available.
pub async fn discover_windows_registry() -> Vec<ServerSpec> {
    if !cfg!(windows) {
        return Vec::new();
    }
    for args in [&["mcp", "list"][..], &["list"][..]] {
        let mut command = tokio::process::Command::new("odr.exe");
        command.args(args).stdin(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let output = match tokio::time::timeout(Duration::from_secs(20), command.output()).await {
            Ok(Ok(output)) if output.status.success() => output,
            Ok(Ok(_)) => continue,
            // Not installed (older Windows) or not answering.
            Ok(Err(_)) | Err(_) => return Vec::new(),
        };
        if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) {
            return parse_registry_list(&value);
        }
    }
    Vec::new()
}

/// Reads the server list printed by `odr.exe`. Entries without a command
/// to run are skipped.
pub fn parse_registry_list(value: &Value) -> Vec<ServerSpec> {
    let entries = match value {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("servers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| map.values().cloned().collect()),
        _ => Vec::new(),
    };
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let config = entry.pointer("/manifest/server/mcp_config")?;
            let command = config.get("command")?.as_str()?.to_owned();
            let args = config
                .get("args")
                .and_then(Value::as_array)
                .map(|args| args.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let env = config
                .get("env")
                .and_then(Value::as_object)
                .map(|env| {
                    env.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            let name = ["/name", "/id", "/manifest/name", "/manifest/display_name"]
                .iter()
                .find_map(|pointer| entry.pointer(pointer).and_then(Value::as_str))
                .map(|name| format!("windows-{}", sanitize(name)))
                .unwrap_or_else(|| format!("windows-{}", index + 1));
            let mut spec = ServerSpec::stdio(&name, &command, &[]);
            spec.transport = Transport::Stdio { command, args };
            spec.env = env;
            spec.source = ServerSource::WindowsRegistry;
            Some(spec)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_mcp_content_to_claude_blocks() {
        let output = convert_result(&json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "image", "data": "AAAA", "mimeType": "image/bmp"},
                {"type": "resource", "resource": {"uri": "file:///a.txt", "text": "body"}},
                {"type": "resource_link", "uri": "file:///b", "name": "b"},
            ],
            "isError": true,
        }));
        assert!(output.is_error);
        assert_eq!(output.content[0], json!({"type": "text", "text": "hello"}));
        assert_eq!(output.content[1]["source"]["media_type"], "image/png");
        assert!(output.content[2]["text"].as_str().expect("text").contains("image/bmp"));
        assert_eq!(output.content[3]["text"], "[file:///a.txt]\nbody");
        assert_eq!(output.content[4]["text"], "[link: b file:///b]");

        let structured = convert_result(&json!({"content": [], "structuredContent": {"n": 1}}));
        assert_eq!(structured.content[0]["text"], "{\"n\":1}");
        assert!(!structured.is_error);
    }

    fn raw(name: &str) -> RawTool {
        RawTool {
            name: name.into(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            read_only: false,
        }
    }

    #[test]
    fn qualified_names_are_valid_and_a_clash_is_refused() {
        let long = "x".repeat(80);
        let tools = process_tools(
            "files",
            vec![raw("read.file"), raw("read file"), raw(&long), raw(&long), raw("")],
        );
        let names: Vec<_> = tools.iter().map(|t| t.tool.qualified.as_str()).collect();
        assert_eq!(names[0], "mcp__files__read_file");
        assert!(names.iter().all(|n| n.len() <= 64
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')));
        assert_eq!(tools[0].rejected, None);
        assert!(tools[1].rejected.as_deref().expect("clash").contains("same name"));
        assert_eq!(tools[2].rejected, None);
        assert!(tools[3].rejected.is_some());
        assert!(tools[4].rejected.as_deref().expect("empty").contains("empty"));
    }

    #[test]
    fn parses_the_windows_registry_listing() {
        let listing = json!([
            {
                "id": "MicrosoftWindows.FileExplorer",
                "manifest": {"name": "File Explorer", "server": {"mcp_config": {"command": "odr.exe", "args": ["mcp", "run", "--id", "files"]}}},
            },
            {"id": "broken", "manifest": {"server": {}}},
        ]);
        let specs = parse_registry_list(&listing);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "windows-MicrosoftWindows_FileExplorer");
        assert_eq!(
            specs[0].transport,
            Transport::Stdio {
                command: "odr.exe".to_owned(),
                args: ["mcp", "run", "--id", "files"].map(str::to_owned).to_vec(),
            }
        );
        assert_eq!(specs[0].source, ServerSource::WindowsRegistry);
        assert!(parse_registry_list(&json!({"servers": []})).is_empty());
    }
}
