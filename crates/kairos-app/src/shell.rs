//! The desktop app around the server: the windows (main, quick entry, the
//! screen-control banner), the tray, toasts, the global shortcut and the
//! autostart entry. One [`Shell`] lives for the whole run; the server talks
//! to it through [`AppBridge`], and the page asks it for things through the
//! HTTP API, so the page needs no Tauri access.

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context as _;
use kairos_core::Config;
use kairos_server::{
    Activity, AppBridge, AppInfo, AppState, Notable, UpdateRefusal, UpdateStatus, WindowAction,
    WindowState,
};
use tauri::{
    AppHandle, Manager, PhysicalPosition, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_global_shortcut::GlobalShortcutExt as _;
use tauri_plugin_notification::NotificationExt as _;

use crate::{
    tray::Tray,
    updater::{Handover, Updater},
};

pub const MAIN: &str = "main";
pub const QUICK: &str = "quick";
pub const INDICATOR: &str = "indicator";

const QUICK_SIZE: (f64, f64) = (640.0, 200.0);
const INDICATOR_SIZE: (f64, f64) = (470.0, 36.0);
/// A hold on the quick window (during a file dialog) never lasts longer than this.
const HOLD_MAX: Duration = Duration::from_secs(120);
/// Toasts remembered, to open the right conversation when one is clicked.
const TOAST_MEMORY: usize = 64;
/// File in the data folder that records the "still running" hint was shown.
const TRAY_NOTICE_FILE: &str = "tray-notice-shown";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct ShortcutState {
    registered: Option<String>,
    error: Option<String>,
}

#[derive(Default)]
struct QuickState {
    /// The window had the focus since it was last opened; a focus loss before
    /// that is the window system settling, not the user leaving.
    focused_once: bool,
    hold_until: Option<Instant>,
}

pub struct Shell {
    app: AppHandle,
    /// Where the page is served, with the access token; known once the server is up.
    url: OnceLock<String>,
    state: OnceLock<AppState>,
    data_dir: Option<PathBuf>,
    close_to_tray: AtomicBool,
    tray: Mutex<Option<Tray>>,
    /// The tray icon exists, so hiding the window cannot lose it.
    tray_ok: AtomicBool,
    quitting: AtomicBool,
    shortcut: Mutex<ShortcutState>,
    autostart_error: Mutex<Option<String>>,
    quick: Mutex<QuickState>,
    toasts: Mutex<VecDeque<(i32, String)>>,
    next_toast: AtomicI32,
    updates: Arc<Updater>,
}

/// Runs `work` on the thread that owns the windows and waits for its result.
fn on_main<T: Send + 'static>(
    app: &AppHandle,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = sender.send(work());
    })
    .ok()?;
    receiver.recv_timeout(Duration::from_secs(5)).ok()
}

impl Shell {
    /// `updates`: the updater plugin is registered. `handover`: the last run ended in an update.
    pub fn new(
        app: AppHandle,
        data_dir: Option<PathBuf>,
        updates: bool,
        handover: Option<Handover>,
    ) -> Self {
        let updates = Arc::new(Updater::new(app.clone(), updates, data_dir.as_deref(), handover));
        Self {
            app,
            url: OnceLock::new(),
            state: OnceLock::new(),
            data_dir,
            close_to_tray: AtomicBool::new(true),
            tray: Mutex::new(None),
            tray_ok: AtomicBool::new(false),
            quitting: AtomicBool::new(false),
            shortcut: Mutex::new(ShortcutState::default()),
            autostart_error: Mutex::new(None),
            quick: Mutex::new(QuickState::default()),
            toasts: Mutex::new(VecDeque::new()),
            next_toast: AtomicI32::new(1),
            updates,
        }
    }

    /// The app's own updates.
    pub fn updates(&self) -> &Arc<Updater> {
        &self.updates
    }

    /// Creates the tray icon. Without one the window stays on screen when closed.
    pub fn start_tray(self: &Arc<Self>) {
        match Tray::build(&self.app, self) {
            Ok(tray) => {
                *lock(&self.tray) = Some(tray);
                self.tray_ok.store(true, Ordering::Relaxed);
            }
            Err(error) => tracing::warn!(%error, "cannot create the tray icon"),
        }
    }

    pub fn tray_available(&self) -> bool {
        self.tray_ok.load(Ordering::Relaxed)
    }

