//! Message classes: what may interrupt the owner, and how.
//!
//! Everything Kairos says on its own is in the thread. Whether it also interrupts is its class:
//! `now` (a toast while he is at the PC), `digest` (held for his next return) or `log` (the
//! thread only). Cards and due promises are `now`; a probe's message is `now` at most three
//! times a day, and never while an earlier one of the same promise waits for his reply; what
//! Kairos says when he returns is `log`. A plan review's card is `now` within the same share.
//! The notification settings and quiet hours (`notify.rs`) hold the rest back, and promises and
//! probes wait out quiet hours before they wake the model at all. Nothing reaches him while he
//! is away, so a `now` message then waits for his return like a `digest`.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::Duration,
};

use chrono::{DateTime, Utc};
use kairos_core::notify::Kind;
use serde::{Deserialize, Serialize};

use crate::jobs::TaskManager;

/// Unsolicited `now` messages a day, beyond due promises and cards.
pub const MAX_UNSOLICITED: u32 = 3;
/// With no input for this long he is away from the PC.
pub const AWAY_AFTER: Duration = Duration::from_secs(5 * 60);
const FILE: &str = "reach.json";
/// Most held messages kept for his return.
const MAX_HELD: usize = 20;

/// How long the PC has had no input, when the system can tell.
pub type IdleProbe = Arc<dyn Fn() -> Option<Duration> + Send + Sync>;

/// Why the desk spoke, for deciding its message's class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// A promise came due: `now`.
    Promise,
    /// A promise's probe saw a change: `now` within the day's share.
    Probe { id: u64 },
    /// A plan review put a card out: `now` within the day's share.
    Review,
}

/// A message held for his return.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// RFC 3339.
    pub at: String,
    pub text: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Ledger {
    /// The owner's local day the count is for, `YYYY-MM-DD`.
    #[serde(default)]
    day: String,
    #[serde(default)]
    unsolicited: u32,
    #[serde(default)]
    held: Vec<Held>,
    /// Things put aside that he was already reminded of.
    #[serde(default)]
    reminded: Vec<String>,
}

pub struct Reach {
    path: PathBuf,
    lock: Mutex<()>,
    idle: RwLock<IdleProbe>,
}

impl Reach {
    pub fn new(root: &Path) -> Self {
        Self {
            path: root.join(FILE),
            lock: Mutex::new(()),
            idle: RwLock::new(Arc::new(kairos_desktop::idle_time)),
        }
    }

    pub fn set_idle_probe(&self, probe: IdleProbe) {
        *self.idle.write().unwrap_or_else(PoisonError::into_inner) = probe;
    }

    pub fn idle(&self) -> Option<Duration> {
        let probe = self.idle.read().unwrap_or_else(PoisonError::into_inner).clone();
        probe()
    }

    fn change<T>(&self, edit: impl FnOnce(&mut Ledger) -> T) -> T {
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ledger: Ledger = fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let out = edit(&mut ledger);
        if let Err(error) = crate::store::write_atomic(&self.path, &ledger) {
            tracing::warn!(%error, "cannot save the message ledger");
        }
        out
    }

    /// Counts one unsolicited message on `day`; `false` when the day's share is used up.
    pub fn take_unsolicited(&self, day: &str) -> bool {
        self.change(|ledger| {
            if ledger.day != day {
                ledger.day = day.to_owned();
                ledger.unsolicited = 0;
            }
            if ledger.unsolicited >= MAX_UNSOLICITED {
                return false;
            }
            ledger.unsolicited += 1;
            true
        })
    }

    /// Whether the day's share of unsolicited messages has room left on `day`.
    pub fn unsolicited_left(&self, day: &str) -> bool {
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let ledger: Ledger = fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        ledger.day != day || ledger.unsolicited < MAX_UNSOLICITED
    }

    /// Keeps a message for his return.
    pub fn hold(&self, at: &str, text: &str) {
        self.change(|ledger| {
            ledger.held.push(Held { at: at.to_owned(), text: crate::jobs::clip(text, 600) });
            let over = ledger.held.len().saturating_sub(MAX_HELD);
            ledger.held.drain(..over);
        });
    }

    #[cfg(test)]
    pub fn held(&self) -> Vec<Held> {
        self.change(|ledger| ledger.held.clone())
    }

