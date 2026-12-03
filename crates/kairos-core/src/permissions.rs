//! 권한: where each kind of act stands, and moving it. A kind is done without asking
//! (`allow`, 묻지 않기), asked on a card every time (`ask`, 묻기), or covered by a grant he gave
//! (`granted`, 허락한 것).
//!
//! The places are not stored here: they are read from the settings (`[policy]` and each
//! connected service's `approval`) and from the grants, so the agent keeps reading the same
//! settings it always did. A move becomes a settings change or a revoked grant, and is kept in
//! `permissions-history.jsonl` (grants keep their own history in `grants-history.jsonl`).
//!
//! What cannot be undone (payment, system settings, permanent deletion, erasing the
//! conversation) never moves to `allow` and is never granted. File changes that a report can
//! undo never ask. A grant covers one narrow act, so a whole kind never becomes one.

use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    config::{
        ApprovalCategory, Config, DesktopApproval, McpApproval, MemoryApproval, ShellApproval,
    },
    grants::Grant,
};

pub const HISTORY: &str = "permissions-history.jsonl";

/// Where a kind of act stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// Done without a card.
    Allow,
    /// A card every time.
    Ask,
    /// Covered by a grant he gave on a card or in 권한.
    Granted,
}

impl Place {
    pub const ALL: [Place; 3] = [Place::Allow, Place::Ask, Place::Granted];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Granted => "granted",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|place| place.as_str() == text)
    }
}

/// Why a kind of act cannot go to a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    /// It cannot be undone: it always asks and is never granted.
    Irreversible,
    /// A report can undo it, so it never asks; there is nothing to set.
    Reversible,
    /// A grant covers one narrow act; never asking is set on the whole kind instead.
    Narrow,
    /// Grants cover one tool of a service at a time: the tool is picked first.
    PickTool,
    /// Commands are granted on the card that asks about one.
    OnCard,
    /// It can be allowed on a card for the rest of one job only.
    JobOnly,
}

impl Block {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Irreversible => "irreversible",
            Self::Reversible => "reversible",
            Self::Narrow => "narrow",
            Self::PickTool => "pick_tool",
            Self::OnCard => "on_card",
            Self::JobOnly => "job_only",
        }
    }
}

/// The kinds of act that are always there, in the order 권한 lists them.
pub const KINDS: &[&str] = &[
    "files",
    "shell",
    "send",
    "publish",
    "desktop",
    "memory",
    "payment",
    "system_settings",
    "delete",
    "erase_history",
];

const SERVICE: &str = "service:";
const GRANT: &str = "grant:";

const DESKTOP_MODES: &[&str] = &["ask_once", "ask"];
const MEMORY_MODES: &[&str] = &["guarded", "ask"];
const SERVICE_MODES: &[&str] = &["read_only", "ask"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagKind {
    /// A kind of act every setup has.
    Category,
    /// One connected service's tools that may change things.
    Service,
    /// One grant in force.
    Grant,
}

impl FlagKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Category => "category",
            Self::Service => "service",
            Self::Grant => "grant",
        }
    }
}

/// One kind of act and where it stands now.
#[derive(Debug, Clone, PartialEq)]
pub struct Flag {
    /// `send`, `service:mail` or `grant:G-3`.
    pub id: String,
    pub kind: FlagKind,
    pub place: Place,
    /// How it asks, for a kind that can ask in more than one way (`ask_once`, `guarded`,
    /// `read_only`). None outside `ask`.
    pub mode: Option<&'static str>,
    /// The ways it can ask, the default first; empty when there is one.
    pub modes: &'static [&'static str],
    /// It cannot be undone.
    pub irreversible: bool,
    /// The service of a `Service` flag.
    pub service: Option<String>,
    /// The grant of a `Grant` flag.
    pub grant: Option<Grant>,
}

impl Flag {
    /// Why it cannot move to `to`; None when it can (or is there already).
    pub fn blocked(&self, to: Place) -> Option<Block> {
        if to == self.place {
            return None;
        }
        match (self.kind, self.id.as_str(), to) {
            (FlagKind::Category, "files", _) => Some(Block::Reversible),
            (_, _, Place::Allow | Place::Granted) if self.irreversible => Some(Block::Irreversible),
            (FlagKind::Grant, _, Place::Allow) => Some(Block::Narrow),
            (FlagKind::Service, _, Place::Granted) => Some(Block::PickTool),
            (FlagKind::Category, "shell" | "send" | "publish", Place::Granted) => {
                Some(Block::OnCard)
            }
            (FlagKind::Category, _, Place::Granted) => Some(Block::JobOnly),
            _ => None,
        }
    }
}

