//! Desktop control: screen capture, mouse and keyboard input, UI automation,
//! and user-activity detection.
//!
//! All OS-specific code lives in this crate. Windows is the only supported
//! target; other platforms compile to a stub so the rest of the workspace
//! builds and tests everywhere. The implementation is planned for M3.

#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[cfg(not(windows))]
#[path = "unsupported.rs"]
mod platform;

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

/// Handle to the user's desktop.
pub trait Desktop: Send + Sync {
    /// Human-readable platform name.
    fn platform(&self) -> &'static str;

    /// Availability of desktop control.
    fn support(&self) -> Support;
}

/// Desktop handle for the platform this binary was built for.
pub fn current() -> Box<dyn Desktop> {
    Box::new(platform::PlatformDesktop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_matches_the_build_target() {
        let desktop = current();
        assert!(!desktop.platform().is_empty());
        if cfg!(windows) {
            assert_ne!(desktop.support(), Support::Unsupported);
        } else {
            assert_eq!(desktop.support(), Support::Unsupported);
        }
    }
}
