//! Windows desktop backend. Capture, input, and UI Automation arrive in M3.

use crate::{Desktop, Support};

pub(crate) struct PlatformDesktop;

impl Desktop for PlatformDesktop {
    fn platform(&self) -> &'static str {
        "Windows"
    }

    fn support(&self) -> Support {
        Support::Planned
    }
}