fn category(category: ApprovalCategory) -> &'static str {
    match category {
        ApprovalCategory::Delete => "delete",
        ApprovalCategory::Send => "send",
        ApprovalCategory::Payment => "payment",
        ApprovalCategory::Publish => "publish",
        ApprovalCategory::SystemSettings => "system_settings",
    }
}

fn kind_flag(id: &str, place: Place, mode: Option<&'static str>) -> Flag {
    let modes = match id {
        "desktop" => DESKTOP_MODES,
        "memory" => MEMORY_MODES,
        _ => &[],
    };
    Flag {
        id: id.to_owned(),
        kind: FlagKind::Category,
        place,
        mode: if place == Place::Ask { mode } else { None },
        modes,
        irreversible: matches!(id, "payment" | "system_settings" | "delete" | "erase_history"),
        service: None,
        grant: None,
    }
}

/// Every kind of act and where it stands under `config` and `grants`: the fixed kinds, each
/// configured service, then each grant in force.
pub fn flags(config: &Config, grants: &[Grant]) -> Vec<Flag> {
    let policy = &config.policy;
    let asked = |c: ApprovalCategory| {
        if policy.require_approval.contains(&c) { Place::Ask } else { Place::Allow }
    };
    let mut list: Vec<Flag> = KINDS
        .iter()
        .map(|id| {
            let (place, mode) = match *id {
                "files" => (Place::Allow, None),
                "shell" => match policy.shell {
                    ShellApproval::Auto => (Place::Allow, None),
                    ShellApproval::Ask => (Place::Ask, None),
                },
                "send" => (asked(ApprovalCategory::Send), None),
                "publish" => (asked(ApprovalCategory::Publish), None),
                "payment" => (asked(ApprovalCategory::Payment), None),
                "system_settings" => (asked(ApprovalCategory::SystemSettings), None),
                "desktop" => match policy.desktop {
                    DesktopApproval::Auto => (Place::Allow, None),
                    DesktopApproval::AskOnce => (Place::Ask, Some("ask_once")),
                    DesktopApproval::Ask => (Place::Ask, Some("ask")),
                },
                "memory" => match policy.memory {
                    MemoryApproval::Auto => (Place::Allow, None),
                    MemoryApproval::Guarded => (Place::Ask, Some("guarded")),
                    MemoryApproval::Ask => (Place::Ask, Some("ask")),
                },
                // Deleting commands are refused and emptying the held store is his own act;
                // erasing the conversation always asks. No setting changes either.
                _ => (Place::Ask, None),
            };
            kind_flag(id, place, mode)
        })
        .collect();
    for server in &config.mcp.servers {
        let (place, mode) = match server.approval {
            McpApproval::Auto => (Place::Allow, None),
            McpApproval::ReadOnly => (Place::Ask, Some("read_only")),
            McpApproval::Ask => (Place::Ask, Some("ask")),
        };
        list.push(Flag {
            id: format!("{SERVICE}{}", server.name),
            kind: FlagKind::Service,
            place,
            mode,
            modes: SERVICE_MODES,
            irreversible: false,
            service: Some(server.name.clone()),
            grant: None,
        });
    }
    for grant in grants {
        list.push(Flag {
            id: format!("{GRANT}{}", grant.id),
            kind: FlagKind::Grant,
            place: Place::Granted,
            mode: None,
            modes: &[],
            irreversible: false,
            service: None,
            grant: Some(grant.clone()),
        });
    }
    list
}

