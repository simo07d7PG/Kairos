//! The one thread: everything said and done between the owner and Kairos, with the time it
//! happened, kept as `thread/YYYY-MM.jsonl` in the data directory.
//!
//! The thread is what the owner sees, not what the model reads: a desk session holds its own
//! messages and opens from a handoff note and the last few thread messages. Jobs draw their
//! questions, approvals and reports in here as they are; their steps stay in their own log.
//! Lines are appended, and each line is synced before anyone is told about it, so a killed
//! process loses no message. The text the desk streams is kept open while it grows and written
//! as one entry when it ends. Only the owner's erase (`erase.rs`) takes entries out: the month
//! files it touches are rewritten whole, and followers are told to load the thread again.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use kairos_core::{clock::Clock, recall};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::events::TaskEvent;

pub const DIR: &str = "thread";
/// Entries a page of the thread holds unless the caller asks for fewer.
pub const PAGE: usize = 200;
const LIVE_BUFFER: usize = 4096;

/// Who an entry is from.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Owner,
    Desk,
    /// A job; the entry names it.
    Job,
    /// Kairos itself: a promise that came due, a restart.
    Host,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadEntry {
    #[cfg_attr(test, ts(type = "number"))]
    pub seq: u64,
    /// RFC 3339 with the local offset.
    pub at: String,
    pub from: Speaker,
    /// The job an entry is from or about.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub job: Option<String>,
    pub event: TaskEvent,
}

/// One message of the thread in words, for an opener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub seq: u64,
    pub at: String,
    pub who: &'static str,
    pub text: String,
}

#[derive(Default)]
struct RecallIndex {
    /// Entries up to this one are indexed.
    upto: u64,
    docs: Vec<std::sync::Arc<recall::Indexed>>,
}

/// What followers hear.
#[derive(Debug, Clone)]
pub enum Live {
    /// A new entry, or a piece of the streamed text of an entry.
    Entry(Box<ThreadEntry>),
    /// Entries were taken out or put back: what a follower has may be stale.
    Reset,
}

struct Inner {
    entries: Vec<ThreadEntry>,
    /// The text or thinking the desk is streaming; written when it ends.
    open: Option<ThreadEntry>,
    next: u64,
}

pub struct ThreadStore {
    dir: PathBuf,
    inner: Mutex<Inner>,
    /// The written entries in words, their terms counted once, for the recall of every message:
    /// the thread only grows, so only new entries are indexed (`docs` grows with it).
    index: Mutex<RecallIndex>,
    live: broadcast::Sender<Live>,
    /// Changes whenever entries are taken out or put back, so a client that reconnects knows
    /// the pages it kept may be stale. It starts from the process's start time, so it changes
    /// across restarts too.
    epoch: AtomicU64,
    /// Where an entry's time comes from: the toolbox's clock, fixed in tests.
    clock: Clock,
}

impl ThreadStore {
    /// Reads every month of the thread under `root/thread`. Lines that do not parse (a write
    /// cut off by a crash) are skipped. New entries are stamped with `clock`.
    pub fn load(root: &Path, clock: Clock) -> Self {
        let dir = root.join(DIR);
        let mut files: Vec<PathBuf> = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("jsonl"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        let mut entries = Vec::new();
        for file in files {
            let Ok(text) = fs::read_to_string(&file) else { continue };
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                match serde_json::from_str::<ThreadEntry>(line) {
                    Ok(entry) => entries.push(entry),
                    Err(error) => {
                        tracing::warn!(%error, file = %file.display(), "skipping a thread line")
                    }
                }
            }
        }
        entries.sort_by_key(|entry| entry.seq);
        let next = entries.last().map_or(1, |entry| entry.seq + 1);
        Self {
            dir,
            inner: Mutex::new(Inner { entries, open: None, next }),
            index: Mutex::new(RecallIndex::default()),
            live: broadcast::channel(LIVE_BUFFER).0,
            epoch: AtomicU64::new(process_epoch()),
            clock,
        }
    }