    /// The server is up: remember where the page is, and follow what it reports.
    pub fn attach(self: &Arc<Self>, state: AppState, url: &str, activity: Arc<Activity>) {
        let _ = self.url.set(url.to_owned());
        let _ = self.state.set(state);
        self.listen(activity);
        self.updates.start();
    }

    pub fn server_ready(&self) -> bool {
        self.url.get().is_some()
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::Relaxed)
    }

    // ---- main window ----

    fn main_window(&self) -> Option<WebviewWindow> {
        self.app.get_webview_window(MAIN)
    }

    pub fn show_main(&self) {
        if let Some(window) = self.main_window() {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        self.tell_server_window(true);
    }

    fn hide_main(&self) {
        if let Some(window) = self.main_window() {
            let _ = window.hide();
        }
        self.tell_server_window(false);
    }

    fn tell_server_window(&self, shown: bool) {
        if let Some(state) = self.state.get() {
            state.tasks().activity().set_window_shown(shown);
        }
    }

    /// Runs a line of script in the main window's page. The page listens to
    /// `hashchange`, so no Tauri access is needed on its side.
    fn tell_page(&self, script: String) {
        if let Some(window) = self.main_window()
            && let Err(error) = window.eval(script)
        {
            tracing::warn!(%error, "cannot reach the page");
        }
    }

    pub fn new_conversation(&self) {
        self.show_main();
        // A changing value, so asking twice in a row still fires.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        self.tell_page(format!("window.location.hash = '#new={nonce}';"));
    }

    pub fn open_task(&self, id: &str) {
        self.show_main();
        let id = serde_json::Value::String(id.to_owned());
        self.tell_page(format!("window.location.hash = '#task=' + encodeURIComponent({id});"));
    }

    /// What the page's own title bar asks of the main window. Close goes through
    /// `close()`, which raises `CloseRequested`, so it hides to the tray exactly like the
    /// system's close button did.
    fn window_action(&self, action: Option<WindowAction>) -> Result<WindowState, String> {
        let window = self.main_window().ok_or("no main window")?;
        let done = match action {
            None => Ok(()),
            Some(WindowAction::Minimize) => window.minimize(),
            Some(WindowAction::ToggleMaximize) => {
                if window.is_maximized().unwrap_or(false) {
                    window.unmaximize()
                } else {
                    window.maximize()
                }
            }
            Some(WindowAction::Close) => window.close(),
            Some(WindowAction::Drag) => window.start_dragging(),
        };
        done.map_err(|error| error.to_string())?;
        Ok(WindowState { maximized: window.is_maximized().unwrap_or(false) })
    }

    /// Closing the main window hides it when a tray icon can bring it back.
    fn hides_on_close(&self) -> bool {
        self.tray_available()
            && self.close_to_tray.load(Ordering::Relaxed)
            && self.server_ready()
            && !self.is_quitting()
    }

    pub fn quit_now(&self) {
        self.quitting.store(true, Ordering::Relaxed);
        self.app.exit(0);
    }

    pub fn on_window_event(self: &Arc<Self>, label: &str, event: &WindowEvent) {
        match (label, event) {
            (MAIN, WindowEvent::CloseRequested { api, .. }) => {
                api.prevent_close();
                if self.hides_on_close() {
                    self.hide_main();
                    self.tray_notice_once();
                } else {
                    self.quit_now();
                }
            }
            (QUICK | INDICATOR, WindowEvent::CloseRequested { api, .. }) => {
                api.prevent_close();
                self.hide_window(label);
            }
            (QUICK, WindowEvent::Focused(true)) => lock(&self.quick).focused_once = true,
            (QUICK, WindowEvent::Focused(false)) => self.quick_lost_focus(),
            _ => {}
        }
    }

    fn hide_window(&self, label: &str) {
        if let Some(window) = self.app.get_webview_window(label) {
            let _ = window.hide();
        }
    }

    /// Tells the user once that closing the window did not quit Kairos.
    fn tray_notice_once(self: &Arc<Self>) {
        let Some(marker) = self.data_dir.as_ref().map(|dir| dir.join(TRAY_NOTICE_FILE)) else {
            return;
        };
        if marker.exists() {
            return;
        }
        if let Err(error) = std::fs::write(&marker, "shown") {
            tracing::warn!(%error, "cannot record the tray hint");
        }
        self.show_toast(
            None,
            "Kairos는 계속 켜져 있어요",
            "창을 닫아도 하던 일은 계속해요. 완전히 끝내시려면 트레이 아이콘의 '종료'를 눌러 주세요.",
        );
    }

    // ---- settings that live in this process ----

    /// Applies the settings the app owns: closing behavior, the autostart entry
    /// and the global shortcut. Failures are kept to show in the settings.
    pub fn apply_config(self: &Arc<Self>, config: &Config) {
        self.close_to_tray.store(config.app.close_to_tray, Ordering::Relaxed);
        self.updates.set_auto(config.app.update_check);
        self.apply_autostart(config.app.autostart);
        self.apply_shortcut(&config.app.quick_shortcut);
    }

    fn apply_autostart(&self, wanted: bool) {
        #[cfg(windows)]
        {
            let result = if wanted {
                // The entry follows the running program: after a move from the zip copy to
                // the installed one it is rewritten, otherwise it is left as it is.
                crate::autostart::ensure(&[crate::HIDDEN_ARG]).map(|done| {
                    if done == crate::autostart::Ensured::Moved {
                        tracing::info!("autostart entry updated to the running program");
                    }
                })
            } else {
                crate::autostart::disable()
            };
            let error = result.err().map(|error| {
                tracing::warn!(%error, wanted, "cannot change the autostart entry");
                format!("시작 프로그램 등록을 바꾸지 못했어요: {error}")
            });
            *lock(&self.autostart_error) = error;
        }
        #[cfg(not(windows))]
        let _ = wanted;
    }

    fn apply_shortcut(self: &Arc<Self>, text: &str) {
        let wanted = text.trim().to_owned();
        let shell = self.clone();
        // Hotkeys belong to the thread that runs the event loop.
        let done = on_main(&self.app, move || shell.register_shortcut(&wanted));
        if done.is_none() {
            lock(&self.shortcut).error = Some("단축키를 등록하지 못했어요 (시간 초과).".to_owned());
        }
    }

    fn register_shortcut(&self, wanted: &str) {
        let mut state = lock(&self.shortcut);
        if state.registered.as_deref() == Some(wanted) {
            return;
        }
        let shortcuts = self.app.global_shortcut();
        if let Some(old) = state.registered.take() {
            let _ = shortcuts.unregister(old.as_str());
        }
        state.error = None;
        if wanted.is_empty() {
            return;
        }
        match shortcuts.register(wanted) {
            Ok(()) => state.registered = Some(wanted.to_owned()),
            Err(error) => {
                tracing::warn!(%error, shortcut = wanted, "cannot register the quick-entry shortcut");
                state.error = Some(format!(
                    "{wanted} 단축키를 등록하지 못했어요. 다른 프로그램이 쓰고 있을 수 있으니 다른 조합을 골라 주세요."
                ));
            }
        }
    }

    // ---- quick entry ----

    pub fn open_quick(self: &Arc<Self>) {
        let Some(url) = self.url.get() else { return };
        let window = match self.app.get_webview_window(QUICK) {
            Some(window) => window,
            None => match self.build_quick(url) {
                Ok(window) => window,
                Err(error) => {
                    tracing::warn!(%error, "cannot open the quick-entry window");
                    return;
                }
            },
        };
        {
            let mut quick = lock(&self.quick);
            quick.focused_once = false;
            quick.hold_until = None;
        }
        let _ = window.center();
        let _ = window.show();
        let _ = window.set_focus();
        // A page that already ran starts over; a new one starts empty anyway.
        let _ = window.eval("window.dispatchEvent(new Event('kairos-quick-open'));");
    }

    fn build_quick(&self, url: &str) -> anyhow::Result<WebviewWindow> {
        let url = Url::parse(&format!("{url}&quick")).context("bad server URL")?;
        Ok(WebviewWindowBuilder::new(&self.app, QUICK, WebviewUrl::External(url))
            .title("Kairos 빠른 입력")
            .inner_size(QUICK_SIZE.0, QUICK_SIZE.1)
            .resizable(false)
            .minimizable(false)
            .maximizable(false)
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .center()
            .visible(false)
            // Files dropped on the window reach the page, as in the main window.
            .disable_drag_drop_handler()
            .build()?)
    }

    fn quick_lost_focus(&self) {
        {
            let quick = lock(&self.quick);
            let held = quick.hold_until.is_some_and(|until| Instant::now() < until);
            let dialog = self.state.get().is_some_and(AppState::folder_dialog_open);
            if !quick.focused_once || held || dialog {
                return;
            }
        }
        self.hide_window(QUICK);
    }

    // ---- toasts ----

    /// Shows a toast. `task` is the conversation a click should open.
    fn show_toast(&self, task: Option<&str>, title: &str, body: &str) {
        if !cfg!(windows) {
            tracing::debug!(title, "toasts are only shown on Windows");
            return;
        }
        let id = self.next_toast.fetch_add(1, Ordering::Relaxed);
        if let Some(task) = task {
            let mut toasts = lock(&self.toasts);
            toasts.push_back((id, task.to_owned()));
            while toasts.len() > TOAST_MEMORY {
                toasts.pop_front();
            }
        }
        let shown = self.app.notification().builder().id(id).title(title).body(body).show();
        match shown {
            Ok(()) => tracing::info!(id, "notification shown"),
            Err(error) => tracing::warn!(%error, "cannot show a notification"),
        }
    }

    pub fn toast(&self, notable: &Notable) {
        let label = match notable.kind.as_str() {
            "approval" => "승인 필요",
            "question" => "질문",
            "finished" => "완료",
            "failed" => "실패",
            "proactive" => "약속",
            _ => "알림",
        };
        let title = format!("{label} · {}", notable.title);
        self.show_toast(Some(&notable.task_id), &title, &notable.text);
    }

    /// A click on a toast: that conversation opens in the main window, or the window itself.
    pub fn toast_clicked(&self, id: Option<i32>) {
        let task = id.and_then(|id| {
            lock(&self.toasts).iter().find(|(known, _)| *known == id).map(|(_, task)| task.clone())
        });
        match task {
            Some(task) => self.open_task(&task),
            None => self.show_main(),
        }
    }

    // ---- screen-control banner ----

    /// Shows or hides the banner. It is shown only after the window is
    /// excluded from screen capture, so Claude's screenshots never contain it.
    pub fn set_indicator(&self, show: bool) {
        if !cfg!(windows) {
            return;
        }
        if !show {
            self.hide_window(INDICATOR);
            return;
        }
        let window = match self.app.get_webview_window(INDICATOR) {
            Some(window) => window,
            None => match self.build_indicator() {
                Ok(window) => window,
                Err(error) => {
                    tracing::warn!(%error, "cannot create the screen-control banner");
                    return;
                }
            },
        };
        let Some(hwnd) = native_handle(&window) else {
            tracing::warn!("the screen-control banner has no window handle; not shown");
            return;
        };
        if let Err(error) = kairos_desktop::exclude_window_from_capture(hwnd, true) {
            tracing::warn!(%error, "cannot hide the banner from screen capture; not shown");
            return;
        }
        if kairos_desktop::window_excluded_from_capture(hwnd) != Some(true) {
            tracing::warn!("the banner is not excluded from screen capture; not shown");
            return;
        }
        let _ = window.set_ignore_cursor_events(true);
        self.place_indicator(&window);
        let _ = window.show();
        tracing::info!("screen-control banner shown, excluded from screen capture");
    }

    fn build_indicator(&self) -> tauri::Result<WebviewWindow> {
        WebviewWindowBuilder::new(&self.app, INDICATOR, WebviewUrl::App("indicator.html".into()))
            .title("Kairos 화면 조작 표시")
            .inner_size(INDICATOR_SIZE.0, INDICATOR_SIZE.1)
            .resizable(false)
            .minimizable(false)
            .maximizable(false)
            .decorations(false)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            // Taking the focus would pull it away from the program Claude is working in.
            .focusable(false)
            .focused(false)
            .visible(false)
            .build()
    }

    /// Top center of the primary monitor.
    fn place_indicator(&self, window: &WebviewWindow) {
        let Ok(Some(monitor)) = self.app.primary_monitor() else { return };
        let Ok(size) = window.outer_size() else { return };
        let area = monitor.size();
        let x = monitor.position().x + (area.width as i32 - size.width as i32) / 2;
        let _ = window.set_position(PhysicalPosition::new(x, monitor.position().y));
    }

    // ---- following the server ----

    fn listen(self: &Arc<Self>, activity: Arc<Activity>) {
        let mut events = activity.subscribe();
        let shell = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(notable) if notable.show => shell.toast(&notable),
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let mut counts = activity.counts();
        let shell = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let current = *counts.borrow_and_update();
                if let Some(tray) = lock(&shell.tray).as_ref() {
                    tray.show(current);
                }
                if counts.changed().await.is_err() {
                    break;
                }
            }
        });

        let mut screen = activity.screen_in_use();
        let shell = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let active = *screen.borrow_and_update();
                shell.set_indicator(active);
                if screen.changed().await.is_err() {
                    break;
                }
            }
        });
    }

    /// For the launch check on the CI runner: shows the banner for a while
    /// without Claude using the screen, through the same code.
    pub fn selftest_indicator(self: &Arc<Self>) {
        let shell = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            shell.set_indicator(true);
            tokio::time::sleep(Duration::from_secs(25)).await;
            shell.set_indicator(false);
        });
    }
}

