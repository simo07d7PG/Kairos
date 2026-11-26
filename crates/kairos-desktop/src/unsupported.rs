//! Stub backend for platforms without desktop control.

use std::sync::{Arc, OnceLock};

use crate::{Desktop, DesktopError, Support};

struct PlatformDesktop;

impl Desktop for PlatformDesktop {
    fn platform(&self) -> &'static str {
        std::env::consts::OS
    }

    fn support(&self) -> Support {
        Support::Unsupported
    }
}

pub(crate) fn shared() -> Arc<dyn Desktop> {
    static DESKTOP: OnceLock<Arc<dyn Desktop>> = OnceLock::new();
    DESKTOP.get_or_init(|| Arc::new(PlatformDesktop)).clone()
}

pub(crate) fn init_process() {}

pub(crate) fn exclude_window_from_capture(
    _hwnd: isize,
    _exclude: bool,
) -> Result<(), DesktopError> {
    Err(DesktopError::Unsupported)
}

pub(crate) fn window_excluded_from_capture(_hwnd: isize) -> Option<bool> {
    None
}

pub(crate) fn idle_time() -> Option<std::time::Duration> {
    None
}