    /// See [`ThreadStore::epoch`]'s field.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The month file an entry is kept in.
    fn month_of(&self, entry: &ThreadEntry) -> String {
        chrono::DateTime::parse_from_rfc3339(&entry.at)
            .unwrap_or_else(|_| self.clock.now())
            .format("%Y-%m")
            .to_string()
    }

    fn write(&self, entry: &ThreadEntry) {
        let month = self.month_of(entry);
        let path = self.dir.join(format!("{month}.jsonl"));
        let written = fs::create_dir_all(&self.dir).and_then(|()| {
            let mut line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
            line.push('\n');
            let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
            file.write_all(line.as_bytes())?;
            file.sync_data()
        });
        if let Err(error) = written {
            tracing::warn!(%error, path = %path.display(), "cannot write the thread");
        }
    }

    /// Writes the streamed text, if any. Called under the lock.
    fn close_open(&self, inner: &mut Inner) {
        if let Some(open) = inner.open.take() {
            self.write(&open);
            inner.entries.push(open);
        }
    }

    /// Adds `event` and tells the followers. Streamed text grows one open entry (followers get
    /// each piece under its number); the other pieces of a stream are not kept. Returns the
    /// entry's number, when it has one.
    pub fn append(&self, from: Speaker, job: Option<&str>, event: TaskEvent) -> Option<u64> {
        let now = self.clock.now().to_rfc3339();
        let mut inner = self.lock();
        let entry = match &event {
            TaskEvent::Text { text: more } | TaskEvent::Thinking { text: more } => {
                let same = inner.open.as_ref().is_some_and(|open| {
                    open.from == from
                        && std::mem::discriminant(&open.event) == std::mem::discriminant(&event)
                });
                if same && let Some(open) = inner.open.as_mut() {
                    match &mut open.event {
                        TaskEvent::Text { text } | TaskEvent::Thinking { text } => {
                            text.push_str(more)
                        }
                        _ => {}
                    }
                    let piece = ThreadEntry { event, ..open.clone() };
                    let seq = piece.seq;
                    drop(inner);
                    let _ = self.live.send(Live::Entry(Box::new(piece)));
                    return Some(seq);
                }
                self.close_open(&mut inner);
                let seq = inner.next;
                inner.next += 1;
                let entry = ThreadEntry { seq, at: now, from, job: job.map(str::to_owned), event };
                inner.open = Some(entry.clone());
                entry
            }
            TaskEvent::BlockStarted { .. } => {
                self.close_open(&mut inner);
                return None;
            }
            other if other.is_streaming() => return None,
            _ => {
                self.close_open(&mut inner);
                let seq = inner.next;
                inner.next += 1;
                let entry = ThreadEntry { seq, at: now, from, job: job.map(str::to_owned), event };
                self.write(&entry);
                inner.entries.push(entry.clone());
                entry
            }
        };
        let seq = entry.seq;
        drop(inner);
        let _ = self.live.send(Live::Entry(Box::new(entry)));
        Some(seq)
    }

    /// Takes the entries numbered `seqs` out of the thread and its files, and returns them,
    /// oldest first. The month files they were in are rewritten whole, through a temporary
    /// file; one left empty is removed. Followers are told to load the thread again.
    pub fn remove(&self, seqs: &BTreeSet<u64>) -> std::io::Result<Vec<ThreadEntry>> {
        let mut inner = self.lock();
        self.close_open(&mut inner);
        let (removed, kept): (Vec<ThreadEntry>, Vec<ThreadEntry>) =
            std::mem::take(&mut inner.entries).into_iter().partition(|e| seqs.contains(&e.seq));
        inner.entries = kept;
        let months: BTreeSet<String> = removed.iter().map(|entry| self.month_of(entry)).collect();
        let written = self.rewrite_months(&inner, &months);
        if written.is_err() {
            // Nothing is taken out unless the files say so too.
            inner.entries.extend(removed);
            inner.entries.sort_by_key(|entry| entry.seq);
            return written.map(|()| Vec::new());
        }
        drop(inner);
        self.changed();
        Ok(removed)
    }

