//! Starting the server from a loaded configuration. Shared by
//! `kairos serve` and the desktop app.

use std::{future::Future, io, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::Context;
use kairos_core::{Config, agent::Settings, secrets, toolbox::Toolbox};
use kairos_llm::{Client, ClientOptions};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

use crate::{AppBridge, AppState, TaskManager, TokenMode, load_or_create_token, serve_listener};

/// Environment variable that sets the app's access token. Only for tests and CI,
/// which need to know the token of an app they start; a normal launch makes its own.
pub const APP_TOKEN_ENV: &str = "KAIROS_APP_TOKEN";

/// How the access token is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The desktop app: a token made at launch that never touches the disk.
    InMemory,
    /// `kairos serve`: a token file for the printed link, plus a per-process
    /// guard secret that requests which change something must also carry.
    Persistent,
}

/// 48 random hex characters.
pub(crate) fn random_hex() -> io::Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A token from the environment, when it is long enough and hexadecimal (the page reads it from the link).
fn token_override(value: Option<&str>) -> Option<String> {
    let value = value?.trim().to_ascii_lowercase();
    (value.len() >= 32 && value.bytes().all(|b| b.is_ascii_hexdigit())).then_some(value)
}

/// The access token, how it is kept, and the guard secret (for `kairos serve`).
/// `from_env` is the value of [`APP_TOKEN_ENV`], which only the app honors.
fn resolve_access(
    access: Access,
    from_env: Option<&str>,
    root: &std::path::Path,
) -> anyhow::Result<(String, TokenMode, Option<String>)> {
    Ok(match access {
        Access::InMemory => {
            let overridden = token_override(from_env);
            let token = match &overridden {
                Some(token) => token.clone(),
                None => random_hex().context("cannot create the access token")?,
            };
            // An older version kept the token in a file; it is not used any more.
            let _ = std::fs::remove_file(root.join("server-token"));
            (token, TokenMode::Memory { env_override: overridden.is_some() }, None)
        }
        Access::Persistent => {
            let token = load_or_create_token(&root.join("server-token"))
                .context("cannot create the server access token")?;
            let guard = random_hex().context("cannot create the guard secret")?;
            (token, TokenMode::File, Some(guard))
        }
    })
}

/// A running server. Dropping it without calling [`Server::shutdown`] leaves
/// tasks running until the runtime ends.
pub struct Server {
    addr: SocketAddr,
    url: String,
    state: AppState,
    stop: oneshot::Sender<()>,
    done: JoinHandle<io::Result<()>>,
    /// The desk's consumer, the promise scheduler and Telegram.
    loops: Vec<JoinHandle<()>>,
}

/// Where to listen: the configured address, or any free port on this PC.
#[derive(Debug, Clone, Copy)]
pub enum Listen {
    Address(SocketAddr),
    /// An OS-assigned port on 127.0.0.1, so it never clashes with another server.
    FreeLocalPort,
    /// This port on 127.0.0.1 if it is free, otherwise any free port. A
    /// stable port keeps the page's origin, and so its saved UI state, the same between runs.
    PreferredLocalPort(u16),
}

impl Listen {
    fn address(self) -> SocketAddr {
        match self {
            Self::Address(addr) => addr,
            Self::FreeLocalPort => SocketAddr::from(([127, 0, 0, 1], 0)),
            Self::PreferredLocalPort(port) => SocketAddr::from(([127, 0, 0, 1], port)),
        }
    }

    async fn bind(self) -> anyhow::Result<TcpListener> {
        let bind = self.address();
        let first = TcpListener::bind(bind).await;
        let listener = match (first, self) {
            (Err(error), Self::PreferredLocalPort(_)) => {
                tracing::info!(%bind, %error, "preferred port is taken; using a free one");
                TcpListener::bind(Self::FreeLocalPort.address()).await
            }
            (result, _) => result,
        };
        listener.with_context(|| format!("cannot listen on {bind}; is Kairos already running?"))
    }
}

/// Like [`start_with`], saving settings to the config file the environment
/// names, or the standard location.
pub async fn start(config: &Config, listen: Listen) -> anyhow::Result<Server> {
    let file =
        kairos_core::config::path_from_env().or_else(kairos_core::config::default_config_path);
    start_with(config, file, listen, Access::Persistent, None).await
}

