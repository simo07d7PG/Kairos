//! `kairos serve`: runs the web UI and API server.

use std::{future::Future, process::ExitCode, sync::Arc};

use anyhow::Context;
use kairos_core::{Config, agent::Settings, secrets, toolbox::Toolbox};
use kairos_llm::{Client, ClientOptions};
use kairos_server::{AppState, TaskManager};

pub fn run(
    config: Config,
    open: bool,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<ExitCode> {
    let dirs = config.data_dirs();
    let token = kairos_server::load_or_create_token(&dirs.root.join("server-token"))
        .context("cannot create the server access token")?;

    // Read the key for every task, so `kairos auth set` works without a restart.
    let base_url = config.llm.base_url.clone();
    let client = Arc::new(move || {
        let (key, _) = secrets::api_key().ok_or_else(|| {
            if secrets::store_supported() {
                "API 키가 없습니다. 터미널에서 `kairos auth set`을 실행한 뒤 다시 시도하세요."
                    .to_owned()
            } else {
                "API 키가 없습니다. ANTHROPIC_API_KEY를 설정하고 서버를 다시 시작하세요.".to_owned()
            }
        })?;
        Client::new(key, ClientOptions { base_url: base_url.clone(), ..ClientOptions::default() })
            .map_err(|error| error.to_string())
    });
    let bind = config.server.bind;
    let host =
        if bind.ip().is_unspecified() { "127.0.0.1".to_owned() } else { bind.ip().to_string() };
    let host = if host.contains(':') { format!("[{host}]") } else { host };
    let url = format!("http://{host}:{}/#token={token}", bind.port());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start async runtime")?;
    runtime.block_on(async {
        let listener_check = tokio::net::TcpListener::bind(bind).await;
        drop(listener_check.with_context(|| format!("cannot listen on {bind}; is Kairos already running?"))?);
        let toolbox = Toolbox::from_config(&config).await;
        if let Some(hub) = &toolbox.mcp {
            for server in hub.status() {
                match server.result {
                    Ok(tools) => println!("MCP server {}: {tools} tools", server.name),
                    Err(error) => println!("MCP server {} is unavailable: {error}", server.name),
                }
            }
        }
        if toolbox.desktop.is_some() {
            println!("Screen control is on. Press Ctrl+Alt+Esc to stop it at any time.");
        }
        let tasks = TaskManager::new(
            Settings::from_config(&config),
            toolbox,
            dirs,
            config.default_workdir(),
            client,
            config.server.max_running_tasks,
        );
        let state = AppState::new(tasks, token.clone());
        println!("Kairos is running. Open this link in your browser (it includes your access token):\n\n  {url}\n");
        println!("Press Ctrl+C to stop. Running tasks are stopped too.");
        if open {
            open_browser(&url);
        }
        kairos_server::serve(bind, state, shutdown).await.with_context(|| format!("server failed on {bind}"))
    })?;
    tracing::info!("server stopped");
    Ok(ExitCode::SUCCESS)
}

fn open_browser(url: &str) {
    let result = if cfg!(windows) {
        // `start` treats the first quoted argument as a window title.
        std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };
    if let Err(error) = result {
        tracing::warn!(%error, "cannot open the browser");
    }
}