    pub fn take_held(&self) -> Vec<Held> {
        self.change(|ledger| std::mem::take(&mut ledger.held))
    }

    /// Of `ids`, those he was not reminded of yet; they count as reminded from now on.
    pub fn remind_once(&self, ids: &[String]) -> Vec<String> {
        self.change(|ledger| {
            let new: Vec<String> =
                ids.iter().filter(|id| !ledger.reminded.contains(id)).cloned().collect();
            ledger.reminded.extend(new.iter().cloned());
            // Holds that were emptied or restored need not be remembered.
            ledger.reminded.retain(|id| ids.contains(id));
            new
        })
    }
}

impl TaskManager {
    /// Whether he is away from the PC: the window has not had the focus in the last minute and
    /// the PC has had no input for a while (or cannot tell).
    pub fn owner_away(&self) -> bool {
        if self.activity().focused_recently() {
            return false;
        }
        self.reach().idle().is_none_or(|idle| idle >= AWAY_AFTER)
    }

    /// What the desk said for a wake with `cause`, delivered by its class.
    pub(crate) fn reach_out(&self, cause: Cause, text: &str, now: DateTime<Utc>) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        match cause {
            Cause::Promise => {
                if self.owner_away() {
                    // Nothing reaches him away from the PC: it waits for his return.
                    self.reach().hold(&now.to_rfc3339(), text);
                    tracing::info!("a due promise's message waits for the owner's return");
                    return;
                }
                self.interrupt(text);
            }
            Cause::Probe { id } => {
                let store = self.followups();
                // His last message when it spoke before; the same mark means he has not answered.
                let mark = self.thread().last_owner_seq().unwrap_or(0);
                let repeat = store.get(id).is_some_and(|item| item.spoke_after == Some(mark));
                let day = now.with_timezone(&self.toolbox().clock.zone()).format("%Y-%m-%d");
                // "이런 건 알리지 마": his profile holds probe news back for his return.
                let muted =
                    self.memory_on() && self.memory().muted(kairos_core::memory::Mute::ProbeNews);
                let unreachable = self.owner_away();
                if repeat
                    || muted
                    || unreachable
                    || !self.reach().take_unsolicited(&day.to_string())
                {
                    // In the thread already; it waits for his return instead of interrupting.
                    self.reach().hold(&now.to_rfc3339(), text);
                    tracing::info!(
                        id,
                        repeat,
                        muted,
                        unreachable,
                        "a probe's message is held for the owner's return"
                    );
                    return;
                }
                let _ = store.spoke(id, mark);
                self.interrupt(text);
            }
            Cause::Review => {
                let day = now.with_timezone(&self.toolbox().clock.zone()).format("%Y-%m-%d");
                if self.owner_away() || !self.reach().take_unsolicited(&day.to_string()) {
                    // The card is in the thread; it waits for his return instead of interrupting.
                    self.reach().hold(&now.to_rfc3339(), text);
                    tracing::info!("a plan review's card is held for the owner's return");
                    return;
                }
                self.interrupt(text);
            }
        }
    }

    /// A `now` message: a toast at the PC (the app's and the bridge's part).
    fn interrupt(&self, text: &str) {
        self.activity().emit("~thread", "Kairos", Kind::Proactive, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_unsolicited_messages_a_day_then_they_wait_for_his_return() {
        let dir = tempfile::tempdir().expect("temp dir");
        let reach = Reach::new(dir.path());
        for _ in 0..MAX_UNSOLICITED {
            assert!(reach.take_unsolicited("2026-11-25"));
        }
        assert!(!reach.take_unsolicited("2026-11-25"));
        assert!(reach.take_unsolicited("2026-11-26"), "a new day");
        reach.hold("t", "계약서가 들어왔어요");
        assert_eq!(Reach::new(dir.path()).held().len(), 1, "kept on disk");
        assert_eq!(reach.take_held().len(), 1);
        assert!(reach.held().is_empty());
    }

    #[test]
    fn a_hold_is_mentioned_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let reach = Reach::new(dir.path());
        let ids = vec!["1".to_owned(), "2".to_owned()];
        assert_eq!(reach.remind_once(&ids), ids);
        assert!(reach.remind_once(&ids).is_empty());
        assert_eq!(reach.remind_once(&["2".to_owned(), "3".to_owned()]), ["3"]);
    }
}
