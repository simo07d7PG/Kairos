//! Decides which tool calls need the user's approval.
//!
//! Shell commands are free text, so [`review_command`] can only read them
//! for what they show. The base pass looks for well-known programs and
//! phrases (deleting files, pushing code, sending HTTP data, changing the
//! system). The extended pass in [`indirect`] also reads code passed on the
//! command line, encoded commands, scripts the task wrote in this run,
//! download-and-run, obfuscation, git, archives and credential places. Unknown
//! is not safe: ambiguous inline code asks, and a command that looks built to
//! hide what it does asks under a reason of its own that no rule can cover.
//! None of this is a security boundary: a determined command can slip past.
//! Setting `policy.shell = "ask"` reviews every command.

mod indirect;
pub mod protect;
#[cfg(test)]
mod review_tests;

use std::{path::Path, time::SystemTime};

pub use indirect::Concern;
pub use protect::{Protected, register_listen_addr};

use crate::config::ApprovalCategory;

/// Where a command runs and what is known about the run, for reading it.
#[derive(Debug, Clone, Copy)]
pub struct ReviewContext<'a> {
    /// The working folder; empty when unknown (no checks that need it).
    pub workdir: &'a Path,
    /// When this run started: script files changed since then are read.
    pub run_start: Option<SystemTime>,
    /// Read inline code, encoded commands and scripts too (`policy.classifier`).
    pub extended: bool,
    /// Kairos's own state; commands that name it need approval.
    pub protected: Option<&'a Protected>,
}

impl ReviewContext<'_> {
    /// Text only: no files are read and nothing is protected.
    pub fn text_only() -> ReviewContext<'static> {
        ReviewContext { workdir: Path::new(""), run_start: None, extended: true, protected: None }
    }
}

/// What reading a command found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Review {
    /// The kinds of action the settings may ask about.
    pub categories: Vec<ApprovalCategory>,
    /// Reasons that always ask and that no rule covers.
    pub concerns: Vec<Concern>,
}

/// Reads `command` for the kinds of action it appears to take and for the
/// reasons that always need approval.
pub fn review_command(command: &str, ctx: &ReviewContext<'_>) -> Review {
    let mut found = indirect::Found::default();
    for category in classify_base(command) {
        found.category(category);
    }
    if ctx.extended {
        indirect::scan(command, ctx, 0, &mut found);
    }
    if let Some(protected) = ctx.protected
        && protected.matches_command(command)
    {
        found.concern(Concern::Protected);
    }
    Review { categories: found.categories, concerns: found.concerns }
}

/// The concerns that need no knowledge of this machine: what a rule must
/// never cover. Rules compare against this on top of their own checks.
pub fn static_concerns(command: &str) -> Vec<Concern> {
    review_command(command, &ReviewContext::text_only()).concerns
}

const DELETE_PROGRAMS: &[&str] = &[
    "rm",
    "rmdir",
    "del",
    "erase",
    "rd",
    "remove-item",
    "unlink",
    "shred",
    "clear-content",
    "clear-recyclebin",
    "format-volume",
];
const DELETE_PHRASES: &[&str] = &[
    "git clean",
    "git reset --hard",
    "git checkout --",
    "git restore",
    "git branch -d",
    "git stash drop",
    "git stash clear",
    "drop table",
    "drop database",
    "truncate table",
    "delete from",
    "find -delete",
    "-delete",
];
const SEND_PROGRAMS: &[&str] =
    &["scp", "sftp", "ssh", "rsync", "send-mailmessage", "ftp", "mail", "sendmail", "nc", "ncat"];
const SEND_PHRASES: &[&str] = &["git push", "git send-email"];
const HTTP_PROGRAMS: &[&str] =
    &["curl", "wget", "invoke-webrequest", "iwr", "invoke-restmethod", "irm", "http", "xh"];
