//! The connected services (MCP servers) as the app manages them: the servers
//! in the config file, secret values from the credential store, and the
//! Windows registry servers, all feeding one [`McpHub`] that can change while
//! Kairos runs.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use kairos_tools::mcp::{
    self, McpHub, ServerSource, ServerSpec, Transport,
    vault::{self, Vault},
};

use crate::config::{Config, McpServerConfig};

/// How long a server gets to start (some download on first use).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);

/// How long the browser sign-in may take.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// A server from the config file, with its secrets taken out of the vault.
/// Secrets that are not stored are left out.
pub fn resolve_server(server: &McpServerConfig, vault: &dyn Vault) -> ServerSpec {
    let mut env = server.env.clone();
    for name in &server.secret_env {
        match vault.get(&vault::env_key(&server.name, name)) {
            Ok(Some(value)) => {
                env.insert(name.clone(), value);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(server = %server.name, variable = %name, %error, "cannot read a secret")
            }
        }
    }
    let transport = match &server.url {
        Some(url) => {
            let mut headers = server.headers.clone();
            for name in &server.secret_headers {
                match vault.get(&vault::header_key(&server.name, name)) {
                    Ok(Some(value)) => {
                        headers.insert(name.clone(), value);
                    }
                    Ok(None) => {}
                    Err(error) => tracing::warn!(
                        server = %server.name, header = %name, %error, "cannot read a secret"
                    ),
                }
            }
            Transport::Http { url: url.clone(), headers }
        }
        None => Transport::Stdio { command: server.command.clone(), args: server.args.clone() },
    };
    // His own OAuth client: the id is in the config, the secret in the store.
    let oauth_client = server.oauth_client_id.as_ref().filter(|_| server.oauth).map(|id| {
        let secret = match vault.get(&vault::oauth_client_key(&server.name)) {
            Ok(secret) => secret,
            Err(error) => {
                tracing::warn!(server = %server.name, %error, "cannot read a secret");
                None
            }
        };
        mcp::oauth::Client { id: id.clone(), secret, scopes: server.oauth_scopes.clone() }
    });
    ServerSpec {
        name: server.name.clone(),
        transport,
        env,
        source: ServerSource::Config,
        oauth: server.oauth,
        oauth_client,
        enabled: server.enabled,
        disabled_tools: server.disabled_tools.iter().cloned().collect(),
    }
}

/// Which secrets of a server are stored. Values are never exposed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SecretState {
    pub env: BTreeMap<String, bool>,
    pub headers: BTreeMap<String, bool>,
}

/// Every server with its tools, shared by tasks and the connections screen.
pub struct Connections {
    hub: McpHub,
    vault: Arc<dyn Vault>,
    /// Servers found in the Windows registry; `None` until discovered.
    registry: Mutex<Option<Vec<ServerSpec>>>,
    /// Held while the registry is being read, so it is read once.
    discovering: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for Connections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connections").field("hub", &self.hub).finish()
    }
}

impl Connections {
    /// Starts the servers of the config file. Does not wait for them, and
    /// does not look at the Windows registry yet (see [`Connections::discover_registry`]).
    pub fn new(config: &Config, vault: Arc<dyn Vault>) -> Arc<Self> {
        let hub = McpHub::new(vault.clone());
        hub.set_timeout(CONNECT_TIMEOUT);
        hub.set_reserved_names(crate::agent::builtin_tool_names());
        let connections = Arc::new(Self {
            hub,
            vault,
            registry: Mutex::new(None),
            discovering: tokio::sync::Mutex::new(()),
        });
        connections.apply(config);
        connections
    }

    pub fn hub(&self) -> &McpHub {
        &self.hub
    }

    pub fn vault(&self) -> &Arc<dyn Vault> {
        &self.vault
    }