/// Binds the address, builds the toolbox and task manager, and starts serving.
/// `config_file` is where the settings screen saves changes (it is created
/// on the first save); without it settings cannot be edited. `app` is the
/// desktop app around the server, if any: it is told when settings change,
/// and the page may ask it to quit. `access` says how the access token is kept.
pub async fn start_with(
    config: &Config,
    config_file: Option<std::path::PathBuf>,
    listen: Listen,
    access: Access,
    app: Option<Arc<dyn AppBridge>>,
) -> anyhow::Result<Server> {
    let dirs = config.data_dirs();
    let (token, token_mode, guard) =
        resolve_access(access, std::env::var(APP_TOKEN_ENV).ok().as_deref(), &dirs.root)?;

    // Read the key for every task, so a key saved later works without a restart.
    let base_url = config.llm.base_url.clone();
    let client = Arc::new(move || {
        let (key, _) = secrets::api_key().ok_or_else(|| {
            if secrets::store_supported() {
                "API 키가 없어요. 서랍 › 고급 › API 키에서 키를 저장한 뒤 다시 해 주세요."
                    .to_owned()
            } else {
                "API 키가 없어요. ANTHROPIC_API_KEY를 설정하고 서버를 다시 시작해 주세요."
                    .to_owned()
            }
        })?;
        Client::new(key, ClientOptions { base_url: base_url.clone(), ..ClientOptions::default() })
            .map_err(|error| error.to_string())
    });

    // Bind first, so a busy port fails before the slow toolbox start.
    let listener = listen.bind().await?;
    let addr = listener.local_addr().context("cannot read the listening address")?;

    // Connected services keep starting in the background; the window shows their state.
    let toolbox =
        Toolbox::start(config, secrets::system_vault(), std::time::Duration::from_secs(3)).await;
    let wsl_found = match config.tools.wsl {
        kairos_core::config::WslMode::Auto => toolbox.wsl.clone(),
        kairos_core::config::WslMode::Off => kairos_tools::wsl::detect_installed().await,
    };
    let mut tasks = TaskManager::new(
        Settings::from_config(config),
        toolbox,
        dirs,
        config.default_workdir(),
        client,
    )
    .with_wsl_support(wsl_found)
    // The Telegram bot token lives in the credential store, like the API key.
    .with_telegram(secrets::system_vault(), crate::telegram::DEFAULT_API);
    if let Some(file) = config_file {
        tasks = tasks.with_config(config.clone(), file);
    }
    tasks.activity().set_settings(config.notifications.clone());
    let mut state = AppState::new(tasks, token).with_token_mode(token_mode);
    if let Some(guard) = guard {
        state = state.with_guard(guard);
    }
    if let Some(app) = app {
        state = state.with_app(app);
    }
    Ok(Server::launch(listener, addr, state))
}

/// Serves a state that is already built, with its desk, scheduler and line of jobs, on
/// `listen`. For tests and embedders that make their own task manager.
pub async fn start_state(state: AppState, listen: Listen) -> anyhow::Result<Server> {
    let listener = listen.bind().await?;
    let addr = listener.local_addr().context("cannot read the listening address")?;
    Ok(Server::launch(listener, addr, state))
}

/// How long the desk and the scheduler get to end once aborted.
const LOOPS_LIMIT: Duration = Duration::from_secs(1);

/// Aborts the desk and the scheduler and waits for them, so neither writes after the final
/// flush. A desk turn cut off here is resumed from its session at the next start.
async fn stop_loops(loops: Vec<JoinHandle<()>>) {
    for task in &loops {
        task.abort();
    }
    if tokio::time::timeout(LOOPS_LIMIT, futures_util::future::join_all(loops)).await.is_err() {
        tracing::warn!("the desk or the scheduler did not end in time");
    }
}

/// `host:port` for a link, with an unspecified address shown as loopback.
fn display_host(addr: SocketAddr) -> String {
    let ip = if addr.ip().is_unspecified() { [127, 0, 0, 1].into() } else { addr.ip() };
    match ip {
        std::net::IpAddr::V4(ip) => format!("{ip}:{}", addr.port()),
        std::net::IpAddr::V6(ip) => format!("[{ip}]:{}", addr.port()),
    }
}

