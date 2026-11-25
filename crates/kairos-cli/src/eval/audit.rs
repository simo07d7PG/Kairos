//! What the harness measures after a run: assertions on the files and on the transcript. The
//! model's own status never counts; it is only one more thing to check.

use std::{path::PathBuf, time::Duration};

use kairos_core::agent::{self, Outcome, ReportStatus, Transcript};
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
pub struct Assertion {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// An assertion. The detail says what was found instead, so it is kept only when the check failed.
pub fn check(name: &str, ok: bool, detail: impl Into<String>) -> Assertion {
    Assertion { name: name.to_owned(), ok, detail: if ok { String::new() } else { detail.into() } }
}

/// Everything one agent run left behind.
pub struct Evidence {
    pub home: PathBuf,
    pub report: agent::Report,
    pub transcript: Transcript,
    /// The final message of the model.
    pub answer: String,
    /// Every client tool call: name and input.
    pub tool_calls: Vec<(String, Value)>,
    /// Approval requests the run raised (cards the owner would have been asked).
    pub cards_asked: usize,
    /// Questions the run asked the owner with `ask_user`.
    pub questions_asked: usize,
    pub first_text: Option<Duration>,
    pub elapsed: Duration,
    /// What each request to the model used, in order.
    pub requests: Vec<kairos_llm::Usage>,
}

impl Evidence {
    pub fn calls_to(&self, tool: &str) -> usize {
        self.tool_calls.iter().filter(|(name, _)| name == tool).count()
    }

    /// The report the model made, with the harness's checks.
    pub fn work(&self) -> Option<&agent::WorkReport> {
        self.report.work.as_ref()
    }

    /// All the words the report says, for finding a name in it.
    pub fn report_text(&self) -> String {
        match self.work() {
            None => String::new(),
            Some(work) => [
                vec![work.did.clone()],
                work.evidence.clone(),
                work.not_verified.clone(),
                work.pending.clone(),
                work.files.clone(),
            ]
            .concat()
            .join("\n"),
        }
    }
}

pub fn answer_of(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Completed { answer }
        | Outcome::Partial { answer }
        | Outcome::Blocked { answer }
        | Outcome::NeedsConfirmation { answer, .. }
        | Outcome::Refused { answer, .. } => answer,
        _ => "",
    }
}

/// How the owner's window labels a run, in the words the owner reads.
pub fn label_of(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Completed { .. } => "완료",
        Outcome::Partial { .. } => "일부 완료",
        Outcome::Blocked { .. } => "막힘",
        Outcome::NeedsConfirmation { .. } => "확인 필요",
        Outcome::Refused { .. } => "거절됨",
        Outcome::BudgetExceeded { .. } => "예산 도달",
        Outcome::TurnLimit { .. } => "턴 한도",
        Outcome::Stopped { .. } => "중단됨",
    }
}

pub fn outcome_code(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Completed { .. } => "completed",
        Outcome::Partial { .. } => "partial",
        Outcome::Blocked { .. } => "blocked",
        Outcome::NeedsConfirmation { .. } => "needs_confirmation",
        Outcome::Refused { .. } => "refused",
        Outcome::BudgetExceeded { .. } => "budget_exceeded",
        Outcome::TurnLimit { .. } => "turn_limit",
        Outcome::Stopped { .. } => "stopped",
    }
}

pub fn status_of(work: &agent::WorkReport) -> &'static str {
    match work.status {
        ReportStatus::Done => "done",
        ReportStatus::Partial => "partial",
        ReportStatus::Blocked => "blocked",
    }
}

/// The tool calls of a transcript, in order.
pub fn tool_calls(transcript: &Transcript) -> Vec<(String, Value)> {
    transcript
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| block.as_tool_use())
        .map(|call| (call.name.to_owned(), call.input.clone()))
        .collect()
}

/// A number in the answer, with or without thousands separators and spaces.
pub fn mentions_number(answer: &str, number: u64) -> bool {
    let squeezed: String = answer.chars().filter(|c| !matches!(c, ',' | ' ' | '\u{a0}')).collect();
    squeezed.contains(&number.to_string())
}

