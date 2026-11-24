//! Kairos's own state, which the tools it runs must not reach unnoticed: the
//! data folder (rules, schedules, watchers, backlog, memory, skills, their
//! histories, the usage ledger, the access token), the config file, and the
//! server's own loopback address.
//!
//! A command is flagged when its text names one of these places in any of
//! the usual spellings: absolute paths (Windows, Unix, WSL `/mnt/c/...`),
//! `~`, `%LOCALAPPDATA%`, `$env:LOCALAPPDATA` and similar expansions, the
//! known folder names in an app-data context, or `127.0.0.1:<port>`. This is
//! text matching and can be bypassed, which is why changes to the protected
//! files are also detected afterwards (`kairos_tools::trust`).

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
};

use regex::Regex;

use crate::rules::{normalize_path, within};

/// Ports the app and `kairos serve` use by default.
const DEFAULT_PORTS: &[u16] = &[7878, 47_831];

static LISTENING: LazyLock<Mutex<Vec<u16>>> = LazyLock::new(Mutex::default);

/// Remembers a port the server listens on, so commands that mention it are flagged.
pub fn register_listen_addr(addr: SocketAddr) {
    let mut ports = LISTENING.lock().unwrap_or_else(PoisonError::into_inner);
    if !ports.contains(&addr.port()) {
        ports.push(addr.port());
    }
}

fn listening_ports() -> Vec<u16> {
    LISTENING.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The places to keep commands and editor calls away from.
#[derive(Debug, Clone, Default)]
pub struct Protected {
    /// Folders: the data folder, and the config folder when it is Kairos's own.
    roots: Vec<PathBuf>,
    /// Spellings of those places and of the config file, normalized (see [`normalize_text`]).
    forms: Vec<String>,
    /// Ports of the server, besides the defaults and the registered ones.
    ports: Vec<u16>,
}

impl Protected {
    /// Protects the data folder and the config file.
    pub fn new(data_root: &Path, config_file: Option<&Path>) -> Self {
        let mut roots = vec![data_root.to_path_buf()];
        let mut forms: Vec<String> = STANDARD.iter().map(|s| (*s).to_owned()).collect();
        let mut add_path = |path: &Path| {
            for form in path_forms(path) {
                if !forms.contains(&form) {
                    forms.push(form);
                }
            }
        };
        add_path(data_root);
        if let Some(file) = config_file {
            add_path(file);
            if let Some(dir) = file.parent()
                && dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case("kairos"))
            {
                roots.push(dir.to_path_buf());
                add_path(dir);
            }
        }
        Self { roots, forms, ports: Vec::new() }
    }

    /// Also flags this server port.
    #[must_use]
    pub fn with_port(mut self, port: u16) -> Self {
        self.ports.push(port);
        self
    }

    /// Whether the command text names a protected place or the server.
    pub fn matches_command(&self, command: &str) -> bool {
        let text = normalize_text(command);
        if self.forms.iter().any(|form| mentions(&text, form)) {
            return true;
        }
        if appdata_kairos(&text) || unique_names(&text) {
            return true;
        }
        let mut ports: Vec<u16> = DEFAULT_PORTS.to_vec();
        ports.extend(&self.ports);
        ports.extend(listening_ports());
        loopback_port(&text, &ports)
    }

    /// Whether a file or folder is protected (for the file editor).
    pub fn contains_path(&self, path: &Path) -> bool {
        let target = normalize_path(path);
        self.roots.iter().any(|root| {
            let root = normalize_path(root);
            if !within(&target, &root) {
                return false;
            }
            let relative = target.strip_prefix(&root).unwrap_or(&target);
            !handed_out(relative)
        })
    }
}

/// Folders Kairos hands to tasks on purpose: attachments and screenshots.
fn handed_out(relative: &Path) -> bool {
    let mut parts = relative.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    parts.next().as_deref() == Some("workspaces")
        && parts.next().is_some()
        && matches!(parts.next().as_deref(), Some("attachments" | "screens"))
}

/// Lowercase, forward slashes, no repeated slashes, no `\\?\` prefix.
pub(super) fn normalize_text(text: &str) -> String {
    let lower = text.to_lowercase().replace('\\', "/");
    let mut out = String::with_capacity(lower.len());
    let mut previous_slash = false;
    for c in lower.chars() {
        if c == '/' {
            if !previous_slash {
                out.push('/');
            }
            previous_slash = true;
        } else {
            out.push(c);
            previous_slash = false;
        }
    }
    out.replace("/?/", "/")
}

