//! What each tool call does to the world: the one registry authority follows.
//!
//! - **Read**: changes nothing outside the conversation. Runs alone.
//! - **Own**: Kairos's own records that later work trusts (the profile and notes, skills,
//!   promises).
//!   Their approval policy decides when they ask, and they keep a history.
//! - **Reversible**: the file tools and the editor's writes. Run alone and are recorded in the
//!   run's undo record, so the owner can take a report's changes back.
//! - **Outward**: leaves the computer (a connected tool that may change things, a command that
//!   sends or publishes). A card first, unless a grant covers it; no undo.
//! - **Irreversible**: payment, system settings, what the command review flags for a reason of
//!   its own, every command when the owner asked to review each. A card always; never granted.
//! - **Unchecked**: a command that passed the review, a screen action. Runs, and the report
//!   lists it as something that cannot be undone.
//!
//! The shell is not typed by its tool: each command gets its effect from the frozen review
//! (`tools::run_shell`), and a deleting command is refused with a pointer to the file tools.

use kairos_desktop::Action;
use kairos_llm::ToolUse;
use kairos_tools::{editor, files, mcp, mcp::McpSnapshot, memory, skills};
use serde::{Deserialize, Serialize};

use super::tools::{
    BUILD_EXTENSION_TOOL, COMPUTER_TOOLSET, ERASE_HISTORY_TOOL, FOLLOW_UP_TOOL, GOAL_TOOL,
    PROPOSE_TOOL, REMEMBER_TOOL, SET_ADDRESS_TOOL, SHELL_TOOL, WSL_TOOL,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Read,
    Own,
    Reversible,
    Outward,
    Irreversible,
    Unchecked,
}

impl Effect {
    /// A run that used a tool of this effect has to say how the work went (`report`).
    pub fn needs_report(self) -> bool {
        matches!(self, Self::Reversible | Self::Outward | Self::Irreversible | Self::Unchecked)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Own => "own",
            Self::Reversible => "reversible",
            Self::Outward => "outward",
            Self::Irreversible => "irreversible",
            Self::Unchecked => "unchecked",
        }
    }
}

/// The effect a call declares before it runs. A shell command is `Unchecked` here; its review
/// may make it outward or irreversible, or refuse it.
pub fn of(mcp: Option<&McpSnapshot>, tool: &ToolUse<'_>) -> Effect {
    if tool.toolset == Some(COMPUTER_TOOLSET) {
        return match Action::parse(tool.name, tool.input) {
            Ok(action) if action.is_observation() => Effect::Read,
            _ => Effect::Unchecked,
        };
    }
    if tool.name.starts_with(mcp::TOOL_PREFIX) {
        let read_only =
            mcp.and_then(|snapshot| snapshot.find(tool.name)).is_some_and(|t| t.read_only);
        return if read_only { Effect::Read } else { Effect::Outward };
    }
    if files::is_file_tool(tool.name) {
        return Effect::Reversible;
    }
    match tool.name {
        SHELL_TOOL | WSL_TOOL => Effect::Unchecked,
        editor::TOOL_NAME => {
            if editor::Command::parse(tool.input).is_ok_and(|c| c.writes()) {
                Effect::Reversible
            } else {
                Effect::Read
            }
        }
        memory::TOOL_NAME => {
            if memory::is_write(tool.input) {
                Effect::Own
            } else {
                Effect::Read
            }
        }
        skills::TOOL_NAME => {
            if skills::is_write(tool.input) {
                Effect::Own
            } else {
                Effect::Read
            }
        }
        // A draft of an extension keeps nothing he trusts until he presses 추가.
        FOLLOW_UP_TOOL | REMEMBER_TOOL | SET_ADDRESS_TOOL | GOAL_TOOL | PROPOSE_TOOL
        | BUILD_EXTENSION_TOOL => Effect::Own,
        // Kept aside for a day, but the desk's session it resets does not come back.
        ERASE_HISTORY_TOOL => Effect::Irreversible,
        // Reading, asking, planning, notifying, reporting, handing work to a job, searching
        // tools: nothing outside the conversation changes.
        _ => Effect::Read,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call<'a>(name: &'a str, input: &'a serde_json::Value) -> ToolUse<'a> {
        ToolUse { id: "t", name, input, toolset: None }
    }

    #[test]
    fn every_tool_declares_one_effect() {
        let write = json!({"command": "create", "path": "a", "file_text": "x"});
        let view = json!({"command": "view", "path": "a"});
        let empty = json!({});
        assert_eq!(of(None, &call(editor::TOOL_NAME, &write)), Effect::Reversible);
        assert_eq!(of(None, &call(editor::TOOL_NAME, &view)), Effect::Read);
        assert_eq!(of(None, &call(files::HOLD_TOOL, &empty)), Effect::Reversible);
        assert_eq!(of(None, &call(SHELL_TOOL, &empty)), Effect::Unchecked);
        assert_eq!(of(None, &call("read_file", &empty)), Effect::Read);
        assert_eq!(
            of(None, &call("mcp__mail__send", &empty)),
            Effect::Outward,
            "unknown is outward"
        );
        assert_eq!(of(None, &call(FOLLOW_UP_TOOL, &empty)), Effect::Own);
        assert_eq!(of(None, &call(REMEMBER_TOOL, &empty)), Effect::Own);
        assert_eq!(of(None, &call(SET_ADDRESS_TOOL, &empty)), Effect::Own);
        assert_eq!(of(None, &call(GOAL_TOOL, &empty)), Effect::Own);
        assert_eq!(of(None, &call(PROPOSE_TOOL, &empty)), Effect::Own);
        assert_eq!(of(None, &call(BUILD_EXTENSION_TOOL, &empty)), Effect::Own);
        assert_eq!(of(None, &call(ERASE_HISTORY_TOOL, &empty)), Effect::Irreversible);
        assert_eq!(of(None, &call("recall", &empty)), Effect::Read);
        assert!(!Effect::Own.needs_report() && Effect::Reversible.needs_report());
        assert_eq!(serde_json::to_value(Effect::Irreversible).expect("json"), "irreversible");
    }
}
