//! Starting the server from a loaded configuration. Shared by
//! `kairos serve` and the desktop app.

use std::{future::Future, io, net::SocketAddr, sync::Arc};

use anyhow::Context;
use kairos_core::{Config, agent::Settings, secrets, toolbox::Toolbox};
use kairos_llm::{Client, ClientOptions};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

use crate::{AppBridge, AppState, TaskManager, load_or_create_token, serve_listener};

/// A running server. Dropping it without calling [`Server::shutdown`] leaves
/// tasks running until the runtime ends.
pub struct Server {
    addr: SocketAddr,
    url: String,
    state: AppState,
    stop: oneshot::Sender<()>,
    done: JoinHandle<io::Result<()>>,
    /// The scheduler and heartbeat loops.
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
    start_with(config, file, listen, None).await
}

/// Binds the address, builds the toolbox and task manager, and starts serving.
/// `config_file` is where the settings screen saves changes (it is created
/// on the first save); without it settings cannot be edited. `app` is the
/// desktop app around the server, if any: it is told when settings change,
/// and the page may ask it to quit.
pub async fn start_with(
    config: &Config,
    config_file: Option<std::path::PathBuf>,
    listen: Listen,
    app: Option<Arc<dyn AppBridge>>,
) -> anyhow::Result<Server> {
    let dirs = config.data_dirs();
    let token = load_or_create_token(&dirs.root.join("server-token"))
        .context("cannot create the server access token")?;

    // Read the key for every task, so a key saved later works without a restart.
    let base_url = config.llm.base_url.clone();
    let client = Arc::new(move || {
        let (key, _) = secrets::api_key().ok_or_else(|| {
            if secrets::store_supported() {
                "API 키가 없습니다. 화면 왼쪽 아래의 설정에서 키를 저장한 뒤 다시 시도하세요."
                    .to_owned()
            } else {
                "API 키가 없습니다. ANTHROPIC_API_KEY를 설정하고 서버를 다시 시작하세요.".to_owned()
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
        config.server.max_running_tasks,
    )
    .with_wsl_support(wsl_found);
    if let Some(file) = config_file {
        tasks = tasks.with_config(config.clone(), file);
    }
    tasks.activity().set_settings(config.notifications.clone());
    let mut state = AppState::new(tasks, token.clone());
    if let Some(app) = app {
        state = state.with_app(app);
    }
    let url = format!("http://{}/#token={token}", display_host(addr));

    let (stop, stopped) = oneshot::channel();
    let done = tokio::spawn(serve_listener(listener, state.clone(), async move {
        // A dropped sender also stops the server.
        let _ = stopped.await;
    }));
    let loops = crate::spawn_loops(state.tasks_arc());
    Ok(Server { addr, url, state, stop, done, loops })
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
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The link to open, including the access token.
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

    /// Stops the server and running tasks, then waits for them to stop.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        let addr = self.addr;
        for task in &self.loops {
            task.abort();
        }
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