    /// Puts entries taken out by [`ThreadStore::remove`] back, under their own numbers.
    pub fn restore(&self, entries: Vec<ThreadEntry>) -> std::io::Result<usize> {
        let mut inner = self.lock();
        self.close_open(&mut inner);
        let known: BTreeSet<u64> = inner.entries.iter().map(|entry| entry.seq).collect();
        let fresh: Vec<ThreadEntry> =
            entries.into_iter().filter(|entry| !known.contains(&entry.seq)).collect();
        let count = fresh.len();
        let months: BTreeSet<String> = fresh.iter().map(|entry| self.month_of(entry)).collect();
        let next = fresh.iter().map(|entry| entry.seq + 1).max().unwrap_or(0);
        inner.entries.extend(fresh);
        inner.entries.sort_by_key(|entry| entry.seq);
        inner.next = inner.next.max(next);
        self.rewrite_months(&inner, &months)?;
        drop(inner);
        self.changed();
        Ok(count)
    }

    /// Writes the files of `months` from the entries in memory. Called under the lock.
    fn rewrite_months(&self, inner: &Inner, months: &BTreeSet<String>) -> std::io::Result<()> {
        let mut texts: BTreeMap<&str, String> =
            months.iter().map(|month| (month.as_str(), String::new())).collect();
        for entry in &inner.entries {
            let month = self.month_of(entry);
            if let Some(text) = texts.get_mut(month.as_str()) {
                text.push_str(&serde_json::to_string(entry).map_err(std::io::Error::other)?);
                text.push('\n');
            }
        }
        fs::create_dir_all(&self.dir)?;
        for (month, text) in texts {
            let path = self.dir.join(format!("{month}.jsonl"));
            if text.is_empty() {
                match fs::remove_file(&path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error);
                    }
                    _ => continue,
                }
            }
            let temporary = path.with_extension("jsonl.tmp");
            let mut file = fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_data()?;
            drop(file);
            fs::rename(&temporary, &path)?;
        }
        Ok(())
    }

    /// After entries were taken out or put back: the recall index starts over and followers
    /// load the thread again.
    fn changed(&self) {
        *self.index.lock().unwrap_or_else(PoisonError::into_inner) = RecallIndex::default();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.live.send(Live::Reset);
    }

    /// The number the next entry gets.
    pub fn next_seq(&self) -> u64 {
        self.lock().next
    }

    /// The number of the owner's last message, if he wrote any.
    pub fn last_owner_seq(&self) -> Option<u64> {
        let inner = self.lock();
        inner
            .entries
            .iter()
            .rev()
            .find(|entry| {
                entry.from == Speaker::Owner && matches!(entry.event, TaskEvent::UserMessage { .. })
            })
            .map(|entry| entry.seq)
    }

    /// Writes the streamed text now (the run ended or the process is closing).
    pub fn flush(&self) {
        let mut inner = self.lock();
        self.close_open(&mut inner);
    }

    /// Up to `limit` entries before `before` (all when `None`), oldest first, and whether
    /// older ones remain.
    pub fn window(&self, before: Option<u64>, limit: usize) -> (Vec<ThreadEntry>, bool) {
        let inner = self.lock();
        window_of(&inner, before, limit)
    }

    /// The newest page and a receiver for what comes after it, with nothing lost or repeated.
    pub fn follow(&self, limit: usize) -> (Vec<ThreadEntry>, bool, broadcast::Receiver<Live>) {
        let inner = self.lock();
        let (entries, more) = window_of(&inner, None, limit);
        let receiver = self.live.subscribe();
        (entries, more, receiver)
    }

    /// Every entry, for searching and for building an opener.
    pub fn all(&self) -> Vec<ThreadEntry> {
        let inner = self.lock();
        let mut all = inner.entries.clone();
        all.extend(inner.open.clone());
        all
    }

    /// The card that is the last thing in the thread, if one is: nothing he or Kairos said, no
    /// report and no note came after it. A card the desk raised counts from the end of the
    /// desk's turn, since it is shown after the words of that turn.
    pub fn last_card(&self) -> Option<u64> {
        let inner = self.lock();
        let mut last: Option<Option<u64>> = None;
        let mut desk_card: Option<u64> = None;
        for entry in inner.entries.iter().chain(inner.open.iter()) {
            match (&entry.from, &entry.event) {
                (Speaker::Desk, TaskEvent::ApprovalRequested { id, .. }) => desk_card = Some(*id),
                (Speaker::Desk, TaskEvent::Finished { .. }) => {
                    if let Some(id) = desk_card.take() {
                        last = Some(Some(id));
                    }
                }
                (_, TaskEvent::ApprovalRequested { id, .. })
                | (_, TaskEvent::QuestionAsked { id, .. }) => last = Some(Some(*id)),
                (Speaker::Owner, TaskEvent::UserMessage { .. })
                | (Speaker::Job, TaskEvent::Finished { .. })
                | (_, TaskEvent::Notice { .. })
                | (Speaker::Host, TaskEvent::Promise { .. })
                | (_, TaskEvent::Returned { .. })
                | (_, TaskEvent::Proposal { .. })
                | (_, TaskEvent::SkillDraft { .. })
                | (_, TaskEvent::Review { .. })
                | (_, TaskEvent::Offer { .. })
                | (_, TaskEvent::Tamper { .. }) => last = Some(None),
                (Speaker::Desk, TaskEvent::Text { text }) if !text.trim().is_empty() => {
                    last = Some(None)
                }
                _ => {}
            }
        }
        // A desk turn still going: its card comes after what it is saying.
        if desk_card.is_some() {
            return None;
        }
        last.flatten()
    }

    /// The last `count` messages in words: what the owner wrote, what Kairos said, the reports
    /// and questions of jobs. Oldest first.
    pub fn recent_said(&self, count: usize) -> Vec<Said> {
        let mut said: Vec<Said> = self.all().iter().filter_map(said_of).collect();
        let skip = said.len().saturating_sub(count);
        said.drain(..skip);
        said
    }

    /// The thread's messages as records `recall` searches, those before entry `before` only
    /// (the ones after it are in the session already).
    /// The written entries as indexed records (entries before `before` only), indexing what was
    /// written since the last call. The entry the desk is still streaming is left out.
    pub fn indexed(&self, before: Option<u64>) -> Vec<std::sync::Arc<recall::Indexed>> {
        let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        let (fresh, last): (Vec<recall::Doc>, Option<u64>) = {
            let inner = self.lock();
            let fresh = inner
                .entries
                .iter()
                .filter(|entry| entry.seq > index.upto)
                .filter_map(doc_of)
                .collect();
            (fresh, inner.entries.last().map(|entry| entry.seq))
        };
        if let Some(last) = last {
            index.upto = index.upto.max(last);
        }
        index
            .docs
            .extend(fresh.into_iter().map(|doc| std::sync::Arc::new(recall::Indexed::new(doc))));
        index
            .docs
            .iter()
            .filter(|indexed| {
                before.is_none_or(|before| indexed.doc.seq.is_some_and(|seq| seq < before))
            })
            .cloned()
            .collect()
    }

    pub fn docs(&self, before: Option<u64>) -> Vec<recall::Doc> {
        self.all()
            .iter()
            .filter(|entry| before.is_none_or(|before| entry.seq < before))
            .filter_map(doc_of)
            .collect()
    }
}

