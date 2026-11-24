//! The "start with Windows" entry. It lives in the current user's `Run` key only.
//!
//! `tauri-plugin-autostart` (through `auto-launch`) tries `HKEY_LOCAL_MACHINE` first and falls
//! back to the user's key only when access is denied, so an elevated process would register
//! Kairos for every user of the machine. A personal app must not do that, and the entry must be
//! where `is_enabled` and the settings page look for it.

use std::io;

use windows_registry::CURRENT_USER;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Task Manager's "Startup apps" switch; the same value name as in the `Run` key.
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "Kairos";
/// The "enabled" marker Task Manager writes: 02 followed by zeros (a timestamp when disabled).
const APPROVED_ENABLED: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

fn io_error(error: impl Into<io::Error>) -> io::Error {
    error.into()
}

/// Treats a missing key or value as success.
fn missing_ok(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Registers the running executable with `args`. The path is quoted so a folder with
/// spaces still starts.
pub fn enable(args: &[&str]) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut command = format!("\"{}\"", exe.display());
    for arg in args {
        command.push(' ');
        command.push_str(arg);
    }
    CURRENT_USER
        .create(RUN_KEY)
        .and_then(|key| key.set_string(VALUE_NAME, &command))
        .map_err(io_error)?;
    // Clears a "disabled" mark left by Task Manager, which would silence the entry.
    CURRENT_USER
        .create(APPROVED_KEY)
        .and_then(|key| key.set_bytes(VALUE_NAME, windows_registry::Type::Bytes, &APPROVED_ENABLED))
        .map_err(io_error)
}

pub fn disable() -> io::Result<()> {
    let run = CURRENT_USER
        .options()
        .write()
        .open(RUN_KEY)
        .and_then(|key| key.remove_value(VALUE_NAME))
        .map_err(io_error);
    let approved = CURRENT_USER
        .options()
        .write()
        .open(APPROVED_KEY)
        .and_then(|key| key.remove_value(VALUE_NAME))
        .map_err(io_error);
    missing_ok(run)?;
    missing_ok(approved)
}

/// Whether the entry exists and Task Manager has not switched it off.
pub fn is_enabled() -> io::Result<bool> {
    let registered = match CURRENT_USER.open(RUN_KEY).and_then(|key| key.get_string(VALUE_NAME)) {
        Ok(_) => true,
        Err(error) => {
            let error = io_error(error);
            return if error.kind() == io::ErrorKind::NotFound { Ok(false) } else { Err(error) };
        }
    };
    if !registered {
        return Ok(false);
    }
    match CURRENT_USER.open(APPROVED_KEY).and_then(|key| key.get_value(VALUE_NAME)) {
        // Disabled in Task Manager: the last eight bytes hold the time it was switched off.
        Ok(value) => Ok(value.len() < 8 || value.iter().rev().take(8).all(|byte| *byte == 0)),
        Err(error) => {
            let error = io_error(error);
            if error.kind() == io::ErrorKind::NotFound { Ok(true) } else { Err(error) }
        }
    }
}
