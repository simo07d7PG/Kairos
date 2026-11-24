//! Things only this PC can do for the window: pick a folder in the system
//! dialog, and open a file or folder in the desktop. The page has no access
//! to either, so the server does them on request.
//!
//! Both sit behind traits so tests can replace them.

use std::path::{Path, PathBuf};

/// Chooses a folder with a native dialog.
pub trait FolderPicker: Send + Sync {
    /// Whether this PC can show the dialog at all.
    fn available(&self) -> bool;

    /// Blocks until the user chooses a folder (`Some`) or cancels (`None`).
    fn pick(&self, start: Option<&Path>) -> Result<Option<PathBuf>, String>;
}

/// Opens things in the desktop's default programs.
pub trait Opener: Send + Sync {
    /// Opens a file with its default app, or a folder in the file manager.
    fn open(&self, path: &Path) -> Result<(), String>;

    /// Shows the file selected in the file manager.
    fn reveal(&self, path: &Path) -> Result<(), String>;
}

/// Why voice typing could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DictationError {
    /// Another program's window is in front.
    NotFocused,
    /// Anything else, for the log.
    Failed(String),
}

/// Opens the system's voice typing for the focused text field. Kairos handles no
/// audio; it only presses the key chord that Windows documents for it.
pub trait Dictation: Send + Sync {
    /// Whether this PC can open voice typing at all.
    fn available(&self) -> bool;

    /// Opens voice typing. Blocks briefly.
    fn start(&self) -> Result<(), DictationError>;
}

/// Windows voice typing (Win+H) through `kairos-desktop`; unavailable elsewhere.
pub struct SystemDictation;

impl Dictation for SystemDictation {
    fn available(&self) -> bool {
        cfg!(windows)
    }

    fn start(&self) -> Result<(), DictationError> {
        use kairos_desktop::DesktopError;
        match kairos_desktop::current().voice_typing() {
            Ok(()) => Ok(()),
            Err(DesktopError::Invalid(_)) => Err(DictationError::NotFocused),
            Err(other) => Err(DictationError::Failed(other.to_string())),
        }
    }
}

/// The system folder dialog on Windows; unavailable elsewhere, where the
/// server usually has no desktop to show it on.
pub struct SystemFolderPicker;

impl FolderPicker for SystemFolderPicker {
    fn available(&self) -> bool {
        cfg!(windows)
    }

    #[cfg(windows)]
    fn pick(&self, start: Option<&Path>) -> Result<Option<PathBuf>, String> {
        let mut dialog = rfd::FileDialog::new().set_title("작업 폴더 선택");
        if let Some(start) = start.filter(|dir| dir.is_dir()) {
            dialog = dialog.set_directory(start);
        }
        Ok(dialog.pick_folder())
    }

    #[cfg(not(windows))]
    fn pick(&self, _start: Option<&Path>) -> Result<Option<PathBuf>, String> {
        Err("이 PC에서는 폴더 선택 창을 쓸 수 없습니다.".to_owned())
    }
}

/// Opens web addresses in the default browser.
pub struct SystemBrowser;

impl kairos_tools::mcp::oauth::BrowserOpener for SystemBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        // Only web addresses: this is for sign-in pages, not for starting programs.
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err("not a web address".to_owned());
        }
        launch(&mut command_url(url))
    }
}

#[cfg(windows)]
fn command_url(url: &str) -> std::process::Command {
    // The address is one argument; no shell sees it.
    let mut command = std::process::Command::new("rundll32.exe");
    command.arg("url.dll,FileProtocolHandler").arg(url);
    command
}

#[cfg(target_os = "macos")]
fn command_url(url: &str) -> std::process::Command {
    let mut command = std::process::Command::new("open");
    command.arg(url);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn command_url(url: &str) -> std::process::Command {
    let mut command = std::process::Command::new("xdg-open");
    command.arg(url);
    command
}

/// Opens through the desktop shell. Paths are passed as arguments, never
/// joined into a command line for a shell to interpret.
pub struct SystemOpener;

impl Opener for SystemOpener {
    fn open(&self, path: &Path) -> Result<(), String> {
        launch(&mut command_open(path))
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        launch(&mut command_reveal(path))
    }
}

fn launch(command: &mut std::process::Command) -> Result<(), String> {
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        // Explorer reports failure through its exit code even when it worked, so it is not awaited.
        .map(drop)
        .map_err(|error| format!("{}: {error}", command.get_program().to_string_lossy()))
}

#[cfg(windows)]
fn command_open(path: &Path) -> std::process::Command {
    // Explorer takes the path as one argument and opens it as a double-click would.
    let mut command = std::process::Command::new("explorer.exe");
    command.arg(path);
    command
}

#[cfg(windows)]
fn command_reveal(path: &Path) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("explorer.exe");
    // `/select,` and the quoted path must form one argument; a Windows path cannot contain `"`.
    command.raw_arg(format!("/select,\"{}\"", path.display()));
    command
}

#[cfg(target_os = "macos")]
fn command_open(path: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("open");
    command.arg(path);
    command
}

#[cfg(target_os = "macos")]
fn command_reveal(path: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("open");
    command.arg("-R").arg(path);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn command_open(path: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("xdg-open");
    command.arg(path);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn command_reveal(path: &Path) -> std::process::Command {
    // Most Linux file managers cannot select a file, so show its folder.
    let target = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    command_open(target)
}

/// Extensions that run code when opened. A result file with one of these is
/// shown in its folder instead of being launched.
const PROGRAM_EXTENSIONS: &[&str] = &[
    "exe", "com", "scr", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh",
    "msi", "msp", "lnk", "url", "hta", "cpl", "reg", "jar", "dll", "sh", "desktop", "appimage",
    "app", "command", "pif", "gadget", "inf", "scf",
];

/// Whether opening this file could start a program.
pub fn runs_code(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| PROGRAM_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_recognized_by_extension() {
        for name in ["a.exe", "A.BAT", "x.ps1", "t.lnk", "run.sh"] {
            assert!(runs_code(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "b.pdf", "c.xlsx", "noext", "exe"] {
            assert!(!runs_code(Path::new(name)), "{name}");
        }
    }
}
