//! bash through the Windows Subsystem for Linux.
//!
//! Everything here that decides something is a plain function (decoding the
//! distro list, mapping paths, building the command line), so it is tested
//! on every platform. Only running `wsl.exe` is Windows-only.

/// A distro the `bash` tool can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wsl {
    /// The default distro's name.
    pub distro: String,
}

/// Decodes what `wsl.exe` prints: UTF-16LE on Windows, with or without a byte
/// order mark; plain UTF-8 is accepted too (some versions and tests).
pub fn decode_output(bytes: &[u8]) -> String {
    let looks_utf16 =
        bytes.len() >= 2 && (bytes.starts_with(&[0xff, 0xfe]) || bytes.get(1) == Some(&0));
    if !looks_utf16 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let body = bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(bytes);
    let (pairs, _) = body.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    String::from_utf16_lossy(&units)
}

/// Distros from the output of `wsl.exe -l -q` (the default one first).
/// Docker's internal distros cannot run commands for the user and are skipped.
pub fn parse_distros(output: &str) -> Vec<String> {
    output
        .lines()
        .map(|line| line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0'))
        .filter(|line| !line.is_empty())
        .filter(|line| !line.to_ascii_lowercase().starts_with("docker-desktop"))
        .map(str::to_owned)
        .collect()
}

/// The WSL setup found in the output of `wsl.exe -l -q`, if any.
pub fn detect(listing: Option<&[u8]>) -> Option<Wsl> {
    let text = decode_output(listing?);
    let distro = parse_distros(&text).into_iter().next()?;
    // A name that could be read as an option is never passed to `wsl.exe`.
    (!distro.starts_with('-')).then_some(Wsl { distro })
}

/// Asks `wsl.exe` for its distros. Windows only; elsewhere there is none.
#[cfg(windows)]
pub async fn detect_installed() -> Option<Wsl> {
    use std::{process::Stdio, time::Duration};
    let mut command = tokio::process::Command::new("wsl.exe");
    command.args(["-l", "-q"]).stdin(Stdio::null()).kill_on_drop(true).creation_flags(0x0800_0000);
    let output =
        tokio::time::timeout(Duration::from_secs(10), command.output()).await.ok()?.ok()?;
    output.status.success().then(|| detect(Some(&output.stdout))).flatten()
}

#[cfg(not(windows))]
pub async fn detect_installed() -> Option<Wsl> {
    None
}

/// `C:\Users\me` to `/mnt/c/Users/me`; a path inside a distro (`\\wsl$\Ubuntu\home\me`,
/// `\\wsl.localhost\Ubuntu\home\me`) to its Linux form. `None` for anything WSL cannot reach
/// by a path (other network shares, relative paths).
pub fn to_wsl_path(path: &str) -> Option<String> {
    let path = path.trim();
    if let Some(rest) = strip_prefix_ignore_case(path, "\\\\wsl$\\")
        .or_else(|| strip_prefix_ignore_case(path, "\\\\wsl.localhost\\"))
    {
        let (_distro, inside) = rest.split_once('\\').unwrap_or((rest, ""));
        return Some(format!("/{}", inside.replace('\\', "/")).trim_end_matches('/').to_owned())
            .map(|p| if p.is_empty() { "/".to_owned() } else { p });
    }
    // Verbatim prefix some Windows APIs add.
    let path = path.strip_prefix("\\\\?\\").unwrap_or(path);
    let mut chars = path.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    let rest = path.get(1..)?.strip_prefix(':')?;
    if !(rest.is_empty() || rest.starts_with('\\') || rest.starts_with('/')) {
        return None;
    }
    let tail = rest.replace('\\', "/");
    let tail = tail.trim_matches('/');
    let mut out = format!("/mnt/{}", drive.to_ascii_lowercase());
    if !tail.is_empty() {
        out.push('/');
        out.push_str(tail);
    }
    Some(out)
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// `/mnt/c/Users/me` to `C:\Users\me`. `None` for paths that are not on a Windows drive.
pub fn to_windows_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/mnt/")?;
    let (drive, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let mut letters = drive.chars();
    let letter = letters.next().filter(char::is_ascii_alphabetic)?;
    if letters.next().is_some() {
        return None;
    }
    let tail = tail.replace('/', "\\");
    Some(format!("{}:\\{}", letter.to_ascii_uppercase(), tail))
}

/// Program and arguments that run `command` with bash in `distro`, starting in `workdir`
/// (a Linux path). `timeout_secs` is enforced inside the distro, so a runaway command is
/// killed there and not only abandoned.
pub fn command_line(
    distro: &str,
    workdir: &str,
    command: &str,
    timeout_secs: u64,
) -> (String, Vec<String>) {
    let args = [
        "-d",
        distro,
        "--cd",
        workdir,
        "-e",
        "timeout",
        "--kill-after=2",
        &timeout_secs.to_string(),
        "bash",
        "-c",
        command,
    ]
    .map(str::to_owned)
    .to_vec();
    ("wsl.exe".to_owned(), args)
}

/// Exit code of `timeout(1)` when it stopped the command.
pub const TIMEOUT_EXIT: i32 = 124;

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str, bom: bool) -> Vec<u8> {
        let mut out = if bom { vec![0xff, 0xfe] } else { Vec::new() };
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn decodes_utf16_and_utf8_listings() {
        assert_eq!(decode_output(&utf16("Ubuntu\r\n", true)), "Ubuntu\r\n");
        assert_eq!(decode_output(&utf16("Ubuntu\r\nDebian\r\n", false)), "Ubuntu\r\nDebian\r\n");
        assert_eq!(decode_output(b"Ubuntu\n"), "Ubuntu\n");
    }

    #[test]
    fn detects_the_default_distro() {
        let found = detect(Some(&utf16("Ubuntu-24.04\r\nDebian\r\n", true))).expect("found");
        assert_eq!(found, Wsl { distro: "Ubuntu-24.04".to_owned() });
        // Docker's internal distros do not count; nothing listed means no WSL.
        assert_eq!(detect(Some(&utf16("docker-desktop\r\ndocker-desktop-data\r\n", true))), None);
        assert_eq!(detect(Some(&utf16("\r\n", true))), None);
        assert_eq!(detect(None), None);
        // A distro named like an option is not passed on.
        assert_eq!(detect(Some(b"--shutdown\n")), None);
        let second = detect(Some(&utf16("docker-desktop\r\nArch\r\n", true))).expect("found");
        assert_eq!(second.distro, "Arch");
    }

    #[test]
    fn maps_windows_paths_to_wsl_and_back() {
        assert_eq!(to_wsl_path(r"C:\Users\나\work").as_deref(), Some("/mnt/c/Users/나/work"));
        assert_eq!(to_wsl_path(r"d:\").as_deref(), Some("/mnt/d"));
        assert_eq!(to_wsl_path("C:/a/b/").as_deref(), Some("/mnt/c/a/b"));
        assert_eq!(to_wsl_path(r"\\?\C:\x").as_deref(), Some("/mnt/c/x"));
        assert_eq!(to_wsl_path(r"\\wsl$\Ubuntu\home\me").as_deref(), Some("/home/me"));
        assert_eq!(to_wsl_path(r"\\wsl.localhost\Ubuntu\home\me\").as_deref(), Some("/home/me"));
        assert_eq!(to_wsl_path(r"\\wsl$\Ubuntu").as_deref(), Some("/"));
        assert_eq!(to_wsl_path(r"\\server\share\x"), None);
        assert_eq!(to_wsl_path("relative\\dir"), None);
        assert_eq!(to_wsl_path("C:file"), None);

        assert_eq!(to_windows_path("/mnt/c/Users/me").as_deref(), Some(r"C:\Users\me"));
        assert_eq!(to_windows_path("/mnt/d").as_deref(), Some(r"D:\"));
        assert_eq!(to_windows_path("/home/me"), None);
        assert_eq!(to_windows_path("/mnt/wsl/x"), None);
    }

    #[test]
    fn builds_the_command_line_without_a_shell_in_between() {
        let (program, args) = command_line("Ubuntu", "/mnt/c/x y", "echo \"hi\" && ls", 120);
        assert_eq!(program, "wsl.exe");
        assert_eq!(
            args,
            [
                "-d",
                "Ubuntu",
                "--cd",
                "/mnt/c/x y",
                "-e",
                "timeout",
                "--kill-after=2",
                "120",
                "bash",
                "-c",
                "echo \"hi\" && ls"
            ]
        );
    }
}
