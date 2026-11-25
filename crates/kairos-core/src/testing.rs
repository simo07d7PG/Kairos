//! Shared pieces for tests in this and other crates. Enabled with the `testing` feature.

use chrono::{DateTime, FixedOffset};

use crate::{clock::Clock, toolbox::Toolbox};

/// The moment tests run at unless they set their own clock.
pub const MOMENT: &str = "2026-11-25T14:32:10+09:00";

/// A clock that stays at [`MOMENT`]. On the system clock a new clock note joins the
/// conversation whenever the minute changes, so a test that counts or indexes messages
/// would fail whenever the minute rolls over between two of its requests.
pub fn clock() -> Clock {
    Clock::Fixed(DateTime::<FixedOffset>::parse_from_rfc3339(MOMENT).expect("MOMENT is valid"))
}

/// The toolbox tests start from instead of `Toolbox::default()`: the shell and the file
/// editor only, on the fixed [`clock`].
pub fn toolbox() -> Toolbox {
    Toolbox { clock: clock(), ..Toolbox::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_toolbox_does_not_follow_the_system_clock() {
        let Clock::Fixed(time) = toolbox().clock else { panic!("the system clock") };
        assert_eq!(time.to_rfc3339(), MOMENT);
        assert_eq!(toolbox().clock.now(), clock().now());
    }
}