/// What a move does.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Settings to write, as `section.name` keys of the config file.
    Settings(Vec<(&'static str, Value)>),
    /// A connected service's approval to write.
    Service { server: String, approval: McpApproval },
    /// A grant to take back (its id).
    Revoke(String),
    /// It is there already.
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveError {
    /// No such kind of act.
    Unknown,
    /// It cannot go there.
    Blocked(Block),
    /// Not one of the ways it can ask.
    Mode,
}

/// What moving `id` to `to` (asking in `mode`, for a kind that asks in more than one way)
/// changes. Without a mode, a kind that already asks keeps its way and one that did not takes
/// the first.
pub fn plan(
    config: &Config,
    grants: &[Grant],
    id: &str,
    to: Place,
    mode: Option<&str>,
) -> Result<Change, MoveError> {
    let all = flags(config, grants);
    let flag = all.iter().find(|flag| flag.id == id).ok_or(MoveError::Unknown)?;
    if let Some(block) = flag.blocked(to) {
        return Err(MoveError::Blocked(block));
    }
    let mode: Option<&'static str> = match (to, mode) {
        (Place::Ask, Some(text)) => {
            Some(flag.modes.iter().copied().find(|m| *m == text).ok_or(MoveError::Mode)?)
        }
        (Place::Ask, None) => flag.mode.or_else(|| flag.modes.first().copied()),
        (_, Some(_)) => return Err(MoveError::Mode),
        (_, None) => None,
    };
    if flag.place == to && flag.mode == mode {
        return Ok(Change::Nothing);
    }
    let ask = to == Place::Ask;
    Ok(match flag.kind {
        FlagKind::Grant => match &flag.grant {
            Some(grant) if to == Place::Ask => Change::Revoke(grant.id.clone()),
            _ => Change::Nothing,
        },
        FlagKind::Service => Change::Service {
            server: flag.service.clone().unwrap_or_default(),
            approval: match mode {
                Some("ask") => McpApproval::Ask,
                Some(_) => McpApproval::ReadOnly,
                None => McpApproval::Auto,
            },
        },
        FlagKind::Category => match id {
            "shell" => Change::Settings(vec![(
                "policy.shell",
                Value::from(if ask { "ask" } else { "auto" }),
            )]),
            "desktop" | "memory" => {
                let key = if id == "desktop" { "policy.desktop" } else { "policy.memory" };
                Change::Settings(vec![(key, Value::from(mode.unwrap_or("auto")))])
            }
            "send" | "publish" | "payment" | "system_settings" => {
                let mut list: Vec<&str> = Vec::new();
                for item in &config.policy.require_approval {
                    let name = category(*item);
                    if name != id && !list.contains(&name) {
                        list.push(name);
                    }
                }
                if ask {
                    list.push(id);
                }
                Change::Settings(vec![("policy.require_approval", Value::from(list))])
            }
            _ => Change::Nothing,
        },
    })
}

/// One move, as the history keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryLine {
    /// RFC 3339.
    pub at: String,
    pub flag: String,
    pub from: Place,
    pub to: Place,
    /// How it asks after the move, for a kind that asks in more than one way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// Adds a move to the history in `root` (the data directory).
pub fn record(root: &Path, line: &HistoryLine) -> io::Result<()> {
    let mut text = serde_json::to_string(line).map_err(io::Error::other)?;
    text.push('\n');
    fs::create_dir_all(root)?;
    let mut file = fs::OpenOptions::new().create(true).append(true).open(root.join(HISTORY))?;
    file.write_all(text.as_bytes())?;
    file.sync_data()
}

/// Every move kept in `root`, oldest first. Lines that cannot be read are skipped.
pub fn history(root: &Path) -> Vec<HistoryLine> {
    fs::read_to_string(root.join(HISTORY))
        .map(|text| text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{config::McpServerConfig, rules::RuleSpec};

    fn place_of(list: &[Flag], id: &str) -> (Place, Option<&'static str>) {
        let flag = list.iter().find(|flag| flag.id == id).expect("flag");
        (flag.place, flag.mode)
    }

    fn grant() -> Grant {
        Grant {
            id: "G-1".to_owned(),
            spec: RuleSpec::Mcp {
                server: "mail".to_owned(),
                tool: "send_mail".to_owned(),
                recipients: Vec::new(),
            },
            created_at: "2026-12-01T09:00:00+09:00".to_owned(),
            expires_at: Some("2026-12-31T09:00:00+09:00".to_owned()),
            uses: 0,
            last_used_at: None,
            decision: None,
        }
    }

    #[test]
    fn the_default_settings_place_every_kind() {
        let mut config = Config::default();
        config.mcp.servers.push(McpServerConfig::local("notes", "notes-server"));
        let list = flags(&config, &[grant()]);
        assert_eq!(place_of(&list, "files"), (Place::Allow, None));
        assert_eq!(place_of(&list, "shell"), (Place::Allow, None));
        assert_eq!(place_of(&list, "send"), (Place::Ask, None));
        assert_eq!(place_of(&list, "desktop"), (Place::Ask, Some("ask_once")));
        assert_eq!(place_of(&list, "memory"), (Place::Ask, Some("guarded")));
        assert_eq!(place_of(&list, "erase_history"), (Place::Ask, None));
        assert_eq!(place_of(&list, "service:notes"), (Place::Ask, Some("read_only")));
        assert_eq!(place_of(&list, "grant:G-1"), (Place::Granted, None));
        assert_eq!(list.len(), KINDS.len() + 2);
        let payment = list.iter().find(|flag| flag.id == "payment").expect("payment");
        assert!(payment.irreversible);
        assert_eq!(payment.blocked(Place::Allow), Some(Block::Irreversible));
        assert_eq!(payment.blocked(Place::Granted), Some(Block::Irreversible));
    }

    #[test]
    fn what_cannot_be_undone_never_moves_to_allow_and_nothing_whole_is_granted() {
        let config = Config::default();
        let grants = [grant()];
        let refused = |id: &str, to: Place| plan(&config, &grants, id, to, None).err();
        for id in ["payment", "system_settings", "delete", "erase_history"] {
            assert_eq!(refused(id, Place::Allow), Some(MoveError::Blocked(Block::Irreversible)));
            assert_eq!(refused(id, Place::Granted), Some(MoveError::Blocked(Block::Irreversible)));
        }
        assert_eq!(refused("files", Place::Ask), Some(MoveError::Blocked(Block::Reversible)));
        assert_eq!(refused("send", Place::Granted), Some(MoveError::Blocked(Block::OnCard)));
        assert_eq!(refused("desktop", Place::Granted), Some(MoveError::Blocked(Block::JobOnly)));
        assert_eq!(refused("grant:G-1", Place::Allow), Some(MoveError::Blocked(Block::Narrow)));
        assert_eq!(refused("grant:G-9", Place::Ask), Some(MoveError::Unknown));
        assert_eq!(refused("anything", Place::Ask), Some(MoveError::Unknown));
        assert_eq!(
            plan(&config, &grants, "desktop", Place::Ask, Some("sometimes")),
            Err(MoveError::Mode)
        );
        assert_eq!(plan(&config, &grants, "send", Place::Allow, Some("ask")), Err(MoveError::Mode));
    }

    #[test]
    fn moves_become_settings_or_a_revoked_grant() {
        let mut config = Config::default();
        config.mcp.servers.push(McpServerConfig::local("notes", "notes-server"));
        let config = config;
        let grants = [grant()];
        let change = |id: &str, to: Place, mode: Option<&str>| {
            plan(&config, &grants, id, to, mode).expect("plan")
        };
        assert_eq!(
            change("send", Place::Allow, None),
            Change::Settings(vec![(
                "policy.require_approval",
                json!(["delete", "payment", "publish", "system_settings"])
            )])
        );
        assert_eq!(change("send", Place::Ask, None), Change::Nothing);
        assert_eq!(
            change("shell", Place::Ask, None),
            Change::Settings(vec![("policy.shell", json!("ask"))])
        );
        assert_eq!(
            change("desktop", Place::Allow, None),
            Change::Settings(vec![("policy.desktop", json!("auto"))])
        );
        assert_eq!(
            change("desktop", Place::Ask, Some("ask")),
            Change::Settings(vec![("policy.desktop", json!("ask"))])
        );
        assert_eq!(change("memory", Place::Ask, Some("guarded")), Change::Nothing);
        assert_eq!(
            change("service:notes", Place::Allow, None),
            Change::Service { server: "notes".to_owned(), approval: McpApproval::Auto }
        );
        assert_eq!(
            change("service:notes", Place::Ask, Some("ask")),
            Change::Service { server: "notes".to_owned(), approval: McpApproval::Ask }
        );
        assert_eq!(change("grant:G-1", Place::Ask, None), Change::Revoke("G-1".to_owned()));

        // An old config that let payment through can put it back, never the other way.
        let mut old = Config::default();
        old.policy.require_approval = vec![ApprovalCategory::Send];
        let list = flags(&old, &grants);
        assert_eq!(place_of(&list, "payment"), (Place::Allow, None));
        assert_eq!(
            plan(&old, &grants, "payment", Place::Ask, None),
            Ok(Change::Settings(vec![("policy.require_approval", json!(["send", "payment"]))]))
        );
    }

    #[test]
    fn the_history_keeps_every_move_and_skips_broken_lines() {
        let temp = tempfile::tempdir().expect("temp dir");
        assert!(history(temp.path()).is_empty());
        let line = HistoryLine {
            at: "2026-12-03T10:00:00+09:00".to_owned(),
            flag: "desktop".to_owned(),
            from: Place::Ask,
            to: Place::Allow,
            mode: None,
        };
        record(temp.path(), &line).expect("record");
        fs::OpenOptions::new()
            .append(true)
            .open(temp.path().join(HISTORY))
            .and_then(|mut file| file.write_all(b"not json\n"))
            .expect("append");
        let asks = HistoryLine { to: Place::Ask, mode: Some("ask".to_owned()), ..line.clone() };
        record(temp.path(), &asks).expect("record");
        assert_eq!(history(temp.path()), [line, asks]);
    }
}
