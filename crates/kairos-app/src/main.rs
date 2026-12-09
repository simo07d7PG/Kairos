//! Kairos desktop app: runs the server inside this process and shows its
//! web UI in one window.
//!
//! The window loads the server over `http://127.0.0.1` with the access token
//! in the link, as a browser would. The token is made at launch and kept only
//! in memory (and in that link): no file holds it. The page is an external origin, and no
//! capability grants it Tauri APIs, so it can only use the HTTP API. What the
//! page needs from the app (quit, closing the quick-entry window, the buttons of its own
//! title bar) goes through token-protected endpoints that call into [`shell::Shell`].
//!
//! On Windows the main window has no system frame: the page draws the title bar, and an
//! initialization script tells it to. Resizing, snapping and the shadow stay with Windows.
//!
//! An update the owner chose to install starts only after the clean exit below (see
//! [`updater`]): the event loop has ended and the server has stopped, then the installer runs
//! and this process ends so it can replace the program files.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod autostart;
mod shell;
mod startup_entry;
#[cfg(windows)]
mod toast_identity;
mod tray;
mod updater;

use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::Context;
use kairos_core::{config, logging};
use kairos_server::{Listen, Server};
use shell::{Bridge, MAIN, Shell};
use tauri::{Manager, RunEvent, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::ShortcutState;
use tauri_plugin_notification::NotificationExt;

/// Fixed so the page keeps its origin, and with it the saved UI state, between launches.
/// `kairos serve` uses 7878.
const APP_PORT: u16 = 47_831;
/// Start without showing the window (used for the autostart entry).
const HIDDEN_ARG: &str = "--hidden";
/// Set to show the screen-control banner without Claude using the screen
/// (the CI launch check uses it).
const SELFTEST_INDICATOR_ENV: &str = "KAIROS_SELFTEST_INDICATOR";
/// How long quitting waits for the server to stop before the app exits anyway. The server
/// stops in milliseconds; this only keeps a fault there from leaving a hidden process behind.
const SERVER_STOP_LIMIT: Duration = Duration::from_secs(5);
/// The main window drops the system frame and the page draws its own title bar.
/// Elsewhere the system's frame looks right and stays.
pub(crate) const CUSTOM_FRAME: bool = cfg!(windows);
/// Read by the page before it renders, so the title bar is there from the first frame.
const FRAME_SCRIPT: &str = "window.__KAIROS_FRAME__ = \"custom\";";

type SharedServer = Arc<Mutex<Option<Server>>>;

fn main() {
    kairos_desktop::init_process();
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            // Nothing can be shown without a runtime; the error page needs none, so go on.
            run_app(None, Err(format!("비동기 런타임을 시작하지 못했어요: {error}")));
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
    dirs.ensure().map_err(|error| format!("데이터 폴더를 만들지 못했어요: {error}"))?;
    let log = logging::init(logging::LogOptions {
        // The updater plugin logs "no release yet" (a 404) as an error; the app logs what each
        // check came to itself.
        filter: std::env::var(logging::LOG_ENV)
            .ok()
            .or_else(|| Some("info,tauri_plugin_updater=off".to_owned())),
        verbose: false,
        log_dir: Some(dirs.logs),
    })
    .map_err(|error| format!("{error:#}"))?;
    tracing::info!(version = kairos_core::VERSION, "starting kairos app");
    Ok(Boot { config_file: loaded.file_path(), config: loaded.config, log })
}

fn hidden_requested(args: &[String]) -> bool {
    args.iter().any(|arg| arg == HIDDEN_ARG)
}

fn run_app(runtime: Option<tokio::runtime::Runtime>, boot: Result<Boot, String>) {
    let server: SharedServer = Arc::default();
    let (config, config_file, log, failure) = match boot {
        Ok(Boot { config, config_file, log }) => (Some(config), config_file, Some(log), None),
        Err(message) => (None, None, None, Some(message)),
    };

    let setup_server = server.clone();
    let handle = runtime.as_ref().map(|runtime| runtime.handle().clone());
    let shell_cell: Arc<OnceLock<Arc<Shell>>> = Arc::default();
    let setup_cell = shell_cell.clone();
    let shortcut_cell = shell_cell.clone();
    let single_cell = shell_cell.clone();
    let exit_cell = shell_cell.clone();
    // After an update the installer starts Kairos with the arguments it had, `--hidden` from the
    // autostart entry included; the owner asked for the update from the window, so it shows.
    let handover =
        config.as_ref().and_then(|config| updater::take_handover(&config.data_dirs().root));
    let hidden = hidden_requested(&std::env::args().collect::<Vec<_>>()) && handover.is_none();
    let mut context = tauri::generate_context!();
    let update_plugin = updater::plugin(&mut context);
    let updates = update_plugin.is_some();
    let mut builder = tauri::Builder::default();
    if let Some(plugin) = update_plugin {
        builder = builder.plugin(plugin);
    }
    let app = builder
        // A second instance would restart the shared data directory's tasks; it brings
        // the existing window forward instead, even when that window was hidden.
        .plugin(tauri_plugin_single_instance::init(move |app, args, _cwd| {
            if hidden_requested(&args) {
                return; // Another autostart entry; nothing to show.
            }
            match single_cell.get() {
                Some(shell) => shell.show_main(),
                None => {
                    if let Some(window) = app.get_webview_window(MAIN) {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |_app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed
                        && let Some(shell) = shortcut_cell.get()
                    {
                        let shell = shell.clone();
                        tauri::async_runtime::spawn_blocking(move || shell.open_quick());
                    }
                })
                .build(),
        )
        .setup(move |app| {
            let data_dir = config.as_ref().map(|config| config.data_dirs().root);
            let shell = Arc::new(Shell::new(app.handle().clone(), data_dir, updates, handover));
            let _ = setup_cell.set(shell.clone());

            #[cfg(windows)]
            toast_identity::register(&app.config().identifier, "Kairos");
            // Clicking a toast opens its conversation (while the toast is on screen).
            let clicks = shell.clone();
            if let Err(error) = app.notification().on_action(move |performed| {
                if performed.action_id() == "tap" {
                    clicks.toast_clicked(performed.notification().map(|n| n.id()));
                }
            }) {
                tracing::warn!(%error, "cannot listen for notification clicks");
            }

            shell.start_tray();
            // Without a tray icon a hidden window could not be brought back.
            let show_window = !hidden || !shell.tray_available() || failure.is_some();
            let window = open_window(app, failure.as_deref(), show_window)?;
            if let Some(config) = &config {
                shell.apply_config(config);
            }
            if let (Some(config), Some(handle)) = (config, handle) {
                let bridge: Arc<dyn kairos_server::AppBridge> = Arc::new(Bridge(shell.clone()));
                handle.spawn(async move {
                    kairos_core::catalog::spawn_refresh(&config);
                    let listen = Listen::PreferredLocalPort(APP_PORT);
                    match kairos_server::start_with(
                        &config,
                        config_file,
                        listen,
                        kairos_server::Access::InMemory,
                        Some(bridge),
                    )
                    .await
                    {
                        Ok(started) => {
                            let url = started.url().to_owned();
                            shell.attach(started.state().clone(), &url, started.activity().clone());
                            if std::env::var_os(SELFTEST_INDICATOR_ENV).is_some() {
                                shell.selftest_indicator();
                            }
                            *setup_server.lock().unwrap_or_else(|e| e.into_inner()) = Some(started);
                            if let Err(error) = navigate(&window, &url) {
                                tracing::error!(%error, "cannot open the UI");
                                keep_system_frame(&window);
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
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            tracing::error!(%error, "cannot start the window");
            return;
        }
    };

    // Returns when the app exits: the tray's quit, the quit endpoint, or the
    // main window closed with "close to tray" off.
    app.run_return(move |_app, event| match event {
        RunEvent::WindowEvent { label, event, .. } => {
            if let Some(shell) = shell_cell.get() {
                shell.on_window_event(&label, &event);
            }
        }
        // Hidden windows keep the app alive; only an explicit quit ends it.
        RunEvent::ExitRequested { api, code: None, .. }
            if shell_cell.get().is_some_and(|shell| !shell.is_quitting()) =>
        {
            api.prevent_exit();
        }
        _ => {}
    });

    if let Some(started) = server.lock().unwrap_or_else(|e| e.into_inner()).take()
        && let Some(runtime) = &runtime
    {
        tracing::info!("stopping the server");
        match block_on_within(runtime, SERVER_STOP_LIMIT, started.shutdown()) {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                tracing::error!(error = %format!("{error:#}"), "server did not stop cleanly");
            }
            None => tracing::error!(
                seconds = SERVER_STOP_LIMIT.as_secs(),
                "server did not stop in time; exiting anyway"
            ),
        }
    }
    let update = exit_cell.get().and_then(|shell| shell.updates().take_ready());
    tracing::info!("kairos app stopped");
    if let Some(update) = &update {
        tracing::info!(version = update.version(), "starting the installer");
    }
    // Starting the installer ends the process without running destructors: the log is flushed
    // and the runtime stopped first.
    drop(log);
    if let Some(runtime) = runtime {
        runtime.shutdown_timeout(Duration::from_secs(2));
    }
    if let Some(update) = update {
        update.install();
    }
}

/// Runs `future` on `runtime` for at most `limit`; `None` when it did not finish in time.
fn block_on_within<F: Future>(
    runtime: &tokio::runtime::Runtime,
    limit: Duration,
    future: F,
) -> Option<F::Output> {
    runtime.block_on(async { tokio::time::timeout(limit, future).await.ok() })
}

/// Opens the window on a local loading page (or the error page).
fn open_window(
    app: &tauri::App,
    failure: Option<&str>,
    visible: bool,
) -> tauri::Result<WebviewWindow> {
    let page = if failure.is_some() { "error.html" } else { "index.html" };
    let mut builder = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App(page.into()))
        .title("Kairos")
        .inner_size(1200.0, 800.0)
        .min_inner_size(640.0, 480.0)
        .visible(visible)
        // Without this WebView2 hands file drops to the app, and the page never sees them.
        .disable_drag_drop_handler();
    match failure {
        // The error page keeps the system frame: it has no buttons of its own.
        Some(message) => builder = builder.initialization_script(error_script(message)),
        None if CUSTOM_FRAME => {
            builder = builder.decorations(false).shadow(true).initialization_script(FRAME_SCRIPT);
        }
        None => {}
    }
    builder.build()
}

fn error_script(message: &str) -> String {
    let text = serde_json::Value::String(message.to_owned());
    format!("window.__KAIROS_ERROR__ = {text};")
}

fn show_error(window: &WebviewWindow, message: &str) {
    keep_system_frame(window);
    let text = serde_json::Value::String(format!("Kairos를 시작하지 못했어요: {message}"));
    if let Err(error) = window.eval(format!("document.body.textContent = {text};")) {
        tracing::error!(%error, "cannot show the error");
    }
}

/// The loading page has no title bar of its own; when the UI will not come, the window
/// gets the system's frame back so it can still be moved and closed.
fn keep_system_frame(window: &WebviewWindow) {
    if CUSTOM_FRAME && let Err(error) = window.set_decorations(true) {
        tracing::warn!(%error, "cannot restore the window frame");
    }
}

fn navigate(window: &WebviewWindow, url: &str) -> anyhow::Result<()> {
    window.navigate(Url::parse(url).context("bad server URL")?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hidden_flag_is_found_among_the_arguments() {
        let args = |list: &[&str]| list.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert!(hidden_requested(&args(&["Kairos.exe", "--hidden"])));
        assert!(!hidden_requested(&args(&["Kairos.exe"])));
        assert!(!hidden_requested(&args(&["Kairos.exe", "--hidden-not"])));
    }

    #[test]
    fn a_stop_that_never_ends_is_given_up_after_the_limit() {
        let runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let started = std::time::Instant::now();
        let never = std::future::pending::<()>();
        assert_eq!(block_on_within(&runtime, Duration::from_millis(50), never), None);
        assert!(started.elapsed() < SERVER_STOP_LIMIT);
        assert_eq!(block_on_within(&runtime, SERVER_STOP_LIMIT, async { 7 }), Some(7));
    }
}
