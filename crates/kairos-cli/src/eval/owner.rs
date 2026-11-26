//! `kairos eval --owner`: the owner checklist of the design (section 11), on his own PC, with
//! the Kairos app running. It guides him through each item, waits for what the app records, and
//! asks him only what no record can show (whether a notification appeared, whether a console
//! window flashed). The record keeps what it observed in the app's records and what he
//! answered, each labelled as such, and nothing it did not see. It refuses to run without an
//! API key: the items use the real model through the app and spend real money (at most $5).
//!
//! After WP5 the first three items run; the last two need mail, calendar and the screen gate
//! (WP7) and are listed as not available yet.

use std::{
    fs,
    io::{BufRead, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

use anyhow::Context;
use chrono::{DateTime, FixedOffset};
use kairos_core::{Config, secrets, usage::Ledger};
use serde::Serialize;
use serde_json::{Value, json};

/// The whole checklist's time.
const LIMIT: Duration = Duration::from_secs(15 * 60);
/// The most the app may spend on it, in US dollars.
const MAX_USD: f64 = 5.0;
/// How long one item waits for its evidence.
const ITEM_WAIT: Duration = Duration::from_secs(6 * 60);
const POLL: Duration = Duration::from_secs(2);

/// One item of the checklist.
pub struct Item {
    pub id: &'static str,
    pub title: &'static str,
    /// Runnable in this version.
    pub available: bool,
}

pub const ITEMS: &[Item] = &[
    Item { id: "O1", title: "A toast opens the thread", available: true },
    Item { id: "O2", title: "No console window appears", available: true },
    Item { id: "O3", title: "A card is approved from Telegram", available: true },
    Item {
        id: "O4",
        title: "Today's real events are listed and a mail to himself goes through a card",
        available: false,
    },
    Item { id: "O5", title: "A click on a 보내기 button raises a card", available: false },
];

#[derive(Debug, Clone, Serialize)]
pub struct ItemRecord {
    pub id: String,
    pub title: String,
    /// `pass`, `fail`, `timed_out`, `not_ready`, `not_available` or `not_run`.
    pub state: String,
    /// What Kairos's own records showed.
    pub observed: Value,
    /// What he answered, in his words (`yes`, `no`, or nothing).
    pub answers: Value,
    pub minutes: f64,
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OwnerRecord {
    pub kairos: String,
    pub started_at: String,
    pub spent_usd: f64,
    pub items: Vec<ItemRecord>,
    pub note: String,
}

/// The thread's entries since `since`.
fn thread_since(root: &Path, since: DateTime<FixedOffset>) -> Vec<Value> {
    let mut files: Vec<PathBuf> = fs::read_dir(root.join("thread"))
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
        .iter()
        .filter_map(|f| fs::read_to_string(f).ok())
        .flat_map(|text| {
            text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect::<Vec<_>>()
        })
        .filter(|entry| {
            entry["at"]
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| at >= since)
        })
        .collect()
}

/// A promise made since `since` that came due: its number, what it says and when it fired.
pub fn promise_fired(root: &Path, since: DateTime<FixedOffset>) -> Option<Value> {
    let entries = thread_since(root, since);
    let made: Vec<u64> = entries
        .iter()
        .filter(|e| e["event"]["type"] == "promise" && e["event"]["action"] == "made")
        .filter_map(|e| e["event"]["id"].as_u64())
        .collect();
    entries
        .iter()
        .find(|e| {
            e["event"]["type"] == "promise"
                && e["event"]["action"] == "due"
                && e["event"]["id"].as_u64().is_some_and(|id| made.contains(&id))
        })
        .map(|e| json!({"promise": e["event"]["id"], "what": e["event"]["what"], "fired_at": e["at"]}))
}

/// A command the desk ran since `since`.
pub fn command_ran(root: &Path, since: DateTime<FixedOffset>) -> Option<Value> {
    thread_since(root, since)
        .into_iter()
        .find(|e| e["event"]["type"] == "tool_started" && e["event"]["name"] == "shell")
        .map(|e| json!({"command": e["event"]["summary"], "at": e["at"]}))
}

/// Whether a Telegram chat is paired.
pub fn telegram_paired(root: &Path) -> bool {
    root.join(kairos_core::security::TELEGRAM_FILE).exists()
}

/// A Telegram test card made since `since` and approved from Telegram.
pub fn test_card_approved(root: &Path, since: DateTime<FixedOffset>) -> Option<Value> {
    fs::read_dir(root.join("decisions"))
        .ok()?
        .flatten()
        .filter_map(|e| serde_json::from_str::<Value>(&fs::read_to_string(e.path()).ok()?).ok())
        .find(|record| {
            record["tool"] == kairos_server::TELEGRAM_TEST_TOOL
                && record["by"] == "telegram"
                && matches!(record["state"].as_str(), Some("approved" | "done"))
                && record["created_at"]
                    .as_str()
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| at >= since)
        })
        .map(|record| json!({"card": record["id"], "by": record["by"], "resolved_at": record["resolved_at"]}))
}

/// Asks him a yes-or-no question; `None` when nothing (or something else) was answered.
fn ask(input: &mut dyn BufRead, question: &str) -> Option<bool> {
    print!("{question} [y/n] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    input.read_line(&mut line).ok()?;
    match line.trim().to_lowercase().as_str() {
        "y" | "yes" | "응" | "네" => Some(true),
        "n" | "no" | "아니" | "아니요" => Some(false),
        _ => None,
    }
}

fn answer_word(answer: Option<bool>) -> Value {
    match answer {
        Some(true) => json!("yes"),
        Some(false) => json!("no"),
        None => Value::Null,
    }
}

/// Waits for `found` within the item's time and the checklist's, telling him it waits.
fn wait_for(deadline: Instant, found: impl Fn() -> Option<Value>) -> Option<Value> {
    let until = (Instant::now() + ITEM_WAIT).min(deadline);
    loop {
        if let Some(value) = found() {
            return Some(value);
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(POLL);
    }
}

/// Runs the checklist. Refuses without a key, and then writes nothing.
pub fn run(config: &Config, out: Option<PathBuf>) -> anyhow::Result<ExitCode> {
    if secrets::api_key().is_none() {
        println!(
            "REFUSED: no Claude API key (ANTHROPIC_API_KEY or the credential store). The owner \
             checklist uses the real model through the Kairos app, so it cannot run without one. \
             Nothing was run and nothing was recorded."
        );
        return Ok(ExitCode::FAILURE);
    }
    let dirs = config.data_dirs();
    let root = dirs.root.clone();
    let ledger = Ledger::new(dirs.usage.clone());
    let spent_before = ledger.today();
    let since = chrono::Local::now().fixed_offset();
    let started = Instant::now();
    let deadline = started + LIMIT;
    println!(
        "Kairos owner checklist: about 15 minutes, and the app may spend up to ${MAX_USD:.0}.\n\
         Keep the Kairos app running on this PC. What Kairos's records show is recorded as \
         observed; your answers are recorded as your answers. Nothing else is written.\n"
    );
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut items = Vec::new();
    for item in ITEMS {
        let item_started = Instant::now();
        let mut record = ItemRecord {
            id: item.id.to_owned(),
            title: item.title.to_owned(),
            state: String::new(),
            observed: Value::Null,
            answers: json!({}),
            minutes: 0.0,
            note: None,
        };
        let spent = ledger.today() - spent_before;
        if !item.available {
            record.state = "not_available".to_owned();
            record.note = Some("needs mail, calendar and the screen gate (WP7)".to_owned());
        } else if item.id == "O3" && !config.telegram.enabled {
            record.state = "disabled".to_owned();
            record.note = Some(
                "Telegram is off ([telegram] enabled = false, the default at the owner's request);                  skipped"
                    .to_owned(),
            );
            println!(
                "--- O3 {} ---
O3: disabled (Telegram is off in the config)
",
                item.title
            );
        } else if spent >= MAX_USD || Instant::now() >= deadline {
            record.state = "not_run".to_owned();
            record.note = Some(format!("the checklist's limit was reached (${spent:.2} spent)"));
        } else {
            println!("--- {} {} ---", item.id, item.title);
            match item.id {
                "O1" => {
                    println!(
                        "In Kairos, write: 2분 뒤에 '알림 시험'이라고 알려줘\nThen close the Kairos \
                         window (it stays in the tray), wait for the Windows notification, and \
                         click it. Waiting for the promise to come due..."
                    );
                    match wait_for(deadline, || promise_fired(&root, since)) {
                        Some(observed) => {
                            record.observed = observed;
                            std::thread::sleep(Duration::from_secs(5));
                            let shown = ask(&mut input, "Did a Windows notification appear?");
                            let opened = ask(
                                &mut input,
                                "When you clicked it, did Kairos open on the conversation (대화)?",
                            );
                            record.answers = json!({"notification_shown": answer_word(shown), "opened_the_thread": answer_word(opened)});
                            record.state = if shown == Some(true) && opened == Some(true) {
                                "pass"
                            } else {
                                "fail"
                            }
                            .to_owned();
                        }
                        None => record.state = "timed_out".to_owned(),
                    }
                }
                "O2" => {
                    println!(
                        "In Kairos, write: C 드라이브 남은 공간을 명령으로 확인해줘\nWatch the screen \
                         while it works. Waiting for the command..."
                    );
                    match wait_for(deadline, || command_ran(&root, since)) {
                        Some(observed) => {
                            record.observed = observed;
                            let flashed =
                                ask(&mut input, "Did a black console window appear, even briefly?");
                            record.answers = json!({"console_window": answer_word(flashed)});
                            record.state =
                                if flashed == Some(false) { "pass" } else { "fail" }.to_owned();
                        }
                        None => record.state = "timed_out".to_owned(),
                    }
                }
                _ => {
                    if telegram_paired(&root) {
                        println!(
                            "In Kairos, open 서랍 › 연결 › 텔레그램 and press '시험 카드 보내기'.\nOn \
                             your phone, press 허용 on the card in Telegram. Waiting for the \
                             approval..."
                        );
                        match wait_for(deadline, || test_card_approved(&root, since)) {
                            Some(observed) => {
                                record.observed = observed;
                                record.state = "pass".to_owned();
                            }
                            None => record.state = "timed_out".to_owned(),
                        }
                    } else {
                        record.state = "not_ready".to_owned();
                        record.note = Some(
                            "no Telegram chat is paired; pair one under 서랍 › 연결 › 텔레그램 first"
                                .to_owned(),
                        );
                    }
                }
            }
            println!("{}: {}\n", item.id, record.state);
        }
        record.minutes = item_started.elapsed().as_secs_f64() / 60.0;
        items.push(record);
    }
    let record = OwnerRecord {
        kairos: kairos_core::VERSION.to_owned(),
        started_at: since.to_rfc3339(),
        spent_usd: ledger.today() - spent_before,
        items,
        note: "observed: read from Kairos's records on this PC; answers: the owner's own"
            .to_owned(),
    };
    let dir = out.unwrap_or_else(|| root.join("eval"));
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let text = serde_json::to_string_pretty(&record)?;
    let path = dir.join(format!("owner-{stamp}.json"));
    fs::write(&path, &text)?;
    fs::write(dir.join("owner-latest.json"), &text)?;
    for item in &record.items {
        println!("{} {:<14} {}", item.id, item.state.to_uppercase(), item.title);
    }
    println!("Record: {}", path.display());
    let passed = record.items.iter().all(|i| i.state == "pass" || i.state == "not_available");
    Ok(if passed { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn since() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-11-25T14:00:00+09:00").expect("time")
    }

    fn thread(root: &Path, lines: &[Value]) {
        fs::create_dir_all(root.join("thread")).expect("dir");
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(root.join("thread").join("2026-11.jsonl"), text).expect("thread");
    }

    #[test]
    fn only_what_the_records_show_counts_as_observed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        assert!(promise_fired(root, since()).is_none());
        assert!(command_ran(root, since()).is_none());
        assert!(test_card_approved(root, since()).is_none());
        assert!(!telegram_paired(root));
        thread(
            root,
            &[
                // Before the checklist started: not counted.
                json!({"seq": 1, "at": "2026-11-25T13:00:00+09:00", "from": "desk", "event": {"type": "tool_started", "name": "shell", "summary": "old"}}),
                json!({"seq": 2, "at": "2026-11-25T14:01:00+09:00", "from": "desk", "event": {"type": "promise", "id": 3, "action": "made", "what": "알림 시험"}}),
                json!({"seq": 3, "at": "2026-11-25T14:03:00+09:00", "from": "host", "event": {"type": "promise", "id": 3, "action": "due", "what": "알림 시험"}}),
                json!({"seq": 4, "at": "2026-11-25T14:05:00+09:00", "from": "desk", "event": {"type": "tool_started", "name": "shell", "summary": "Get-PSDrive C"}}),
            ],
        );
        assert_eq!(promise_fired(root, since()).expect("fired")["promise"], 3);
        assert_eq!(command_ran(root, since()).expect("ran")["command"], "Get-PSDrive C");
        fs::create_dir_all(root.join("decisions")).expect("dir");
        let card = json!({"id": 9, "tool": "telegram_test", "by": "card", "state": "approved", "created_at": "2026-11-25T14:06:00+09:00"});
        fs::write(root.join("decisions").join("9.json"), card.to_string()).expect("card");
        assert!(test_card_approved(root, since()).is_none(), "approved in the app is not Telegram");
        let card = json!({"id": 9, "tool": "telegram_test", "by": "telegram", "state": "approved", "created_at": "2026-11-25T14:06:00+09:00"});
        fs::write(root.join("decisions").join("9.json"), card.to_string()).expect("card");
        assert_eq!(test_card_approved(root, since()).expect("approved")["card"], 9);
    }

    #[test]
    fn three_items_run_now_and_two_wait_for_wp7() {
        let available: Vec<&str> = ITEMS.iter().filter(|i| i.available).map(|i| i.id).collect();
        assert_eq!(available, ["O1", "O2", "O3"]);
        assert_eq!(ITEMS.len(), 5);
    }
}