    /// Makes the hub match the config. Servers whose settings did not change
    /// keep running.
    pub fn sync(self: &Arc<Self>, config: &Config) {
        if self.apply(config)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            // The registry is read in the background; the hub is synced again after.
            let this = self.clone();
            let config = config.clone();
            runtime.spawn(async move { this.discover_registry(&config).await });
        }
    }

    /// Applies the config to the hub. Returns whether the Windows registry
    /// is wanted but not read yet.
    fn apply(&self, config: &Config) -> bool {
        self.hub.set_search_after(config.tools.mcp_search_after);
        let mut needs_registry = false;
        let mut specs: Vec<ServerSpec> =
            config.mcp.servers.iter().map(|s| resolve_server(s, self.vault.as_ref())).collect();
        if config.mcp.windows_registry {
            let discovered = self.registry.lock().unwrap_or_else(PoisonError::into_inner).clone();
            match discovered {
                Some(found) => {
                    for spec in found {
                        if !specs.iter().any(|have| have.name.eq_ignore_ascii_case(&spec.name)) {
                            specs.push(spec);
                        }
                    }
                }
                None => needs_registry = true,
            }
        }
        self.hub.apply(specs);
        needs_registry
    }

    /// Reads the Windows registry (once) and syncs.
    pub async fn discover_registry(self: &Arc<Self>, config: &Config) {
        let _reading = self.discovering.lock().await;
        let already = self.registry.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        if !already {
            let found = mcp::discover_windows_registry().await;
            *self.registry.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
        }
        self.apply(config);
    }

    /// Connects a server again from scratch. A server of the config file is
    /// read anew, so a secret that changed since is picked up.
    pub fn reconnect(&self, name: &str, config: &Config) -> bool {
        match config.mcp.servers.iter().find(|server| server.name == name) {
            Some(server) => {
                self.hub.upsert(resolve_server(server, self.vault.as_ref()));
                true
            }
            None => self.hub.reconnect(name),
        }
    }

    /// The registry servers found so far (empty until discovered or when off).
    pub fn registry_servers(&self) -> Vec<ServerSpec> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default()
    }

    /// Which secrets of `server` are stored.
    pub fn secret_state(&self, server: &McpServerConfig) -> SecretState {
        let has = |key: String| matches!(self.vault.get(&key), Ok(Some(_)));
        SecretState {
            env: server
                .secret_env
                .iter()
                .map(|name| (name.clone(), has(vault::env_key(&server.name, name))))
                .collect(),
            headers: server
                .secret_headers
                .iter()
                .map(|name| (name.clone(), has(vault::header_key(&server.name, name))))
                .collect(),
        }
    }

    /// Stores one secret of a server.
    pub fn store_secret(&self, key: &str, value: &str) -> Result<(), String> {
        self.vault.set(key, value)
    }

    /// Removes every stored secret and the sign-in of a server.
    pub fn forget_server(&self, server: &McpServerConfig) {
        let mut keys: Vec<String> = server
            .secret_env
            .iter()
            .map(|name| vault::env_key(&server.name, name))
            .chain(server.secret_headers.iter().map(|name| vault::header_key(&server.name, name)))
            .collect();
        keys.push(vault::oauth_key(&server.name));
        keys.push(vault::oauth_client_key(&server.name));
        for key in keys {
            if let Err(error) = self.vault.delete(&key) {
                tracing::warn!(server = %server.name, %error, "cannot remove a stored secret");
            }
        }
    }

    /// A snapshot of the connected tools for a task.
    pub fn snapshot(&self) -> mcp::McpSnapshot {
        self.hub.snapshot()
    }

    /// Waits until every server is up or has failed.
    pub async fn settle(&self, limit: Duration) {
        self.hub.settle(limit).await;
    }
}

#[cfg(test)]
mod tests {
    use kairos_tools::mcp::vault::MemoryVault;

    use super::*;

    fn remote() -> McpServerConfig {
        let mut server = McpServerConfig::remote("notes", "https://example.test/mcp");
        server.headers.insert("X-Team".into(), "kairos".into());
        server.secret_headers = vec!["Authorization".into()];
        server
    }

    #[test]
    fn secrets_are_injected_from_the_vault_and_missing_ones_are_left_out() {
        let vault = MemoryVault::new();
        let mut server = McpServerConfig::local("files", "node");
        server.env.insert("PLAIN".into(), "1".into());
        server.secret_env = vec!["TOKEN".into(), "OTHER".into()];
        vault.set(&vault::env_key("files", "TOKEN"), "s3cret").expect("set");

        let spec = resolve_server(&server, &vault);
        assert_eq!(spec.env["PLAIN"], "1");
        assert_eq!(spec.env["TOKEN"], "s3cret");
        assert!(!spec.env.contains_key("OTHER"));
        // The spec never prints the values.
        assert!(!format!("{spec:?}").contains("s3cret"));

        vault.set(&vault::header_key("notes", "Authorization"), "Bearer abc").expect("set");
        let spec = resolve_server(&remote(), &vault);
        let Transport::Http { headers, .. } = &spec.transport else { panic!("remote") };
        assert_eq!(headers["Authorization"], "Bearer abc");
        assert_eq!(headers["X-Team"], "kairos");
        assert!(!format!("{spec:?}").contains("Bearer abc"));
    }

    #[test]
    fn secret_state_reports_only_set_or_not_set() {
        let vault = Arc::new(MemoryVault::new());
        let connections = Connections {
            hub: McpHub::new(vault.clone()),
            vault: vault.clone(),
            registry: Mutex::new(None),
            discovering: tokio::sync::Mutex::new(()),
        };
        let server = remote();
        assert!(!connections.secret_state(&server).headers["Authorization"]);
        connections
            .store_secret(&vault::header_key("notes", "Authorization"), "Bearer abc")
            .expect("store");
        assert!(connections.secret_state(&server).headers["Authorization"]);
        connections.forget_server(&server);
        assert!(!connections.secret_state(&server).headers["Authorization"]);
        assert!(vault.keys().is_empty());
    }
}
