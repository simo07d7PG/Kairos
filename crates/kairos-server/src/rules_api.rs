//! How "always allow" rules appear in the API: what a rule allows, and the
//! stored rules with when they were made and last used.

use kairos_core::rules::{RuleOffer, RuleSpec, StoredRule};
use serde::{Deserialize, Serialize};

/// What a rule allows, for display.
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "RuleSpec"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuleView {
    /// One simple command starting with these words, when it needs approval for `reason`.
    Shell {
        words: Vec<String>,
        reason: String,
    },
    /// Like `Shell`, for the `bash` tool (WSL).
    WslShell {
        words: Vec<String>,
        reason: String,
    },
    Mcp {
        server: String,
        tool: String,
    },
    /// Writes with the file editor to this folder and below.
    Folder {
        path: String,
    },
    Screen,
    Memory,
}

impl From<&RuleSpec> for RuleView {
    fn from(spec: &RuleSpec) -> Self {
        match spec {
            RuleSpec::Shell { words, reason } => {
                Self::Shell { words: words.clone(), reason: reason.to_string() }
            }
            RuleSpec::WslShell { words, reason } => {
                Self::WslShell { words: words.clone(), reason: reason.to_string() }
            }
            RuleSpec::Mcp { server, tool } => {
                Self::Mcp { server: server.clone(), tool: tool.clone() }
            }
            RuleSpec::Folder { path } => Self::Folder { path: path.clone() },
            RuleSpec::Screen => Self::Screen,
            RuleSpec::Memory => Self::Memory,
        }
    }
}

/// What the user may choose to remember with an approval.
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "RuleOffer"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleOfferView {
    pub rule: RuleView,
    /// Whether it can be stored for good, not only for this conversation.
    pub always: bool,
}

impl From<&RuleOffer> for RuleOfferView {
    fn from(offer: &RuleOffer) -> Self {
        Self { rule: (&offer.spec).into(), always: offer.always }
    }
}

/// How long a remembered choice lasts.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Remember {
    /// For the rest of the conversation.
    Task,
    /// As a stored rule.
    Always,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleScopeView {
    Task,
    Saved,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "StoredRule"))]
#[derive(Debug, Clone, Serialize)]
pub struct RuleItem {
    pub id: String,
    pub rule: RuleView,
    /// RFC 3339.
    pub created_at: String,
    pub last_used_at: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub uses: u64,
}

impl From<StoredRule> for RuleItem {
    fn from(rule: StoredRule) -> Self {
        Self {
            id: rule.id,
            rule: (&rule.spec).into(),
            created_at: rule.created_at,
            last_used_at: rule.last_used_at,
            uses: rule.uses,
        }
    }
}