#[cfg(windows)]
fn native_handle(window: &WebviewWindow) -> Option<isize> {
    window.hwnd().ok().map(|hwnd| hwnd.0 as isize)
}

#[cfg(not(windows))]
fn native_handle(_window: &WebviewWindow) -> Option<isize> {
    None
}

#[cfg(windows)]
fn autostart_active() -> bool {
    crate::autostart::is_enabled().unwrap_or_else(|error| {
        tracing::warn!(%error, "cannot read the autostart entry");
        false
    })
}

#[cfg(not(windows))]
fn autostart_active() -> bool {
    false
}

/// What the server sees of the app.
pub struct Bridge(pub Arc<Shell>);

impl AppBridge for Bridge {
    fn info(&self) -> AppInfo {
        let shell = &self.0;
        let shortcut = lock(&shell.shortcut);
        let on_windows = cfg!(windows);
        AppInfo {
            host: "desktop".to_owned(),
            tray: shell.tray_available(),
            autostart: on_windows,
            autostart_active: autostart_active(),
            autostart_error: lock(&shell.autostart_error).clone(),
            quick_entry: true,
            shortcut_active: shortcut.registered.is_some(),
            shortcut_error: shortcut.error.clone(),
            native_notifications: on_windows,
            // A click is reported only while the toast is on screen; after that
            // Windows may bring up nothing at all.
            notification_click: if on_windows { "conversation" } else { "none" }.to_owned(),
            screen_indicator: on_windows,
            quit: true,
            custom_frame: crate::CUSTOM_FRAME,
        }
    }

