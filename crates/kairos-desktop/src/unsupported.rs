//! Stub backend for platforms without desktop control.

use std::sync::{Arc, OnceLock};

use crate::{Desktop, Support};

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