impl Server {
    fn launch(listener: TcpListener, addr: SocketAddr, state: AppState) -> Self {
        let token = &state.token;
        let url = match &state.guard {
            Some(guard) => format!("http://{}/#token={token}&guard={guard}", display_host(addr)),
            None => format!("http://{}/#token={token}", display_host(addr)),
        };
        let (stop, stopped) = oneshot::channel();
        let done = tokio::spawn(serve_listener(listener, state.clone(), async move {
            // A dropped sender also stops the server.
            let _ = stopped.await;
        }));
        let loops = state.tasks_arc().spawn_loops();
        Self { addr, url, state, stop, done, loops }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The link to open, including the access token (and the guard secret for `kairos serve`).
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// The stream of events worth telling the user about, task counts and screen use.
    pub fn activity(&self) -> &Arc<crate::Activity> {
        self.state.tasks().activity()
    }

    /// Stops the server and running work, then waits for them to stop. Event streams end at
    /// once. The running job comes back interrupted; queued jobs and the desk's unanswered
    /// wakes wait on disk for the next start.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        let addr = self.addr;
        self.state.tasks().begin_shutdown();
        stop_loops(self.loops).await;
        let _ = self.stop.send(());
        self.done
            .await
            .context("server task panicked")?
            .with_context(|| format!("server failed on {addr}"))
    }

    /// Runs until `signal` completes (then shuts down) or the server fails.
    pub async fn run_until(mut self, signal: impl Future<Output = ()>) -> anyhow::Result<()> {
        let addr = self.addr;
        tokio::select! {
            () = signal => self.shutdown().await,
            result = &mut self.done => {
                for task in &self.loops {
                    task.abort();
                }
                result.context("server task panicked")?.with_context(|| format!("server failed on {addr}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn the_app_token_is_made_in_memory_and_never_written() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (token, mode, guard) =
            resolve_access(Access::InMemory, None, dir.path()).expect("access");
        assert_eq!(token.len(), 48);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(mode, TokenMode::Memory { env_override: false });
        assert_eq!(guard, None);
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 0, "nothing was written");
        // A new launch gets a new token.
        let (again, _, _) = resolve_access(Access::InMemory, None, dir.path()).expect("access");
        assert_ne!(token, again);
    }

    #[test]
    fn the_app_removes_a_token_file_an_older_version_left() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("server-token"), LONG).expect("old file");
        resolve_access(Access::InMemory, None, dir.path()).expect("access");
        assert!(!dir.path().join("server-token").exists());
    }

    #[test]
    fn an_environment_token_is_honored_when_it_is_long_hexadecimal_text() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (token, mode, _) =
            resolve_access(Access::InMemory, Some(LONG), dir.path()).expect("access");
        assert_eq!(token, LONG);
        assert_eq!(mode, TokenMode::Memory { env_override: true });
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 0);
        for bad in ["short", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", ""] {
            let (token, mode, _) =
                resolve_access(Access::InMemory, Some(bad), dir.path()).expect("access");
            assert_ne!(token, bad);
            assert_eq!(mode, TokenMode::Memory { env_override: false });
        }
        // `kairos serve` ignores it: its token lives in the file.
        let (token, mode, _) =
            resolve_access(Access::Persistent, Some(LONG), dir.path()).expect("access");
        assert_ne!(token, LONG);
        assert_eq!(mode, TokenMode::File);
    }

    #[test]
    fn serve_keeps_a_token_file_and_makes_a_separate_guard_secret() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (token, mode, guard) =
            resolve_access(Access::Persistent, None, dir.path()).expect("access");
        assert_eq!(mode, TokenMode::File);
        let guard = guard.expect("a guard secret");
        assert_ne!(token, guard);
        assert_eq!(std::fs::read_to_string(dir.path().join("server-token")).expect("file"), token);
        assert!(
            !std::fs::read_to_string(dir.path().join("server-token"))
                .expect("file")
                .contains(&guard)
        );
        // The token is kept between launches, the guard is not.
        let (again, _, other_guard) =
            resolve_access(Access::Persistent, None, dir.path()).expect("access");
        assert_eq!(again, token);
        assert_ne!(other_guard.expect("guard"), guard);
    }
}
