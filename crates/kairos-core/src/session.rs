//! A desk session's log: `sessions/<n>.jsonl` in the data directory, one JSON line per event,
//! only ever appended to.
//!
//! The thread is not the context. A session is one bounded conversation with the API: its
//! opener, the messages since, what each request used, the wakes already in it, and at the
//! end the handoff note the next session opens from. Earlier messages change only when an old
//! image or document is replaced to keep requests within their limits; that is written as a
//! `replace` line, so the file is never rewritten.

use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use kairos_llm::{Message, Usage};
use serde::{Deserialize, Serialize};

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Line {
    /// The first line: which session, since when, on which model, and the first thread entry
    /// its opener quotes (entries from there on are in the session; recall looks before it).
    Header {
        n: u64,
        started_at: String,
        model: String,
        #[serde(default)]
        thread_from: u64,
    },
    /// A message added to the conversation.
    Message { message: Message },
    /// An earlier message changed.
    Replace { index: usize, message: Message },
    /// One request to the model and what it used.
    Request {
        at: String,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cache_read_input_tokens: u64,
        #[serde(default)]
        cache_creation_input_tokens: u64,
        #[serde(default)]
        system_sha256: String,
    },
    /// A wake whose event is in the conversation, so a restart does not add it twice.
    Wake { id: u64 },
    /// The note the session closed with. Nothing follows it.
    Handoff { at: String, note: String },
}

/// One request as the log recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub at: String,
    pub usage: Usage,
    pub system_sha256: String,
}

impl Request {
    /// Every input token the request carried, cached or not.
    pub fn input_total(&self) -> u64 {
        self.usage.input_tokens
            + self.usage.cache_read_input_tokens
            + self.usage.cache_creation_input_tokens
    }
}

/// A session read back from its log.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Session {
    pub n: u64,
    pub started_at: String,
    pub model: String,
    /// The first thread entry the session holds (0 in sessions of earlier versions).
    pub thread_from: u64,
    pub messages: Vec<Message>,
    pub requests: Vec<Request>,
    pub wakes: Vec<u64>,
    /// Set once the session has closed.
    pub handoff: Option<String>,
}

impl Session {
    /// Reads `path`. A line that does not parse (a crash in the middle of a write) is skipped.
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        let mut session = Self::default();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let Ok(line) = serde_json::from_str::<Line>(line) else {
                tracing::warn!(path = %path.display(), "skipping a damaged session line");
                continue;
            };
            match line {
                Line::Header { n, started_at, model, thread_from } => {
                    session.n = n;
                    session.started_at = started_at;
                    session.model = model;
                    session.thread_from = thread_from;
                }
                Line::Message { message } => session.messages.push(message),
                Line::Replace { index, message } => {
                    if let Some(slot) = session.messages.get_mut(index) {
                        *slot = message;
                    }
                }
                Line::Request {
                    at,
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                    system_sha256,
                } => session.requests.push(Request {
                    at,
                    usage: Usage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens,
                    },
                    system_sha256,
                }),
                Line::Wake { id } => session.wakes.push(id),
                Line::Handoff { note, .. } => session.handoff = Some(note),
            }
        }
        Ok(session)
    }

    pub fn last_request(&self) -> Option<&Request> {
        self.requests.last()
    }
}

/// Appends `lines` to the log at `path`, creating it, and syncs them to disk.
pub fn append(path: &Path, lines: &[Line]) -> io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = String::new();
    for line in lines {
        text.push_str(&serde_json::to_string(line).map_err(io::Error::other)?);
        text.push('\n');
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_data()
}

/// Writes what changed between `saved` (what the log holds) and `now`: replaced messages and
/// new ones. `saved` becomes `now`.
pub fn record(path: &Path, saved: &mut Vec<Message>, now: &[Message]) -> io::Result<()> {
    let mut lines = Vec::new();
    for (index, message) in now.iter().enumerate() {
        match saved.get(index) {
            Some(before) if before == message => {}
            Some(_) => lines.push(Line::Replace { index, message: message.clone() }),
            None => lines.push(Line::Message { message: message.clone() }),
        }
    }
    append(path, &lines)?;
    *saved = now.to_vec();
    Ok(())
}

/// The request line for `usage`, made at `at` (RFC 3339, the run's clock).
pub fn request_line(usage: &Usage, system_sha256: &str, at: &str) -> Line {
    Line::Request {
        at: at.to_owned(),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
        system_sha256: system_sha256.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use kairos_llm::Block;

    use super::*;

    #[test]
    fn a_log_reads_back_its_messages_replacements_requests_and_handoff() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("sessions").join("1.jsonl");
        let header = Line::Header {
            n: 1,
            started_at: "t".to_owned(),
            model: "m".to_owned(),
            thread_from: 4,
        };
        append(&path, &[header]).expect("header");
        let mut saved = Vec::new();
        let first = vec![Message::user_text("opener"), Message::assistant(vec![Block::text("a")])];
        record(&path, &mut saved, &first).expect("first");
        let mut changed = first.clone();
        changed[0] = Message::user_text("opener, image replaced");
        changed.push(Message::user_text("next"));
        record(&path, &mut saved, &changed).expect("changed");
        // Nothing new: nothing written.
        let before = fs::read_to_string(&path).expect("read");
        record(&path, &mut saved, &changed).expect("same");
        assert_eq!(fs::read_to_string(&path).expect("read"), before);
        let usage = Usage { input_tokens: 10, cache_read_input_tokens: 90, ..Usage::default() };
        append(
            &path,
            &[request_line(&usage, "abc", "2026-11-25T14:32:10+09:00"), Line::Wake { id: 7 }],
        )
        .expect("request");
        append(&path, &[Line::Handoff { at: "t".to_owned(), note: "note".to_owned() }])
            .expect("handoff");
        // A torn last line is skipped.
        let mut file = fs::OpenOptions::new().append(true).open(&path).expect("open");
        file.write_all(b"{\"kind\":\"mess").expect("torn");

        let session = Session::load(&path).expect("loads");
        assert_eq!((session.n, session.thread_from), (1, 4));
        assert_eq!(session.requests[0].at, "2026-11-25T14:32:10+09:00");
        assert_eq!(session.messages, changed);
        assert_eq!(session.last_request().map(Request::input_total), Some(100));
        assert_eq!(session.requests[0].system_sha256, "abc");
        assert_eq!(session.wakes, [7]);
        assert_eq!(session.handoff.as_deref(), Some("note"));
    }
}
