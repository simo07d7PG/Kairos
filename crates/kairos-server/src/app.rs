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
}