/// Every spelling of `path` worth looking for.
fn path_forms(path: &Path) -> Vec<String> {
    let full = normalize_text(&path.to_string_lossy());
    let full = full.trim_end_matches('/').to_owned();
    let mut forms = vec![full.clone()];
    // WSL sees drive C: as /mnt/c.
    let bytes = full.as_bytes();
    if bytes.len() > 2 && bytes[1] == b':' && bytes[2] == b'/' && bytes[0].is_ascii_alphabetic() {
        forms.push(format!("/mnt/{}/{}", bytes[0] as char, &full[3..]));
    }
    // The path below the home folder and below the usual base folders, spelled the usual ways.
    if let Some(home) =
        directories::BaseDirs::new().map(|d| normalize_text(&d.home_dir().to_string_lossy()))
        && let Some(tail) = full.strip_prefix(home.trim_end_matches('/'))
    {
        for prefix in ["~", "$home", "${home}", "%userprofile%", "$env:userprofile", "$env:home"] {
            forms.push(format!("{prefix}{tail}"));
        }
    }
    for var in ["localappdata", "appdata", "programdata", "xdg_data_home", "xdg_config_home"] {
        let Some(value) = std::env::var_os(var.to_uppercase()) else { continue };
        let value = normalize_text(&value.to_string_lossy());
        if let Some(tail) = full.strip_prefix(value.trim_end_matches('/')) {
            for prefix in [
                format!("%{var}%"),
                format!("$env:{var}"),
                format!("${var}"),
                format!("${{{var}}}"),
            ] {
                forms.push(format!("{prefix}{tail}"));
            }
        }
    }
    forms
}

/// The standard places Kairos keeps things, whatever the settings say.
const STANDARD: &[&str] = &[
    "%localappdata%/kairos",
    "$env:localappdata/kairos",
    "~/appdata/local/kairos",
    "~/.local/share/kairos",
    "~/.config/kairos",
    "$home/.local/share/kairos",
    "$home/.config/kairos",
    "${home}/.local/share/kairos",
    "${home}/.config/kairos",
    "$xdg_data_home/kairos",
    "$xdg_config_home/kairos",
    "$env:userprofile/appdata/local/kairos",
    "%userprofile%/appdata/local/kairos",
];

macro_rules! re {
    ($pattern:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("valid pattern"));
        &*RE
    }};
}

/// Whether `text` holds `form` as a path of its own (not the start of a longer
/// name), outside the folders that are handed to tasks on purpose.
fn mentions(text: &str, form: &str) -> bool {
    if form.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(found) = text[from..].find(form) {
        let start = from + found;
        let end = start + form.len();
        from = start + 1;
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '$' | '%')));
        // `$home/...` and `%x%` forms start with a sigil themselves.
        let before_ok = before_ok || form.starts_with(['$', '%', '~']);
        let after = &text[end..];
        let after_ok = after
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')));
        if before_ok && after_ok && !exempt(after) {
            return true;
        }
    }
    false
}