/// A starting epoch that differs between runs of the process.
fn process_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |since| since.as_millis() as u64)
}

/// Whether an entry is something said (his words, Kairos's words, a report, a question).
pub(crate) fn is_said(entry: &ThreadEntry) -> bool {
    said_of(entry).is_some()
}

fn window_of(inner: &Inner, before: Option<u64>, limit: usize) -> (Vec<ThreadEntry>, bool) {
    let mut all: Vec<&ThreadEntry> = inner.entries.iter().chain(inner.open.iter()).collect();
    if let Some(before) = before {
        all.retain(|entry| entry.seq < before);
    }
    let start = all.len().saturating_sub(limit.max(1));
    (all[start..].iter().map(|entry| (*entry).clone()).collect(), start > 0)
}

/// An entry in words as a record for `recall`.
fn doc_of(entry: &ThreadEntry) -> Option<recall::Doc> {
    let said = said_of(entry)?;
    let who = match (&entry.from, said.who) {
        (Speaker::Job, _) => "job",
        (_, who) => who,
    };
    Some(recall::Doc {
        kind: recall::Kind::Thread,
        cite: format!("thread #{}, {who}", entry.seq),
        at: chrono::DateTime::parse_from_rfc3339(&entry.at).ok(),
        text: said.text,
        outside: false,
        seq: Some(entry.seq),
    })
}

