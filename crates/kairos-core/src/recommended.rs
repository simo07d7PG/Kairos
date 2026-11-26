//! A short list of connections worth offering, with what each needs on this
//! PC. Choosing one only fills in the add form; the user still confirms and
//! nothing is installed from here.
//!
//! Every entry was checked to exist when it was written (see `CHECKED`).

use std::time::Duration;

/// When the entries below were last checked against the npm registry and the
/// servers' own endpoints, and what was found.
pub const CHECKED: &str = "2026-11-24: @playwright/mcp 0.0.86 (npm, Node.js >= 20); \
mcp.deepwiki.com/mcp answers the MCP handshake without sign-in; \
mcp.notion.com/mcp and mcp.linear.app/mcp answer 401 with OAuth metadata. \
2026-11-26: gmailmcp.googleapis.com/mcp/v1 and calendarmcp.googleapis.com/mcp/v1 answer \
initialize and tools/list without sign-in (Gmail: search_threads, get_thread, create_draft, no \
send; Calendar: list_events, create_event, update_event, delete_event); their protected-resource \
metadata names accounts.google.com, which has no registration endpoint, so the sign-in needs a \
client of his own";

/// What an entry needs on this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    /// Nothing beyond Kairos.
    Nothing,
    /// Node.js of at least this major version (and its `npx`).
    Node(u32),
    /// An OAuth client he registers himself (Google offers no dynamic registration).
    OwnClient,
}

/// How an entry is connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Local { command: &'static str, args: &'static [&'static str] },
    Remote { url: &'static str, oauth: bool },
}

/// One suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Suggested name (also the server name).
    pub id: &'static str,
    pub title: &'static str,
    /// Korean, shown to the user.
    pub description: &'static str,
    pub kind: Kind,
    pub needs: Needs,
    /// `read_only`, `ask` or `auto`.
    pub approval: &'static str,
    /// Scopes the sign-in asks for (his own client's).
    pub scopes: &'static [&'static str],
}

/// The suggestions.
pub const ENTRIES: &[Entry] = &[
    Entry {
        id: "browser",
        title: "브라우저 제어 (Playwright)",
        description: "웹 브라우저를 열어 페이지를 읽고 클릭하고 입력해요. Microsoft가 만든 공식 Playwright MCP 서버예요.",
        kind: Kind::Local { command: "npx", args: &["-y", "@playwright/mcp@latest"] },
        needs: Needs::Node(20),
        approval: "ask",
        scopes: &[],
    },
    Entry {
        id: "deepwiki",
        title: "DeepWiki",
        description: "GitHub 저장소의 구조와 문서를 질문으로 찾아봐요. 로그인이 필요 없어요.",
        kind: Kind::Remote { url: "https://mcp.deepwiki.com/mcp", oauth: false },
        needs: Needs::Nothing,
        approval: "read_only",
        scopes: &[],
    },
    Entry {
        id: "notion",
        title: "Notion",
        description: "Notion 페이지와 데이터베이스를 읽고 써요. 추가한 뒤 로그인이 필요해요.",
        kind: Kind::Remote { url: "https://mcp.notion.com/mcp", oauth: true },
        needs: Needs::Nothing,
        approval: "ask",
        scopes: &[],
    },
    Entry {
        id: "linear",
        title: "Linear",
        description: "Linear 이슈와 프로젝트를 찾고 만들어요. 추가한 뒤 로그인이 필요해요.",
        kind: Kind::Remote { url: "https://mcp.linear.app/mcp", oauth: true },
        needs: Needs::Nothing,
        approval: "ask",
        scopes: &[],
    },
    Entry {
        id: "gmail",
        title: "Gmail (Google)",
        description: "메일을 찾아 읽고, 보낼 메일은 초안으로 만들어요. 초안을 만들 때마다 먼저 여쭤봐요. Google이 만든 공식 서버예요.",
        kind: Kind::Remote { url: "https://gmailmcp.googleapis.com/mcp/v1", oauth: true },
        needs: Needs::OwnClient,
        approval: "read_only",
        scopes: &[
            "https://www.googleapis.com/auth/gmail.readonly",
            "https://www.googleapis.com/auth/gmail.compose",
        ],
    },
    Entry {
        id: "calendar",
        title: "Google 캘린더",
        description: "오늘 일정을 읽어 아침에 말씀드리고, 일정을 만들거나 바꿀 때는 먼저 여쭤봐요. Google이 만든 공식 서버예요.",
        kind: Kind::Remote { url: "https://calendarmcp.googleapis.com/mcp/v1", oauth: true },
        needs: Needs::OwnClient,
        approval: "read_only",
        scopes: &["https://www.googleapis.com/auth/calendar.events"],
    },
];

