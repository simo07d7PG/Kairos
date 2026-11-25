//! Tool executors.
//!
//! A shell, a file editor for Claude's `text_editor_20250728` tool, and an
//! MCP client for connected tool servers.
//! Tools are selected in this order: dedicated tools and MCP connectors,
//! saved skills, CLI and scripts, then GUI control as the last resort.

pub mod editor;
pub mod files;
#[doc(hidden)]
pub mod fixtures;
pub mod held;
pub mod history;
pub mod mcp;
pub mod memory;
pub mod output;
pub mod reader;
pub mod shell;
pub mod skills;
#[doc(hidden)]
pub mod testing;
pub mod trust;
pub mod undo;
pub mod wsl;
