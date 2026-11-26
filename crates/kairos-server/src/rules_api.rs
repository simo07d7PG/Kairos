//! How the kinds of action the owner can allow appear in the API: what a grant or a choice for
//! the rest of a job covers.

use kairos_core::rules::{RuleOffer, RuleSpec};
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
        /// The recipients it covers; empty covers any.
        #[serde(default)]
        recipients: Vec<String>,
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
            RuleSpec::Mcp { server, tool, recipients } => Self::Mcp {
                server: server.clone(),
                tool: tool.clone(),
                recipients: recipients.clone(),
            },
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