    fn apply_config(&self, config: &Config) {
        self.0.apply_config(config);
    }

    fn quit(&self) {
        let shell = self.0.clone();
        // The HTTP answer goes out first.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            shell.quit_now();
        });
    }

    fn quick_close(&self) {
        self.0.hide_window(QUICK);
    }

    fn quick_hold(&self, hold: bool) {
        let shell = &self.0;
        lock(&shell.quick).hold_until = hold.then(|| Instant::now() + HOLD_MAX);
        if !hold
            && let Some(window) = shell.app.get_webview_window(QUICK)
            && window.is_visible().unwrap_or(false)
        {
            let _ = window.set_focus();
        }
    }

    fn test_notification(&self) -> Result<(), String> {
        if !cfg!(windows) {
            return Err("toasts are only shown on Windows".to_owned());
        }
        self.0.show_toast(None, "Kairos 알림 시험", "알림은 이렇게 보여요.");
        Ok(())
    }

    fn window(&self, action: Option<WindowAction>) -> Result<WindowState, String> {
        if !crate::CUSTOM_FRAME {
            return Err("the window keeps the system's frame".to_owned());
        }
        self.0.window_action(action)
    }

    fn update_status(&self) -> UpdateStatus {
        self.0.updates.status()
    }

    fn check_update(&self) -> Result<(), UpdateRefusal> {
        self.0.updates.check()
    }

    fn install_update(&self) -> Result<(), UpdateRefusal> {
        let shell = self.0.clone();
        // Once the download is verified the app quits as the quit endpoint would; `main` then
        // stops the server and starts the installer.
        self.0.updates.install(move || shell.quit_now())
    }
}
