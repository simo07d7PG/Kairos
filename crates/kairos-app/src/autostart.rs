//! The "start with Windows" entry. It lives in the current user's `Run` key only.
//!
//! `tauri-plugin-autostart` (through `auto-launch`) tries `HKEY_LOCAL_MACHINE` first and falls
//! back to the user's key only when access is denied, so an elevated process would register
//! Kairos for every user of the machine. A personal app must not do that, and the entry must be
//! where `is_enabled` and the settings page look for it.

use std::io;

use windows_registry::CURRENT_USER;

use crate::startup_entry::{command_line, needs_refresh};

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

const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PATH_NOT_FOUND: i32 = 3;

/// Whether an OS error code means a missing key or value. `windows-registry` hands out HRESULTs
/// (`0x80070002`), and `io::Error::kind` only understands plain Win32 codes, so both forms are
/// compared here.
fn is_not_found_code(code: i32) -> bool {
    // HRESULT_FROM_WIN32 sets the failure bit and the Win32 facility (0x8007).
    let win32 = if (code as u32) >> 16 == 0x8007 { code & 0xffff } else { code };
    win32 == ERROR_FILE_NOT_FOUND || win32 == ERROR_PATH_NOT_FOUND
}

fn is_not_found(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error().is_some_and(is_not_found_code)
}

/// Treats a missing key or value as success.
fn missing_ok(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if is_not_found(&error) => Ok(()),
        other => other,
    }
}

fn current_command(args: &[&str]) -> io::Result<String> {
    let exe = std::env::current_exe()?;
    Ok(command_line(&exe.display().to_string(), args))
}

fn write_run(command: &str) -> io::Result<()> {
    CURRENT_USER
        .create(RUN_KEY)
        .and_then(|key| key.set_string(VALUE_NAME, command))
        .map_err(io_error)
}

/// The command in the user's `Run` entry, if there is one.
fn registered_command() -> io::Result<Option<String>> {
    match CURRENT_USER.open(RUN_KEY).and_then(|key| key.get_string(VALUE_NAME)) {
        Ok(command) => Ok(Some(command)),
        Err(error) => {
            let error = io_error(error);
            if is_not_found(&error) { Ok(None) } else { Err(error) }
        }
    }
}

/// What [`ensure`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Ensured {
    /// The entry already named this program.
    Unchanged,
    /// The entry was missing and has been created.
    Created,
    /// The entry named another path (the zip copy, an old install) and now names this one.
    Moved,
}

/// Makes sure the entry exists and names the running executable, without touching Task
/// Manager's on/off mark when the entry is already right (a user who switched it off there
/// keeps it off).
pub fn ensure(args: &[&str]) -> io::Result<Ensured> {
    let expected = current_command(args)?;
    let registered = registered_command()?;
    if !needs_refresh(registered.as_deref(), &expected) {
        return Ok(Ensured::Unchanged);
    }
    if registered.is_none() {
        enable(args)?;
        return Ok(Ensured::Created);
    }
    write_run(&expected)?;
    Ok(Ensured::Moved)
}

/// Registers the running executable with `args`. The path is quoted so a folder with
/// spaces still starts.
pub fn enable(args: &[&str]) -> io::Result<()> {
    write_run(&current_command(args)?)?;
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
            return if is_not_found(&error) { Ok(false) } else { Err(error) };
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
            if is_not_found(&error) { Ok(true) } else { Err(error) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_key_and_value_codes_are_not_errors() {
        assert!(is_not_found_code(2));
        assert!(is_not_found_code(3));
        // HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND) and (ERROR_PATH_NOT_FOUND).
        assert!(is_not_found_code(-2147024894));
        assert!(is_not_found_code(-2147024893));
        let error = io::Error::from_raw_os_error(-2147024894);
        assert!(missing_ok(Err(error)).is_ok());
    }

    #[test]
    fn other_codes_stay_errors() {
        // ERROR_ACCESS_DENIED, as a Win32 code and as an HRESULT, and E_FAIL.
        assert!(!is_not_found_code(5));
        assert!(!is_not_found_code(-2147024891));
        assert!(!is_not_found_code(-2147467259));
        assert!(missing_ok(Err(io::Error::from_raw_os_error(5))).is_err());
        assert!(missing_ok(Err(io::Error::other("boom"))).is_err());
    }
}