const HTTP_WRITE_METHODS: &[&str] = &["post", "put", "patch", "delete"];
const HTTP_METHOD_FLAGS: &[&str] = &["-x", "--request", "-method"];
const HTTP_BODY_FLAGS: &[&str] = &[
    "-d",
    "--data",
    "--data-raw",
    "--data-binary",
    "--data-urlencode",
    "-f",
    "--form",
    "-t",
    "--upload-file",
    "--json",
    "-body",
    "-infile",
    "--post-data",
    "--post-file",
    "--body-data",
];
const PUBLISH_PHRASES: &[&str] = &[
    "npm publish",
    "pnpm publish",
    "yarn publish",
    "yarn npm publish",
    "cargo publish",
    "twine upload",
    "docker push",
    "podman push",
    "gem push",
    "dotnet nuget push",
    "nuget push",
    "gh release create",
    "gh pr create",
    "gh pr merge",
    "gh issue create",
    "gh repo create",
    "gh gist create",
    "uv publish",
    "poetry publish",
];
const SYSTEM_PROGRAMS: &[&str] = &[
    "sudo",
    "su",
    "doas",
    "runas",
    "shutdown",
    "reboot",
    "halt",
    "poweroff",
    "restart-computer",
    "stop-computer",
    "set-executionpolicy",
    "bcdedit",
    "diskpart",
    "mkfs",
    "fdisk",
    "parted",
    "format",
    "setx",
    "systemctl",
    "launchctl",
    "netsh",
    "kill",
    "pkill",
    "killall",
    "taskkill",
    "stop-process",
    "stop-service",
    "set-service",
    "restart-service",
    "new-service",
    "remove-service",
    "set-itemproperty",
    "new-itemproperty",
    "remove-itemproperty",
    "set-netfirewallrule",
    "new-netfirewallrule",
    "disable-netadapter",
    "crontab",
    "schtasks",
    "register-scheduledtask",
    "unregister-scheduledtask",
    "chown",
];
const SYSTEM_PHRASES: &[&str] = &[
    "reg add",
    "reg delete",
    "reg import",
    "sc config",
    "sc delete",
    "sc stop",
    "sc create",
    "winget install",
    "winget uninstall",
    "winget upgrade",
    "choco install",
    "choco uninstall",
    "scoop install",
    "scoop uninstall",
    "apt install",
    "apt-get install",
    "apt remove",
    "apt-get remove",
    "dnf install",
    "yum install",
    "pacman -s",
    "brew install",
    "brew uninstall",
    "npm install -g",
    "npm i -g",
    "npm uninstall -g",
    "pip install --user",
    "chmod -r",
    "setenvironmentvariable",
    "dd if=",
];

/// Approval categories a shell command appears to fall into, with everything
/// the extended pass can read from the text alone.
pub fn classify_command(command: &str) -> Vec<ApprovalCategory> {
    review_command(command, &ReviewContext::text_only()).categories
}

/// The base pass: well-known programs and phrases only.
fn classify_base(command: &str) -> Vec<ApprovalCategory> {
    let tokens = tokenize(command);
    let joined = format!(" {} ", tokens.join(" "));
    let has_program = |list: &[&str]| tokens.iter().any(|token| list.contains(&token.as_str()));
    let has_phrase =
        |list: &[&str]| list.iter().any(|phrase| joined.contains(&format!(" {phrase}")));

    let mut categories = Vec::new();
    let mut add = |category| {
        if !categories.contains(&category) {
            categories.push(category);
        }
    };

    if has_program(DELETE_PROGRAMS) || has_phrase(DELETE_PHRASES) {
        add(ApprovalCategory::Delete);
    }
    if has_program(SEND_PROGRAMS) || has_phrase(SEND_PHRASES) || sends_http_data(&tokens) {
        add(ApprovalCategory::Send);
    }
    if has_phrase(PUBLISH_PHRASES) {
        add(ApprovalCategory::Publish);
    }
    if has_program(SYSTEM_PROGRAMS) || has_phrase(SYSTEM_PHRASES) {
        add(ApprovalCategory::SystemSettings);
    }
    categories
}