/// Looks for programs on this PC. A trait so tests do not depend on the machine.
pub trait Checker: Send + Sync {
    /// The output of `node --version`, when Node.js is installed.
    fn node_version(&self) -> Option<String>;
}

/// Asks the real programs.
pub struct SystemChecker;

impl Checker for SystemChecker {
    fn node_version(&self) -> Option<String> {
        let mut command = std::process::Command::new("node");
        command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.stdout(std::process::Stdio::piped()).spawn().ok()?;
        // `node --version` answers at once; a program that does not is given up on.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match child.try_wait().ok()? {
                Some(status) if status.success() => break,
                Some(_) => return None,
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    return None;
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let mut text = String::new();
        std::io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
        Some(text)
    }
}

/// The major version in `v20.11.1`-style text.
pub fn node_major(version: &str) -> Option<u32> {
    version.trim().trim_start_matches('v').split('.').next()?.parse().ok()
}

/// Whether the PC has what `needs` asks for. `Err` says what is missing, in Korean.
pub fn check(needs: Needs, checker: &dyn Checker) -> Result<(), String> {
    match needs {
        Needs::Nothing | Needs::OwnClient => Ok(()),
        Needs::Node(minimum) => match checker.node_version() {
            None => Err(format!(
                "Node.js {minimum} 이상이 필요해요. 설치되어 있지 않아요 (nodejs.org)."
            )),
            Some(text) => match node_major(&text) {
                Some(major) if major >= minimum => Ok(()),
                Some(major) => Err(format!(
                    "Node.js {minimum} 이상이 필요한데 설치된 것은 {major} 버전이에요 (nodejs.org)."
                )),
                None => Err("Node.js 버전을 확인할 수 없어요.".to_owned()),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Option<&'static str>);

    impl Checker for Fake {
        fn node_version(&self) -> Option<String> {
            self.0.map(str::to_owned)
        }
    }

    #[test]
    fn node_versions_are_read_from_the_output() {
        assert_eq!(node_major("v20.11.1\n"), Some(20));
        assert_eq!(node_major("v24.0.0"), Some(24));
        assert_eq!(node_major("garbage"), None);
        assert_eq!(node_major(""), None);
    }

    #[test]
    fn prerequisites_are_checked_with_the_injected_checker() {
        let needs = Needs::Node(20);
        assert_eq!(check(needs, &Fake(Some("v22.1.0"))), Ok(()));
        assert_eq!(check(needs, &Fake(Some("v20.0.0"))), Ok(()));
        assert!(check(needs, &Fake(Some("v18.19.0"))).expect_err("old").contains("18"));
        assert!(check(needs, &Fake(None)).expect_err("none").contains("설치되어 있지 않아요"));
        assert!(check(needs, &Fake(Some("???"))).is_err());
        assert_eq!(check(Needs::Nothing, &Fake(None)), Ok(()));
    }

    #[test]
    fn the_list_is_short_and_has_a_browser_entry_that_asks_first() {
        assert!(ENTRIES.len() <= 6);
        // Mail and calendar: Google's own servers, read freely, every change a card.
        for id in ["gmail", "calendar"] {
            let entry = ENTRIES.iter().find(|e| e.id == id).expect("entry");
            assert_eq!((entry.needs, entry.approval), (Needs::OwnClient, "read_only"));
            assert!(matches!(&entry.kind, Kind::Remote { oauth: true, .. }));
            assert!(!entry.scopes.is_empty());
        }
        let browser = ENTRIES.iter().find(|e| e.id == "browser").expect("browser entry");
        assert_eq!(browser.needs, Needs::Node(20));
        assert_eq!(browser.approval, "ask");
        assert!(
            matches!(&browser.kind, Kind::Local { command: "npx", args } if args.contains(&"@playwright/mcp@latest"))
        );
        // Names fit the rules for server names, and addresses are https.
        for entry in ENTRIES {
            assert!(
                entry.id.len() <= 32
                    && entry.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            );
            if let Kind::Remote { url, .. } = &entry.kind {
                assert!(url.starts_with("https://"));
            }
        }
    }
}
