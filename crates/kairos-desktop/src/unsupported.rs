//! Stub backend for platforms without desktop control.

use crate::{Desktop, Support};

pub(crate) struct PlatformDesktop;

impl Desktop for PlatformDesktop {
    fn platform(&self) -> &'static str {
        std::env::consts::OS
    }

    fn support(&self) -> Support {
        Support::Unsupported
    }
}