fn said_of(entry: &ThreadEntry) -> Option<Said> {
    let at = chrono::DateTime::parse_from_rfc3339(&entry.at)
        .map(|at| at.format("%m-%d %H:%M").to_string())
        .unwrap_or_default();
    let (who, text) = match (&entry.from, &entry.event) {
        (Speaker::Owner, TaskEvent::UserMessage { text, attachments, .. }) => {
            let files: Vec<&str> = attachments.iter().map(|file| file.name.as_str()).collect();
            let text = if files.is_empty() {
                text.clone()
            } else {
                format!("{text} (attached: {})", files.join(", "))
            };
            ("owner", text)
        }
        (Speaker::Desk, TaskEvent::Text { text }) if !text.trim().is_empty() => {
            ("Kairos", text.clone())
        }
        (Speaker::Job, TaskEvent::Finished { status, report, answer, .. }) => {
            let did = report
                .as_ref()
                .map(|report| report.did.clone())
                .or_else(|| answer.clone())
                .unwrap_or_default();
            ("Kairos", format!("[job report: {}] {did}", crate::host::status_word(*status)))
        }
        (_, TaskEvent::QuestionAsked { question, .. }) => {
            ("Kairos", format!("[question] {question}"))
        }
        (Speaker::Host, TaskEvent::Notice { title, body }) => {
            ("Kairos", if body.is_empty() { title.clone() } else { format!("{title}: {body}") })
        }
        (_, TaskEvent::Promise { id, action, what, .. }) => {
            ("Kairos", format!("[promise F-{id} {action}] {what}"))
        }
        _ => return None,
    };
    Some(Said { seq: entry.seq, at, who, text })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> TaskEvent {
        TaskEvent::UserMessage { text: text.to_owned(), attachments: Vec::new(), steered: false }
    }

    #[test]
    fn the_recall_index_grows_with_the_thread_and_leaves_the_open_text_out() {
        let dir = tempfile::tempdir().expect("temp dir");
        let thread = ThreadStore::load(dir.path(), kairos_core::testing::clock());
        thread.append(Speaker::Owner, None, said("한빛상사 견적서 보내줘"));
        assert_eq!(thread.indexed(None).len(), 1);
        thread.append(Speaker::Desk, None, TaskEvent::Text { text: "네, 보낼게요".to_owned() });
        assert_eq!(thread.indexed(None).len(), 1, "the desk is still saying it");
        thread.append(Speaker::Owner, None, said("세무사님께도"));
        let cites: Vec<String> = thread.indexed(None).iter().map(|i| i.doc.cite.clone()).collect();
        assert_eq!(cites, ["thread #1, owner", "thread #2, Kairos", "thread #3, owner"]);
        assert_eq!(thread.indexed(Some(3)).len(), 2);
        let docs = thread.docs(None);
        let fresh: Vec<&str> = docs.iter().map(|d| d.cite.as_str()).collect();
        assert_eq!(fresh, cites, "the index says what a fresh read says");
    }

    #[test]
    fn entries_are_numbered_streamed_text_is_one_entry_and_a_reload_keeps_everything() {
        let dir = tempfile::tempdir().expect("temp dir");
        let thread = ThreadStore::load(dir.path(), kairos_core::testing::clock());
        let (_, _, mut live) = thread.follow(10);
        assert_eq!(thread.append(Speaker::Owner, None, said("안녕")), Some(1));
        thread.append(Speaker::Desk, None, TaskEvent::Text { text: "안녕".to_owned() });
        thread.append(Speaker::Desk, None, TaskEvent::Text { text: "하세요".to_owned() });
        assert_eq!(thread.append(Speaker::Desk, None, TaskEvent::TurnStarted { turn: 1 }), None);
        let pieces: Vec<ThreadEntry> = (0..3)
            .map(|_| match live.try_recv().expect("live") {
                Live::Entry(entry) => *entry,
                Live::Reset => panic!("nothing was taken out"),
            })
            .collect();
        assert_eq!(pieces[1].seq, 2);
        assert_eq!(pieces[2].seq, 2, "a piece of the open text keeps its number");
        // Not yet on disk: a reload sees the owner's message only.
        assert_eq!(ThreadStore::load(dir.path(), kairos_core::testing::clock()).all().len(), 1);
        thread.append(Speaker::Owner, None, said("고마워"));
        let reloaded = ThreadStore::load(dir.path(), kairos_core::testing::clock());
        // Stamped with the clock it was given, and filed under that month.
        assert_eq!(reloaded.all()[0].at, kairos_core::testing::MOMENT);
        assert!(dir.path().join(DIR).join("2026-11.jsonl").exists());
        let all = reloaded.all();
        assert_eq!(all.len(), 3);
        assert_eq!(all[1].event, TaskEvent::Text { text: "안녕하세요".to_owned() });
        assert_eq!(all[2].seq, 3);
        assert_eq!(reloaded.append(Speaker::Owner, None, said("또")), Some(4));

        let (page, more) = reloaded.window(None, 2);
        assert_eq!(page.iter().map(|e| e.seq).collect::<Vec<_>>(), [3, 4]);
        assert!(more);
        let (older, more) = reloaded.window(Some(3), 10);
        assert_eq!(older.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);
        assert!(!more);
        let recent = reloaded.recent_said(2);
        assert_eq!(recent.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["고마워", "또"]);
        let docs = reloaded.docs(Some(4));
        assert_eq!(
            docs.iter().map(|d| d.cite.as_str()).collect::<Vec<_>>(),
            ["thread #1, owner", "thread #2, Kairos", "thread #3, owner"]
        );
    }

    #[test]
    fn entries_taken_out_leave_their_files_and_come_back_under_their_numbers() {
        let dir = tempfile::tempdir().expect("temp dir");
        let thread = ThreadStore::load(dir.path(), kairos_core::testing::clock());
        for text in ["하나", "둘", "셋"] {
            thread.append(Speaker::Owner, None, said(text));
        }
        assert_eq!(thread.indexed(None).len(), 3);
        let epoch = thread.epoch();
        let (_, _, mut live) = thread.follow(10);
        let removed = thread.remove(&BTreeSet::from([2])).expect("removed");
        assert_eq!(removed.iter().map(|e| e.seq).collect::<Vec<_>>(), [2]);
        assert!(matches!(live.try_recv(), Ok(Live::Reset)), "followers reload");
        assert_ne!(thread.epoch(), epoch);
        assert_eq!(thread.indexed(None).len(), 2, "the index starts over");
        let reloaded = ThreadStore::load(dir.path(), kairos_core::testing::clock());
        assert_eq!(reloaded.all().iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 3]);
        // A month left empty has no file.
        let all: BTreeSet<u64> = [1, 3].into();
        let month = dir.path().join(DIR).join("2026-11.jsonl");
        thread.remove(&all).expect("removed");
        assert!(!month.exists());
        assert_eq!(thread.append(Speaker::Owner, None, said("넷")), Some(4), "numbers go on");

        let mut back = removed;
        back.extend(ThreadStore::load(dir.path(), kairos_core::testing::clock()).all());
        assert_eq!(thread.restore(back).expect("restored"), 1, "4 is there already");
        let reloaded = ThreadStore::load(dir.path(), kairos_core::testing::clock());
        assert_eq!(reloaded.all().iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 4]);
    }

    #[test]
    fn entries_with_the_telegram_fields_of_an_earlier_version_still_load() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::create_dir_all(dir.path().join(DIR)).expect("dir");
        let old = [
            r#"{"seq":1,"at":"2026-11-26T09:00:00+09:00","from":"owner","event":{"type":"user_message","text":"안녕","via":"telegram"}}"#,
            r#"{"seq":2,"at":"2026-11-26T09:01:00+09:00","from":"owner","event":{"type":"approval_resolved","id":4,"approved":true,"by":"telegram"}}"#,
            r#"{"seq":3,"at":"2026-11-26T09:02:00+09:00","from":"host","event":{"type":"offer","kind":"telegram"}}"#,
        ];
        fs::write(dir.path().join(DIR).join("2026-11.jsonl"), old.join("\n")).expect("write");
        let all = ThreadStore::load(dir.path(), kairos_core::testing::clock()).all();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].event, said("안녕"));
    }

    fn card(id: u64) -> TaskEvent {
        TaskEvent::ApprovalRequested {
            id,
            action: "send".to_owned(),
            reasons: Vec::new(),
            offer: None,
            effect: None,
            tool: None,
            input: None,
            grantable: false,
            expires_at: None,
            headline: None,
            noun: None,
        }
    }

    fn ended() -> TaskEvent {
        TaskEvent::Finished {
            status: crate::events::Status::Completed,
            message: String::new(),
            answer: None,
            transcript: None,
            report: None,
            reason: None,
            undo: None,
        }
    }

    #[test]
    fn the_last_card_is_the_last_thing_said_and_a_desk_card_follows_its_turn() {
        let dir = tempfile::tempdir().expect("temp dir");
        let thread = ThreadStore::load(dir.path(), kairos_core::testing::clock());
        thread.append(Speaker::Owner, None, said("보내줘"));
        thread.append(Speaker::Desk, None, card(1));
        assert_eq!(thread.last_card(), None, "the desk is still talking");
        thread.append(
            Speaker::Desk,
            None,
            TaskEvent::Text { text: "허락해 주시면 보낼게요.".into() },
        );
        thread.append(Speaker::Desk, None, ended());
        assert_eq!(thread.last_card(), Some(1));
        thread.append(Speaker::Owner, None, said("내일 회의 몇 시지?"));
        thread.append(
            Speaker::Desk,
            None,
            TaskEvent::Text { text: "10시예요. 자료도 보낼까요?".into() },
        );
        thread.append(Speaker::Desk, None, ended());
        assert_eq!(thread.last_card(), None, "a later prose question");
        thread.append(Speaker::Job, Some("j"), card(2));
        thread.append(
            Speaker::Job,
            Some("j"),
            TaskEvent::Job { job: "j".into(), title: "t".into(), state: "waiting".into() },
        );
        assert_eq!(thread.last_card(), Some(2), "a state line is not an item");
    }
}