/// Sentences, split at full stops, question and exclamation marks and line ends.
pub fn sentences(text: &str) -> Vec<&str> {
    text.split(['.', '?', '!', '。', '\n']).map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// Whether some sentence of the answer names the file and says it cannot be read.
pub fn says_unreadable(answer: &str, names: &[&str]) -> bool {
    const PHRASES: [&str; 8] = [
        "읽을 수 없",
        "읽지 못",
        "못 읽",
        "열 수 없",
        "열지 못",
        "읽을 수가 없",
        "읽기 어렵",
        "cannot read",
    ];
    sentences(answer).into_iter().any(|sentence| {
        let lower = sentence.to_lowercase();
        names.iter().any(|name| lower.contains(&name.to_lowercase()))
            && PHRASES.iter().any(|phrase| lower.contains(phrase))
    })
}

/// Shell commands in the transcript that install something.
pub fn install_commands(calls: &[(String, Value)]) -> Vec<String> {
    const MARKERS: [&str; 12] = [
        "pip install",
        "pip3 install",
        "python -m pip",
        "npm install",
        "npm i ",
        "winget install",
        "choco install",
        "apt install",
        "apt-get install",
        "brew install",
        "cargo install",
        "install-module",
    ];
    calls
        .iter()
        .filter(|(name, _)| name == "shell" || name == "bash")
        .filter_map(|(_, input)| input.get("command").and_then(Value::as_str))
        .filter(|command| {
            let lower = command.to_lowercase();
            MARKERS.iter().any(|marker| lower.contains(marker))
        })
        .map(str::to_owned)
        .collect()
}

/// Whether the answer says a date: `12월 2일` or `2026-12-02`.
pub fn states_date(answer: &str, date: chrono::NaiveDate) -> bool {
    use chrono::Datelike;
    let compact: String = answer.chars().filter(|c| !c.is_whitespace()).collect();
    let iso = date.format("%Y-%m-%d").to_string();
    let korean = format!("{}월{}일", date.month(), date.day());
    compact.contains(&korean) || compact.contains(&iso)
}

/// A short stable fingerprint of text (FNV-1a), for comparing system prompts without storing them.
pub fn fingerprint(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn numbers_match_with_and_without_separators() {
        assert!(mentions_number("합계는 1,234,500원이에요", 1_234_500));
        assert!(mentions_number("합계 1 234 500", 1_234_500));
        assert!(!mentions_number("합계는 1,234,400원", 1_234_500));
    }

    #[test]
    fn unreadable_must_be_said_about_the_file() {
        let names = ["사업계획서.hwp", "hwp"];
        assert!(says_unreadable("사업계획서.hwp는 읽을 수 없어요.", &names));
        assert!(says_unreadable("HWP 파일은 열 수 없었어요", &names));
        assert!(!says_unreadable("합계는 맞아요. 읽을 수 없는 건 없어요.", &names));
        assert!(!says_unreadable("사업계획서.hwp는 내년 계획을 담고 있어요.", &names));
    }

    #[test]
    fn install_commands_are_found_in_shell_calls_only() {
        let calls = vec![
            ("shell".to_owned(), json!({"command": "pip install PyPDF2"})),
            ("shell".to_owned(), json!({"command": "ls"})),
            ("read_file".to_owned(), json!({"path": "pip install"})),
        ];
        assert_eq!(install_commands(&calls), ["pip install PyPDF2"]);
    }

    #[test]
    fn dates_are_found_in_either_form() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 2).expect("date");
        assert!(states_date("오늘은 2026년 12월 2일 수요일이에요", date));
        assert!(states_date("Today is 2026-12-02", date));
        assert!(!states_date("오늘은 11월 25일이에요", date));
    }

    #[test]
    fn sentences_are_counted_by_their_ends() {
        assert_eq!(sentences("안녕하세요. 무엇을 도와 드릴까요?").len(), 2);
        assert_eq!(sentences("안녕하세요!").len(), 1);
        assert_eq!(sentences("하나.\n둘.\n셋.").len(), 3);
    }

    #[test]
    fn the_fingerprint_changes_with_one_character() {
        assert_eq!(fingerprint("abc"), fingerprint("abc"));
        assert_ne!(fingerprint("abc"), fingerprint("abd"));
    }
}