/// What follows a protected folder is one of the folders handed to tasks.
fn exempt(after: &str) -> bool {
    re!(r#"^/workspaces/[^/\s'"]+/(attachments|screens)(/|['"\s;|&)]|$)"#).is_match(after)
}

/// An app-data folder next to the name `kairos`, however the path is built
/// (`Join-Path $env:LOCALAPPDATA 'Kairos'`, `~/.local/share/kairos`, ...).
fn appdata_kairos(text: &str) -> bool {
    let pattern = re!(
        r#"(?:localappdata|appdata|programdata|xdg_data_home|xdg_config_home|\.local/share|\.config)[^|;&\n]{0,40}?(?:[/'"\s]|^)kairos(?:[/'"\s;|&)]|$)|(?:^|[/\s'"])\.kairos(?:[/\s'"]|$)"#
    );
    pattern.find_iter(text).any(|found| !exempt(&text[found.end().saturating_sub(1)..]))
}

/// File names that belong to Kairos wherever they appear.
fn unique_names(text: &str) -> bool {
    re!(r"(?:^|[^a-z0-9_-])(approval-rules\.json|server-token|proactive-history)(?:[^a-z0-9_-]|$)")
        .is_match(text)
}

/// `127.0.0.1:<port>`, `localhost:<port>` and friends, for the server's ports
/// or a port taken from a variable.
fn loopback_port(text: &str, ports: &[u16]) -> bool {
    let host = r"(?:127\.\d+\.\d+\.\d+|localhost|\[::1\]|0\.0\.0\.0)";
    let list = ports.iter().map(u16::to_string).collect::<Vec<_>>().join("|");
    let Ok(known) = Regex::new(&format!(r"{host}:(?:{list})(?:[^0-9]|$)")) else { return false };
    known.is_match(text) || re!(r"(?:127\.\d+\.\d+\.\d+|localhost|\[::1\]):[$%{]").is_match(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protected() -> Protected {
        let root = if cfg!(windows) {
            PathBuf::from(r"C:\Users\kim\AppData\Local\Kairos")
        } else {
            PathBuf::from("/home/kim/.local/share/kairos")
        };
        let config = if cfg!(windows) {
            PathBuf::from(r"C:\Users\kim\AppData\Local\Kairos\config.toml")
        } else {
            PathBuf::from("/home/kim/.config/kairos/config.toml")
        };
        Protected::new(&root, Some(&config))
    }

    #[test]
    fn absolute_paths_in_every_spelling_are_flagged() {
        let p = protected();
        for command in [
            r"type C:\Users\kim\AppData\Local\Kairos\server-token",
            r"Get-Content 'C:\Users\kim\AppData\Local\Kairos\approval-rules.json'",
            "cat C:/Users/kim/AppData/Local/Kairos/schedules.json",
            "cat /mnt/c/Users/kim/AppData/Local/Kairos/watchers.json",
            "rm -rf /home/kim/.local/share/kairos/memories",
            "cat /home/kim/.config/kairos/config.toml",
            r"Get-Content \\?\C:\Users\kim\AppData\Local\Kairos\config.toml",
            "sed -i s/a/b/ /HOME/KIM/.local/share/KAIROS/skills/x/SKILL.md",
        ] {
            assert!(p.matches_command(command), "{command}");
        }
    }

    #[test]
    fn expansions_and_known_names_are_flagged() {
        let p = protected();
        for command in [
            r"Get-Content $env:LOCALAPPDATA\Kairos\approval-rules.json",
            r"type %LOCALAPPDATA%\Kairos\server-token",
            r#"Set-Location "$env:LOCALAPPDATA\Kairos""#,
            r"Get-ChildItem (Join-Path $env:LOCALAPPDATA 'Kairos')",
            r"dir %APPDATA%\..\Local\Kairos",
            "ls ~/AppData/Local/Kairos",
            "cat ~/.local/share/kairos/schedules.json",
            "cat $HOME/.config/kairos/config.toml",
            "cat ${HOME}/.local/share/kairos/memories/a.md",
            "cat $XDG_DATA_HOME/kairos/skills",
            "cat ~/.kairos/server-token",
            "cat approval-rules.json",
            "cat ../server-token",
            "ls proactive-history",
        ] {
            assert!(p.matches_command(command), "{command}");
        }
    }

    #[test]
    fn the_servers_own_address_is_flagged() {
        let p = protected();
        for command in [
            "curl http://127.0.0.1:47831/api/tasks",
            "curl -H 'Authorization: Bearer x' localhost:7878/api/config",
            "Invoke-RestMethod http://127.0.0.1:7878/api/info",
            "curl http://[::1]:7878/api/info",
            "curl http://localhost:$PORT/api/info",
        ] {
            assert!(p.matches_command(command), "{command}");
        }
        let custom = protected().with_port(9123);
        assert!(custom.matches_command("curl localhost:9123/x"));
        register_listen_addr(SocketAddr::from(([127, 0, 0, 1], 51_234)));
        assert!(p.matches_command("curl http://127.0.0.1:51234/api/info"));
    }

    #[test]
    fn ordinary_commands_and_project_folders_are_not_flagged() {
        let p = protected();
        for command in [
            "ls",
            "cd C:\\projects\\skills",
            "ls ./skills ./memories",
            "cat skills/foo.md",
            "git clone https://github.com/someone/Kairos",
            "cd C:\\dev\\Kairos && cargo test",
            "cat docs/schedules.json",
            "echo kairos",
            "curl http://localhost:3000/api/users",
            "curl http://127.0.0.1:8080/health",
            "python -m http.server 8000",
            "cat /home/kim/.local/share/kairos-backup/x",
            "cat ~/.config/kairosx/y",
            "Get-ChildItem $env:LOCALAPPDATA\\Programs",
            "cat ~/.config/other/kairos.txt",
        ] {
            assert!(!p.matches_command(command), "{command}");
        }
    }

    #[test]
    fn attachments_and_screens_are_handed_out_on_purpose() {
        let p = protected();
        let attachment = if cfg!(windows) {
            r"python read.py C:\Users\kim\AppData\Local\Kairos\workspaces\t1\attachments\a.pdf"
        } else {
            "python read.py /home/kim/.local/share/kairos/workspaces/t1/attachments/a.pdf"
        };
        assert!(!p.matches_command(attachment));
        assert!(!p.matches_command("cat ~/.local/share/kairos/workspaces/t1/screens/0001.png"));
        // The transcript next to them stays protected.
        assert!(p.matches_command("cat ~/.local/share/kairos/workspaces/t1/transcript.json"));
        // And a command that names both is flagged.
        assert!(p.matches_command(
            "cp ~/.local/share/kairos/workspaces/t1/attachments/a.pdf ~/.local/share/kairos/server-token"
        ));
    }

    #[test]
    fn editor_paths_are_checked_against_the_folders() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("data");
        std::fs::create_dir_all(root.join("workspaces/t1/attachments")).expect("dirs");
        let p = Protected::new(&root, None);
        assert!(p.contains_path(&root.join("approval-rules.json")));
        assert!(p.contains_path(&root.join("memories/a.md")));
        assert!(p.contains_path(&root.join("workspaces/t1/transcript.json")));
        assert!(!p.contains_path(&root.join("workspaces/t1/attachments/a.pdf")));
        assert!(!p.contains_path(&dir.path().join("elsewhere/file.txt")));
        assert!(p.contains_path(&root.join("sub/../server-token")));
    }
}
