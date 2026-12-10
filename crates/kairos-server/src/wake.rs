//! What wakes the desk: `wake.jsonl` in the data directory, one consumer.
//!
//! An owner's message, a job's report, an answered card, a promise that came due, a change a
//! promise's probe saw, his first presence of the day, a step of the first run, a note, a plan
//! review at his set hours, a proposed step he accepted, a change he asked for to an extension. Each is written before anything acts on
//! it and marked done only after the desk has handled it, so a wake survives a restart and is
//! handled once.

use std::{
    collections::VecDeque,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::attachments::AttachmentInfo;

pub const FILE: &str = "wake.jsonl";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeKind {
    /// He wrote in the thread.
    Owner {
        seq: u64,
        text: String,
        #[serde(default)]
        attachments: Vec<AttachmentInfo>,
    },
    /// A job ended; the host already drew its report. The desk takes note without a request.
    JobReport { job: String, text: String },
    /// He answered a card. A job's card resumes the job (the desk takes note); the desk's own
    /// card wakes it to make the call again.
    Decided { id: u64, owner: String, text: String },
    /// A promise came due (a schedule, in the wakes of earlier versions).
    FollowUp {
        /// `F-3` (an old schedule's id in earlier wakes).
        #[serde(alias = "schedule")]
        followup: String,
        /// What it says, in his words.
        #[serde(alias = "prompt")]
        what: String,
        /// The local time it was set for, `YYYY-MM-DD HH:MM`.
        due_at: String,
        /// The app was off or asleep then; it fires late and says so.
        #[serde(default)]
        missed: bool,
    },
    /// What a promise's probe watches changed; `change` says how, in English.
    Probe { followup: String, what: String, change: String },
    /// He is at the PC for the first time today; `text` says what happened since.
    FirstPresence { text: String },
    /// A step of the first run (`onboarding.rs`): the desk speaks.
    Onboarding { text: String },
    /// Something the desk should know, without a turn (his change on the 기억 screen).
    Noted { text: String },
    /// A plan review at one of his set hours (`slot`, `YYYY-MM-DD HH:MM`), or the day's plan at
    /// his first return (`today`).
    Review {
        slot: String,
        #[serde(default)]
        today: bool,
    },
    /// He asked for a change to an extension or its draft (`target`, `X-2` or `XD-3`); his
    /// words are thread entry `seq`.
    Revise { seq: u64, target: String, words: String },
    /// He pressed 하기 on a proposed step: the desk does it, on his word.
    Accepted {
        /// `S-4`.
        suggestion: String,
        title: String,
        action: String,
        /// Proposed after the session read outside content.
        #[serde(default)]
        outside: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wake {
    pub id: u64,
    pub at: String,
    #[serde(flatten)]
    pub kind: WakeKind,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Wake { wake: Wake },
    Done { done: u64 },
}

struct Inner {
    queue: VecDeque<Wake>,
    next: u64,
}

pub struct WakeQueue {
    path: PathBuf,
    inner: Mutex<Inner>,
    notify: Notify,
}

impl WakeQueue {
    /// Reads `root/wake.jsonl`; what is not done waits again, in order. The file is rewritten
    /// with only those, so it does not grow without end.
    pub fn load(root: &Path) -> Self {
        let path = root.join(FILE);
        let mut queue: VecDeque<Wake> = VecDeque::new();
        let mut next = 1;
        if let Ok(text) = fs::read_to_string(&path) {
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                match serde_json::from_str::<Line>(line) {
                    Ok(Line::Wake { wake }) => {
                        next = next.max(wake.id + 1);
                        queue.push_back(wake);
                    }
                    Ok(Line::Done { done }) => {
                        next = next.max(done + 1);
                        queue.retain(|wake| wake.id != done);
                    }
                    Err(error) => tracing::warn!(%error, "skipping a damaged wake line"),
                }
            }
        }
        let wakes = Self { path, inner: Mutex::new(Inner { queue, next }), notify: Notify::new() };
        wakes.rewrite();
        wakes
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn rewrite(&self) {
        let inner = self.lock();
        let mut text = String::new();
        for wake in &inner.queue {
            if let Ok(line) = serde_json::to_string(&Line::Wake { wake: wake.clone() }) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        // The highest number is kept, so numbers are never reused.
        if inner.queue.is_empty() && inner.next > 1 {
            text.push_str(&format!("{{\"done\":{}}}\n", inner.next - 1));
        }
        let temporary = self.path.with_extension("jsonl.tmp");
        let written = self
            .path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&temporary, text))
            .and_then(|()| fs::rename(&temporary, &self.path));
        if let Err(error) = written {
            tracing::warn!(%error, "cannot rewrite the wake queue");
        }
    }

    fn append(&self, line: &Line) {
        let written =
            serde_json::to_string(line).map_err(std::io::Error::other).and_then(|mut text| {
                text.push('\n');
                if let Some(parent) = self.path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
                file.write_all(text.as_bytes())?;
                file.sync_data()
            });
        if let Err(error) = written {
            tracing::warn!(%error, "cannot write the wake queue");
        }
    }

    /// Adds a wake and returns its number.
    pub fn push(&self, kind: WakeKind) -> u64 {
        let wake = {
            let mut inner = self.lock();
            let id = inner.next;
            inner.next += 1;
            let wake = Wake { id, at: chrono::Local::now().to_rfc3339(), kind };
            self.append(&Line::Wake { wake: wake.clone() });
            inner.queue.push_back(wake.clone());
            wake
        };
        self.notify.notify_one();
        wake.id
    }

    /// The oldest wake not done yet, without taking it.
    pub fn peek(&self) -> Option<Wake> {
        self.lock().queue.front().cloned()
    }

    /// Waits for a wake and returns the oldest, without taking it.
    pub async fn next(&self) -> Wake {
        loop {
            let notified = self.notify.notified();
            if let Some(wake) = self.peek() {
                return wake;
            }
            notified.await;
        }
    }

    /// Marks a wake done.
    pub fn done(&self, id: u64) {
        let mut inner = self.lock();
        let before = inner.queue.len();
        inner.queue.retain(|wake| wake.id != id);
        if inner.queue.len() != before {
            self.append(&Line::Done { done: id });
        }
    }

    /// Takes the owner's messages that wait behind `current`, for a desk turn that is still
    /// going: they reach it at its next safe point instead of waking it again.
    pub fn take_owner_messages(&self, current: u64) -> Vec<Wake> {
        let mut inner = self.lock();
        let taken: Vec<Wake> = inner
            .queue
            .iter()
            .filter(|wake| wake.id != current && matches!(wake.kind, WakeKind::Owner { .. }))
            .cloned()
            .collect();
        inner.queue.retain(|wake| !taken.iter().any(|t| t.id == wake.id));
        for wake in &taken {
            self.append(&Line::Done { done: wake.id });
        }
        taken
    }

    /// Wakes waiting, the one being handled included.
    pub fn waiting(&self) -> usize {
        self.lock().queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(seq: u64, text: &str) -> WakeKind {
        WakeKind::Owner { seq, text: text.to_owned(), attachments: Vec::new() }
    }

    #[test]
    fn a_schedule_wake_of_an_earlier_version_still_loads() {
        let dir = tempfile::tempdir().expect("temp dir");
        let old = r#"{"wake":{"id":4,"at":"2026-11-24T09:00:00+09:00","kind":"follow_up","schedule":"s1","name":"아침","prompt":"메일 정리","due_at":"2026-11-24 09:00"}}"#;
        fs::write(dir.path().join(FILE), format!("{old}\n")).expect("write");
        let queue = WakeQueue::load(dir.path());
        let wake = queue.peek().expect("kept");
        assert_eq!(
            wake.kind,
            WakeKind::FollowUp {
                followup: "s1".to_owned(),
                what: "메일 정리".to_owned(),
                due_at: "2026-11-24 09:00".to_owned(),
                missed: false,
            }
        );
    }

    #[test]
    fn an_owner_wake_with_the_via_of_an_earlier_version_still_loads() {
        let dir = tempfile::tempdir().expect("temp dir");
        let old = r#"{"wake":{"id":5,"at":"2026-11-26T09:00:00+09:00","kind":"owner","seq":3,"text":"안녕","via":"telegram"}}"#;
        fs::write(dir.path().join(FILE), format!("{old}\n")).expect("write");
        let queue = WakeQueue::load(dir.path());
        assert_eq!(queue.peek().expect("kept").kind, owner(3, "안녕"));
    }

    #[tokio::test]
    async fn wakes_survive_a_restart_until_done_and_numbers_are_never_reused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let queue = WakeQueue::load(dir.path());
        let first = queue.push(owner(1, "안녕"));
        let second =
            queue.push(WakeKind::JobReport { job: "j".to_owned(), text: "끝".to_owned() });
        assert_eq!(queue.next().await.id, first);
        queue.done(first);

        let queue = WakeQueue::load(dir.path());
        assert_eq!(queue.peek().map(|wake| wake.id), Some(second));
        queue.done(second);
        let queue = WakeQueue::load(dir.path());
        assert_eq!(queue.waiting(), 0);
        assert_eq!(queue.push(owner(2, "또")), second + 1);
    }

    #[test]
    fn a_running_turn_takes_the_owners_later_messages_and_leaves_the_rest() {
        let dir = tempfile::tempdir().expect("temp dir");
        let queue = WakeQueue::load(dir.path());
        let current = queue.push(owner(1, "보고서 만들어줘"));
        queue.push(WakeKind::JobReport { job: "j".to_owned(), text: "끝".to_owned() });
        queue.push(owner(2, "아니 PDF만"));
        let taken = queue.take_owner_messages(current);
        assert_eq!(taken.len(), 1);
        assert_eq!(queue.waiting(), 2);
        assert_eq!(WakeQueue::load(dir.path()).waiting(), 2);
    }
}
