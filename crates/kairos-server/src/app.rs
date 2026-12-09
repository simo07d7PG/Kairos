//! The desktop app's side of the server: what the app can do on this machine,
//! and the few things the page may ask it to do through the HTTP API.
//!
//! The app and the server share a process, so the app hands the server a
//! [`AppBridge`] when it starts the server. `kairos serve` has none, and the
//! endpoints that need one say so.

use kairos_core::Config;
use serde::{Deserialize, Serialize};

/// What the app can do here, and how the last attempt to set it up went.
/// Shown in the settings so a feature that is off says why.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AppInfo {
    /// `desktop` (the app's window) or `browser` (`kairos serve`).
    pub host: String,
    /// A tray icon with a menu exists.
    pub tray: bool,
    /// The app can register itself to start with the computer.
    pub autostart: bool,
    /// Registered right now (read back from the system).
    pub autostart_active: bool,
    #[cfg_attr(test, ts(optional = nullable))]
    pub autostart_error: Option<String>,
    /// The app can open the quick-entry window from a global shortcut.
    pub quick_entry: bool,
    /// The shortcut is registered right now.
    pub shortcut_active: bool,
    /// Why the shortcut could not be registered (taken by another program, unsupported).
    #[cfg_attr(test, ts(optional = nullable))]
    pub shortcut_error: Option<String>,
    /// The app shows notifications itself (toasts).
    pub native_notifications: bool,
    /// What clicking a notification does: `conversation`, `window` or `none`.
    pub notification_click: String,
    /// A banner shows while Claude controls the screen.
    pub screen_indicator: bool,
    /// The page may ask the app to quit.
    pub quit: bool,
    /// The window has no frame of its own: the page draws the title bar and its buttons and
    /// moves the window through `POST /api/app/window`.
    pub custom_frame: bool,
}

impl AppInfo {
    /// What a plain browser tab gets: nothing from the app.
    pub fn browser() -> Self {
        Self {
            host: "browser".to_owned(),
            notification_click: "none".to_owned(),
            ..Self::default()
        }
    }
}

/// What the page's own title bar asks of the window it is drawn in.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Minimize,
    /// Maximizes the window, or restores it when it is maximized.
    ToggleMaximize,
    /// Closes the window the way its own close button would (to the tray, when that is on).
    Close,
    /// Starts moving the window with the mouse; sent while the button is held down.
    Drag,
}

/// How the window is, after an action.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct WindowState {
    pub maximized: bool,
}

/// Where an update of the app stands.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// Not checked since the app started.
    #[default]
    Idle,
    Checking,
    /// The last check found nothing newer (or no release at all).
    UpToDate,
    /// A newer version can be installed.
    Available,
    Downloading,
    /// Downloaded and verified; the app is closing to hand over to the installer.
    Installing,
    /// The last check failed. `error` says why; the app tries again later.
    Error,
}

/// The app's own updates, for the settings' 정보 page.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpdateStatus {
    /// This build can update itself: the Windows app built with the key that verifies updates.
    pub supported: bool,
    pub state: UpdateState,
    /// The running version.
    pub current: String,
    /// The newer version, while one is known.
    pub latest: Option<String>,
    /// Its release notes as plain text, shortened.
    pub notes: Option<String>,
    /// Percent downloaded; null while the size is unknown or nothing downloads.
    pub progress: Option<u8>,
    /// When the last check ended (RFC 3339).
    pub checked_at: Option<String>,
    /// What went wrong last (Korean). Kept beside an update that is still available.
    pub error: Option<String>,
    /// `app.update_check`: checks by itself after starting and once a day.
    pub auto_check: bool,
}

impl UpdateStatus {
    /// What a build that cannot update itself reports.
    pub fn unsupported() -> Self {
        Self { current: kairos_core::VERSION.to_owned(), ..Self::default() }
    }
}

/// Why the app did not start a check or an install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateRefusal {
    /// This build cannot update itself.
    Unsupported,
    /// No newer version is known; a check comes first.
    NothingToInstall,
}

/// Implemented by the desktop app. Calls may block briefly; the server makes
/// them from a thread that may block, except [`AppBridge::info`], which must
/// be quick.
pub trait AppBridge: Send + Sync {
    fn info(&self) -> AppInfo;

    /// The settings were saved: register or remove the autostart entry, move
    /// the shortcut, and so on. The result shows in the next [`AppBridge::info`].
    fn apply_config(&self, config: &Config);

    /// Exit cleanly: running tasks stop and can be resumed later.
    fn quit(&self);

    /// Hide the quick-entry window (after a conversation was started, or on Esc).
    fn quick_close(&self);

    /// Keep the quick-entry window open while it is not focused, for example
    /// during a file dialog it opened. Lasts a short time at most.
    fn quick_hold(&self, hold: bool);

    /// Show a test notification the way a real one would be shown.
    fn test_notification(&self) -> Result<(), String>;

    /// Acts on the main window for the page's own title bar (`None`: only reads its state).
    /// An app that keeps the system's frame has nothing to do here.
    fn window(&self, _action: Option<WindowAction>) -> Result<WindowState, String> {
        Err("the window keeps the system's frame".to_owned())
    }

    /// Where the app's own update stands. Must be quick, like [`AppBridge::info`].
    fn update_status(&self) -> UpdateStatus {
        UpdateStatus::unsupported()
    }

    /// Starts looking for a newer version and returns at once. A check or a download already
    /// under way is left to run.
    fn check_update(&self) -> Result<(), UpdateRefusal> {
        Err(UpdateRefusal::Unsupported)
    }

    /// Starts downloading the newer version found by the last check and returns at once. Once
    /// the download is verified, the app quits the way [`AppBridge::quit`] does and hands over
    /// to the installer, which starts Kairos again. The server has already made sure no task is
    /// running.
    fn install_update(&self) -> Result<(), UpdateRefusal> {
        Err(UpdateRefusal::Unsupported)
    }
}
