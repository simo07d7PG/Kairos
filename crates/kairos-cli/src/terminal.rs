//! Shows a running task in the terminal and asks the user for approvals
//! and answers on standard input.

use std::{
    io::{self, IsTerminal, Write},
    sync::{Mutex, PoisonError},
};

use anstream::{eprint, print};
use anstyle::{AnsiColor, Style};
use kairos_core::agent::{AgentEvent, ApprovalRequest, Asked, Decision, Host};

const DIM: Style = Style::new().dimmed();
const TOOL: Style = Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Cyan)));
const OK: Style = Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Green)));
const FAIL: Style = Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red)));
const WARN: Style = Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Yellow))).bold();

/// What kind of output was printed last, to place line breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    Nothing,
    Text,
    Thinking,
    Tool,
}

pub struct TerminalHost {
    interactive: bool,
    approve_all: bool,
    last: Mutex<Last>,
}

impl TerminalHost {
    pub fn new(approve_all: bool) -> Self {
        Self {
            interactive: io::stdin().is_terminal(),
            approve_all,
            last: Mutex::new(Last::Nothing),
        }
    }

    fn set_last(&self, next: Last) -> Last {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *last, next)
    }

    /// Ends the current line if something other than `kind` was printed.
    fn switch_to(&self, kind: Last) {
        let previous = self.set_last(kind);
        match previous {
            Last::Nothing => {}
            _ if previous == kind => {}
            // Tool lines already end with a line break.
            Last::Tool => print!("\n"),
            _ => print!("\n\n"),
        }
    }

    pub fn finish_output(&self) {
        match self.set_last(Last::Nothing) {
            Last::Nothing => {}
            Last::Tool => print!("\n"),
            _ => print!("\n\n"),
        }
        let _ = io::stdout().flush();
    }
}

fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("");
    let mut short: String = line.chars().take(max).collect();
    if line.chars().count() > max || text.lines().nth(1).is_some() {
        short.push('…');
    }
    short
}

async fn read_line() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim().to_owned()),
        }
    })
    .await
    .ok()
    .flatten()
}

impl Host for TerminalHost {
    fn event(&self, event: AgentEvent<'_>) {
        match event {
            AgentEvent::BlockStarted { kind: "thinking" } => self.switch_to(Last::Thinking),
            AgentEvent::BlockStarted { kind: "text" } => self.switch_to(Last::Text),
            AgentEvent::Text(text) => {
                self.switch_to(Last::Text);
                print!("{text}");
            }
            AgentEvent::Thinking(text) => {
                self.switch_to(Last::Thinking);
                print!("{DIM}{text}{DIM:#}");
            }
            AgentEvent::Retrying { attempt } => {
                self.switch_to(Last::Tool);
                print!("{WARN}↻ connection problem, retrying (attempt {attempt}){WARN:#}\n");
            }
            AgentEvent::ToolStarted { name, summary } => {
                self.switch_to(Last::Tool);
                let label = match name {
                    "str_replace_based_edit_tool" => "file",
                    "ask_user" => "question",
                    "computer" => "screen",
                    "ui_elements" => "controls",
                    other => other,
                };
                print!("{TOOL}▶ {label}{TOOL:#} {}\n", first_line(summary, 160));
            }
            AgentEvent::ToolFinished { ok, output } => {
                self.set_last(Last::Tool);
                if ok {
                    print!("  {OK}✓{OK:#} {DIM}{}{DIM:#}\n", first_line(output, 120));
                } else {
                    print!("  {FAIL}✗{FAIL:#} {}\n", first_line(output, 200));
                }
            }
            AgentEvent::ServerTool { name } => {
                self.switch_to(Last::Tool);
                print!("{TOOL}▶ {name}{TOOL:#} {DIM}(on Anthropic's servers){DIM:#}\n");
            }
            AgentEvent::Waiting { reason } => {
                self.switch_to(Last::Tool);
                print!("  {DIM}… waiting: {reason}{DIM:#}\n");
            }
            AgentEvent::Screenshot { path, .. } => {
                self.switch_to(Last::Tool);
                print!("  {DIM}saved {}{DIM:#}\n", path.display());
            }
            AgentEvent::AutoApproved { action, .. } => {
                self.switch_to(Last::Tool);
                print!("  {DIM}allowed by a rule: {}{DIM:#}\n", first_line(action, 120));
            }
            AgentEvent::Promise { id } => {
                self.switch_to(Last::Tool);
                print!("  {DIM}promise F-{id} saved; the app keeps it{DIM:#}\n");
            }
            AgentEvent::Remembered { id, action } => {
                self.switch_to(Last::Tool);
                print!("  {DIM}memory {id} {action}; see the 기억 tab{DIM:#}\n");
            }
            AgentEvent::Goal { id, action } => {
                self.switch_to(Last::Tool);
                print!("  {DIM}goal G-{id} {action}{DIM:#}\n");
            }
            AgentEvent::Tamper { kind, files, can_restore, .. } => {
                self.switch_to(Last::Tool);
                let what = if files.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", files.join(", "))
                };
                print!(
                    "{WARN}! a command changed Kairos's own {kind} files{what}; they are not trusted until you decide{}{WARN:#}\n",
                    if can_restore { " (the earlier copy is kept)" } else { "" }
                );
            }
            AgentEvent::BlockStarted { .. }
            | AgentEvent::Plan { .. }
            | AgentEvent::TurnStarted { .. }
            | AgentEvent::TurnFinished { .. } => {}
        }
        let _ = io::stdout().flush();
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        if self.approve(request).await { Decision::Allow } else { Decision::Deny }
    }

    async fn ask(&self, question: &str) -> Asked {
        self.switch_to(Last::Tool);
        print!("{WARN}? Kairos asks{WARN:#}\n  {question}\n");
        if !self.interactive {
            print!(
                "  {DIM}no terminal to answer on; Kairos will continue without an answer{DIM:#}\n"
            );
            return Asked::Unavailable;
        }
        print!("  > ");
        let _ = io::stdout().flush();
        read_line().await.map_or(Asked::Unavailable, Asked::Answer)
    }
}

impl TerminalHost {
    /// Asks on the terminal: in a terminal the owner answers at once, so nothing is parked.
    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.switch_to(Last::Tool);
        let reasons = request.reasons.join(", ");
        print!("{WARN}? Approval needed{WARN:#} ({reasons})\n  {}\n", request.action);
        if self.approve_all {
            print!("  {DIM}approved automatically (--approve-all){DIM:#}\n");
            return true;
        }
        if !self.interactive {
            print!("  {FAIL}declined: no terminal to ask on{FAIL:#}\n");
            return false;
        }
        print!("  Allow? [y/N] ");
        let _ = io::stdout().flush();
        let answer = read_line().await.unwrap_or_default().to_lowercase();
        matches!(answer.as_str(), "y" | "yes" | "네" | "예" | "ㅇ")
    }
}

/// Prints a warning line to standard error.
pub fn warn(message: &str) {
    eprint!("{WARN}warning:{WARN:#} {message}\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_line_marks_truncation() {
        assert_eq!(first_line("short", 10), "short");
        assert_eq!(first_line("abcdefghijk", 5), "abcde…");
        assert_eq!(first_line("one\ntwo", 10), "one…");
        assert_eq!(first_line("", 10), "");
    }
}
