//! Tool executors.
//!
//! M1 provides a shell and a file editor that works with Claude's
//! `text_editor_20250728` tool. MCP connectors and web tools arrive in M3.
//! Tools are selected in this order: dedicated tools and MCP connectors,
//! saved skills, CLI and scripts, then GUI control as the last resort.

pub mod editor;
pub mod output;
pub mod shell;
