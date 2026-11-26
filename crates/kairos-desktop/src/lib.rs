//! Desktop control: screen capture, mouse and keyboard input, UI
//! Automation, and user-activity detection.
//!
//! All OS-specific code lives in this crate. Windows is the only supported
//! target; other platforms compile to a stub so the rest of the workspace
//! builds and tests everywhere.

pub mod action;
pub mod geometry;

#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[cfg(not(windows))]
#[path = "unsupported.rs"]
mod platform;

use std::sync::Arc;

pub use action::Action;
use image::{RgbaImage, imageops::FilterType};

/// How far desktop control is available on the current platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// Desktop control works.
    Ready,
    /// The platform is supported but the implementation has not landed yet.
    Planned,
    /// Desktop control will not work on this platform.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DesktopError {
    #[error("desktop control is not available on this platform")]
    Unsupported,
    #[error("{0}")]
    Failed(String),
    /// The action asked for something the screen cannot do, e.g. a point
    /// outside the screenshot.
    #[error("{0}")]
    Invalid(String),
}

/// A PNG screenshot ready to send to Claude.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The control under a point, as UI Automation names it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Element {
    /// Its name (`보내기`, `Send`), trimmed; may be empty.
    pub name: String,
    /// Its control type (`Button`, `Hyperlink`, ...).
    pub control: String,
    /// Its automation id, when it has one.
    pub id: String,
}

/// Handle to the user's desktop. Methods block; call them from a blocking
/// thread.
pub trait Desktop: Send + Sync {
    /// Human-readable platform name.
    fn platform(&self) -> &'static str;

    /// Availability of desktop control.
    fn support(&self) -> Support;

    /// Captures the primary display, scaled for Claude.
    fn screenshot(&self) -> Result<Screenshot, DesktopError> {
        Err(DesktopError::Unsupported)
    }

    /// Captures a region (in screenshot pixels) at higher resolution.
    fn zoom(&self, _region: [i64; 4]) -> Result<Screenshot, DesktopError> {
        Err(DesktopError::Unsupported)
    }

    /// Performs a mouse or keyboard action, or reads the cursor position.
    /// Returns a short text result such as `OK`.
    fn perform(&self, _action: &Action) -> Result<String, DesktopError> {
        Err(DesktopError::Unsupported)
    }

    /// Describes the controls of the window in front, with positions in
    /// screenshot pixels.
    fn ui_elements(&self, _limit: usize) -> Result<String, DesktopError> {
        Err(DesktopError::Unsupported)
    }

    /// The control at a point (screenshot pixels), or under the cursor when `at` is `None`:
    /// what a click there would press. `None` when it cannot be read.
    fn element_at(&self, _at: Option<(i64, i64)>) -> Option<Element> {
        None
    }

    /// Title of the window in front.
    fn foreground_window(&self) -> Option<String> {
        None
    }

    /// Whether the user has used the mouse or keyboard since Kairos last
    /// did, within the last moment.
    fn user_active(&self) -> bool {
        false
    }

    /// Opens Windows voice typing (Win+H) for the focused text field of this
    /// process. It sends one key chord and records nothing. Refuses with
    /// [`DesktopError::Invalid`] when a window of another program is in front, so the
    /// panel never opens over somebody else's field.
    fn voice_typing(&self) -> Result<(), DesktopError> {
        Err(DesktopError::Unsupported)
    }

    /// Counts presses of the emergency stop shortcut (Ctrl+Alt+Esc) since
    /// the program started.
    fn stop_presses(&self) -> u64 {
        0
    }
}

/// Desktop handle for the platform this binary was built for.
pub fn current() -> Arc<dyn Desktop> {
    platform::shared()
}

/// Call once at startup, before any window or capture work. On Windows it
/// makes the process DPI aware so coordinates match physical pixels.
pub fn init_process() {
    platform::init_process();
}

/// Keeps a window of this process (`hwnd` is its handle) out of screenshots
/// and recordings, so Claude's own screenshots never show it, or lets it
/// appear again. Windows 10 2004 or later; elsewhere it reports `Unsupported`.
pub fn exclude_window_from_capture(hwnd: isize, exclude: bool) -> Result<(), DesktopError> {
    platform::exclude_window_from_capture(hwnd, exclude)
}

/// Whether the window is excluded from capture; `None` when that cannot be read.
pub fn window_excluded_from_capture(hwnd: isize) -> Option<bool> {
    platform::window_excluded_from_capture(hwnd)
}

/// How long the PC has had no keyboard or mouse input from anyone; `None` where the system
/// cannot tell. Kairos uses it to tell whether the owner is at the PC or away.
pub fn idle_time() -> Option<std::time::Duration> {
    platform::idle_time()
}

/// Scales a capture to `size` and encodes it as PNG.
pub fn encode(image: &RgbaImage, size: (u32, u32)) -> Result<Screenshot, DesktopError> {
    let resized = if image.dimensions() == size {
        image::DynamicImage::ImageRgba8(image.clone())
    } else {
        image::DynamicImage::ImageRgba8(image::imageops::resize(
            image,
            size.0,
            size.1,
            FilterType::Triangle,
        ))
    };
    let mut png = Vec::new();
    resized
        .to_rgb8()
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| DesktopError::Failed(format!("cannot encode the screenshot: {error}")))?;
    Ok(Screenshot { png, width: size.0, height: size.1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_exclusion_needs_windows() {
        if !cfg!(windows) {
            assert_eq!(exclude_window_from_capture(1, true), Err(DesktopError::Unsupported));
            assert_eq!(window_excluded_from_capture(1), None);
        }
    }

    #[test]
    fn support_matches_the_build_target() {
        let desktop = current();
        assert!(!desktop.platform().is_empty());
        if cfg!(windows) {
            assert_eq!(desktop.support(), Support::Ready);
        } else {
            assert_eq!(desktop.support(), Support::Unsupported);
            assert_eq!(desktop.screenshot(), Err(DesktopError::Unsupported));
            assert!(!desktop.user_active());
        }
    }

    #[test]
    fn encodes_scaled_png() {
        let image = RgbaImage::from_pixel(200, 100, image::Rgba([10, 20, 30, 255]));
        let shot = encode(&image, (100, 50)).expect("encode");
        assert_eq!((shot.width, shot.height), (100, 50));
        assert_eq!(&shot.png[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory(&shot.png).expect("decode");
        assert_eq!((decoded.width(), decoded.height()), (100, 50));
    }
}
