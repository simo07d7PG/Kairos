//! Kairos desktop app: runs the server inside this process and shows its
//! web UI in one window.
//!
//! The window loads the server over `http://127.0.0.1` with the access token
//! in the link, as a browser would. The page is an external origin, and no
//! capability grants it Tauri APIs, so it can only use the HTTP API.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Context;
use kairos_core::{config, logging};
use kairos_server::{Listen, Server};
use tauri::{Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

const WINDOW: &str = "main";
/// Fixed so the page keeps its origin, and with it the saved UI state, between launches.
/// `kairos serve` uses 7878.
const APP_PORT: u16 = 47_831;

type SharedServer = Arc<Mutex<Option<Server>>>;

fn main() {
    kairos_desktop::init_process();
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            // Nothing can be shown without a runtime; the error page needs none, so go on.
            run_app(None, Err(format!("비동기 런타임을 시작하지 못했습니다: {error}")));
            return;
        }
    };
    run_app(Some(runtime), boot());
}

/// Everything the server needs, or a message for the error page.
struct Boot {
    config: kairos_core::Config,
    config_file: Option<std::path::PathBuf>,
    log: logging::LogGuard,
}

fn boot() -> Result<Boot, String> {
    let path = config::path_from_env();
    let loaded = config::load(path.as_deref()).map_err(|error| format!("{error:#}"))?;
    let dirs = loaded.config.data_dirs();
    dirs.ensure().map_err(|error| format!("데이터 폴더를 만들지 못했습니다: {error}"))?;
    let log = logging::init(logging::LogOptions {
        filter: std::env::var(logging::LOG_ENV).ok(),
        verbose: false,
        log_dir: Some(dirs.logs),
    })
    .map_err(|error| format!("{error:#}"))?;
    tracing::info!(version = kairos_core::VERSION, "starting kairos app");
    Ok(Boot { config_file: loaded.file_path(), config: loaded.config, log })
}

fn run_app(runtime: Option<tokio::runtime::Runtime>, boot: Result<Boot, String>) {
    let server: SharedServer = Arc::default();
    let (config, config_file, log, failure) = match boot {
        Ok(Boot { config, config_file, log }) => (Some(config), config_file, Some(log), None),
        Err(message) => (None, None, None, Some(message)),
    };

    let setup_server = server.clone();
    let handle = runtime.as_ref().map(|runtime| runtime.handle().clone());
    let app = tauri::Builder::default()
        // A second instance would restart the shared data directory's tasks.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window(WINDOW) {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .setup(move |app| {
            let window = open_window(app, failure.as_deref())?;
            if let (Some(config), Some(handle)) = (config, handle) {
                handle.spawn(async move {
                    let listen = Listen::PreferredLocalPort(APP_PORT);
                    match kairos_server::start_with(&config, config_file, listen).await {
                        Ok(started) => {
                            let url = started.url().to_owned();
                            *setup_server.lock().unwrap_or_else(|e| e.into_inner()) = Some(started);
                            if let Err(error) = navigate(&window, &url) {
                                tracing::error!(%error, "cannot open the UI");
                            }
                        }
                        Err(error) => {
                            tracing::error!(error = %format!("{error:#}"), "cannot start the server");
                            show_error(&window, &format!("{error:#}"));
                        }
                    }
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            tracing::error!(%error, "cannot start the window");
            return;
        }
    };

    // Returns once the last window is closed.
    app.run_return(|_, _| {});

    if let Some(started) = server.lock().unwrap_or_else(|e| e.into_inner()).take()
        && let Some(runtime) = &runtime
        && let Err(error) = runtime.block_on(started.shutdown())
    {
        tracing::error!(error = %format!("{error:#}"), "server did not stop cleanly");
    }
    tracing::info!("kairos app stopped");
    drop(log);
    if let Some(runtime) = runtime {
        runtime.shutdown_timeout(Duration::from_secs(2));
    }
}

/// Opens the window on a local loading page (or the error page).
fn open_window(app: &tauri::App, failure: Option<&str>) -> tauri::Result<WebviewWindow> {
    let page = if failure.is_some() { "error.html" } else { "index.html" };
    let mut builder = WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App(page.into()))
        .title("Kairos")
        .inner_size(1200.0, 800.0)
        .min_inner_size(640.0, 480.0)
        // Without this WebView2 hands file drops to the app, and the page never sees them.
        .disable_drag_drop_handler();
    if let Some(message) = failure {
        builder = builder.initialization_script(error_script(message));
    }
    builder.build()
}

fn error_script(message: &str) -> String {
    let text = serde_json::Value::String(message.to_owned());
    format!("window.__KAIROS_ERROR__ = {text};")
}

fn show_error(window: &WebviewWindow, message: &str) {
    let text = serde_json::Value::String(format!("Kairos를 시작하지 못했습니다: {message}"));
    if let Err(error) = window.eval(format!("document.body.textContent = {text};")) {
        tracing::error!(%error, "cannot show the error");
    }
}

fn navigate(window: &WebviewWindow, url: &str) -> anyhow::Result<()> {
    window.navigate(Url::parse(url).context("bad server URL")?)?;
    Ok(())
}