/// An HTTP client invoked with a writing method or a request body.
fn sends_http_data(tokens: &[String]) -> bool {
    if !tokens.iter().any(|token| HTTP_PROGRAMS.contains(&token.as_str())) {
        return false;
    }
    tokens.iter().enumerate().any(|(index, token)| {
        let flag = token.split('=').next().unwrap_or(token);
        HTTP_BODY_FLAGS.contains(&flag)
            || (HTTP_METHOD_FLAGS.contains(&flag)
                && tokens.get(index + 1).is_some_and(|m| HTTP_WRITE_METHODS.contains(&m.as_str())))
            || token.starts_with("-x") && HTTP_WRITE_METHODS.contains(&&token[2..])
    })
}

/// Lowercased words with quotes, paths and `.exe` stripped.
fn tokenize(command: &str) -> Vec<String> {
    command
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '{' | '}' | '`')
        })
        .map(|word| word.trim_matches(|c| matches!(c, '"' | '\'')).to_lowercase())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let base = if word.starts_with('-') {
                word.as_str()
            } else {
                word.rsplit(['/', '\\']).next().unwrap_or(&word)
            };
            base.strip_suffix(".exe").unwrap_or(base).to_owned()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ApprovalCategory::*;

    fn classify(command: &str) -> Vec<ApprovalCategory> {
        classify_command(command)
    }

    #[test]
    fn harmless_commands_need_no_approval() {
        for command in [
            "ls -la",
            "Get-ChildItem -Recurse | Select-Object Name",
            "cargo test --workspace",
            "git status && git diff",
            "python script.py --format json",
            "curl -s https://example.com/data.json -o data.json",
            "Invoke-WebRequest https://example.com -OutFile page.html",
            "Format-Table -AutoSize",
            "npm install",
            "echo 'rmdir is a word' > notes.txt",
        ] {
            let found = classify(command);
            // The last case is a known false positive: words are not parsed as shell syntax.
            if command.starts_with("echo") {
                assert_eq!(found, [Delete]);
            } else {
                assert!(found.is_empty(), "{command} -> {found:?}");
            }
        }
    }

    #[test]
    fn deletions_are_detected() {
        for command in [
            "rm -rf build",
            "/bin/rm file",
            "Remove-Item -Recurse C:\\temp\\old",
            "del /q *.log",
            "git clean -fdx",
            "git reset --hard HEAD~1",
            "sqlite3 db.sqlite 'DROP TABLE users'",
            "find . -name '*.tmp' -delete",
        ] {
            assert!(classify(command).contains(&Delete), "{command}");
        }
    }

    #[test]
    fn sending_and_publishing_are_detected() {
        for command in [
            "git push origin main",
            "curl -X POST https://api.example.com -d '{}'",
            "curl --data-binary @file https://x",
            "curl -XPUT https://x",
            "Invoke-RestMethod -Uri https://x -Method Post -Body $b",
            "scp report.pdf host:/tmp",
            "Send-MailMessage -To a@example.com",
        ] {
            assert!(classify(command).contains(&Send), "{command}");
        }
        for command in [
            "cargo publish",
            "npm publish --access public",
            "gh pr create --fill",
            "docker push img",
        ] {
            assert!(classify(command).contains(&Publish), "{command}");
        }
    }

    #[test]
    fn system_changes_are_detected() {
        for command in [
            "sudo apt-get install jq",
            "winget install Git.Git",
            "Set-ExecutionPolicy Unrestricted",
            "reg add HKCU\\Software\\X /v Y /d 1",
            "Stop-Process -Name notepad",
            "taskkill /IM chrome.exe /F",
            "shutdown /r /t 0",
            "C:\\Windows\\System32\\setx.exe PATH foo",
        ] {
            assert!(classify(command).contains(&SystemSettings), "{command}");
        }
    }

    #[test]
    fn categories_are_not_repeated() {
        let found = classify("rm a; rm b; del c");
        assert_eq!(found, [Delete]);
        let both = classify("rm -rf dist && git push");
        assert_eq!(both, [Delete, Send]);
    }
}
