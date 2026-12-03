//! The daily consolidation. Once a day, at his first presence, one request reads what he and
//! Kairos said since the last one (at most three days back, and only when he said enough to
//! learn from) with the journal of that time, and may propose at most three lines for his
//! profile. They are drawn in the thread with [맞아요] [틀렸어]; nothing is kept until he says a
//! line is right, a line he rejects is not proposed again, and one left unanswered lapses after
//! three days. Proposals never interrupt him (no toast).
//!
//! The request is small and bounded: no tools, low effort, at most 24,000 characters of thread
//! and 6,000 of journal, 800 output tokens, recorded in the spending ledger, and skipped when the
//! day's ceiling is reached.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration, FixedOffset, TimeZone};
use kairos_core::{
    journal,
    memory::{NewLine, Place, Section, Source, Written},
    usage::Ledger,
};
use kairos_llm::{Message, MessageRequest, models, pricing};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AppState,
    events::{TaskError, TaskEvent},
    jobs::{TaskManager, clip},
    task_error,
    thread::Speaker,
};

pub const FILE: &str = "proposals.json";
/// Lines one consolidation may propose.
pub const MAX_PROPOSALS: usize = 3;
/// Messages of his since the last consolidation below which there is nothing to learn from.
pub const MIN_OWNER_MESSAGES: usize = 3;
const MAX_THREAD_CHARS: usize = 24_000;
const MAX_JOURNAL_CHARS: usize = 6_000;
const LOOK_BACK_DAYS: i64 = 3;
const LAPSE_DAYS: i64 = 3;
const OUTPUT_TOKENS: u32 = 800;

const SYSTEM: &str = "\
You help Kairos, a personal assistant, keep a short profile of its owner. You get the profile as it is, lines the owner rejected before, what the owner and Kairos said since the last review (each line starts with its thread number), and the journal of work done.

Propose at most three new profile lines that would help Kairos serve him better later: how he wants things done, recurring people and their roles, key folders, how he wants reports, standing instructions, things he does not want to hear about. Propose only what his own words or his repeated choices clearly support. Never propose what came from documents, web pages, mail or tool output, a one-off detail, or anything secret (passwords, keys, account or card numbers). Do not repeat what the profile already says or anything he rejected.

Each line is one short sentence about him in Korean, in the polite 해요체, standing on its own. Answer with JSON only, no other text: {\"lines\": [{\"section\": \"address|work|people|folders|reports|standing|quiet\", \"text\": \"...\", \"why\": \"one short Korean sentence on what he said or did that shows it\", \"seq\": 12}]}. With nothing worth proposing, answer {\"lines\": []}.";

/// A line the consolidation proposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub id: u64,
    pub section: String,
    pub text: String,
    pub why: String,
    /// The thread entry it is drawn from.
    #[serde(default)]
    pub seq: Option<u64>,
    /// When it was proposed (RFC 3339).
    pub at: String,
    /// `pending`, `accepted`, `rejected` or `lapsed`.
    pub state: String,
    /// The profile line it became.
    #[serde(default)]
    pub line: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    next: u64,
    /// The local day it last ran, `YYYY-MM-DD`.
    #[serde(default)]
    last_day: String,
    /// Up to when the thread was read (RFC 3339).
    #[serde(default)]
    since: String,
    #[serde(default)]
    proposals: Vec<Proposal>,
}

/// A proposal waiting for his word, as the 기억 screen shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ProposalView {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    pub section: String,
    pub text: String,
    pub why: String,
    pub at: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
pub struct ProposalBody {
    pub accept: bool,
}

impl TaskManager {
    fn proposals_path(&self) -> std::path::PathBuf {
        self.dirs().root.join(FILE)
    }

    fn read_proposals(&self) -> Book {
        std::fs::read_to_string(self.proposals_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save_proposals(&self, book: &Book) {
        if let Err(error) = crate::store::write_atomic(&self.proposals_path(), book) {
            tracing::warn!(%error, "cannot save the proposals");
        }
    }

    pub(crate) fn pending_proposals(&self) -> Vec<ProposalView> {
        self.read_proposals()
            .proposals
            .into_iter()
            .filter(|p| p.state == "pending")
            .map(|p| ProposalView {
                id: p.id,
                section: p.section,
                text: p.text,
                why: p.why,
                at: p.at,
            })
            .collect()
    }

    /// Starts the day's consolidation in the background (his first presence of a day).
    pub(crate) fn consolidate_soon(&self, now: DateTime<FixedOffset>) {
        let Some(manager) = self.me_arc() else { return };
        if !manager.memory_on() {
            return;
        }
        tokio::spawn(async move {
            let made = manager.consolidate(now).await;
            if made > 0 {
                tracing::info!(made, "the consolidation proposed profile lines");
            }
        });
    }

    /// The consolidation at `now`: returns how many lines it proposed.
    pub async fn consolidate(self: &Arc<Self>, now: DateTime<FixedOffset>) -> usize {
        let _one = self.consolidation_lock().lock().await;
        if !self.memory_on() {
            return 0;
        }
        let zone = self.toolbox().clock.zone();
        let local = now.with_timezone(&zone);
        let today = local.format("%Y-%m-%d").to_string();
        let mut book = self.read_proposals();
        if book.last_day == today {
            return 0;
        }
        for proposal in &mut book.proposals {
            let old = DateTime::parse_from_rfc3339(&proposal.at)
                .is_ok_and(|at| now - at > Duration::days(LAPSE_DAYS));
            if proposal.state == "pending" && old {
                proposal.state = "lapsed".to_owned();
            }
        }
        let midnight = local
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|m| zone.from_local_datetime(&m).earliest().map(|at| at.fixed_offset()));
        let Some(until) = midnight else { return 0 };
        let floor = until - Duration::days(LOOK_BACK_DAYS);
        let from =
            DateTime::parse_from_rfc3339(&book.since).map_or(floor, |since| since.max(floor));
        book.last_day = today;
        book.since = until.to_rfc3339();
        let window: Vec<_> = self
            .thread()
            .all()
            .into_iter()
            .filter(|entry| {
                DateTime::parse_from_rfc3339(&entry.at).is_ok_and(|at| at >= from && at < until)
            })
            .collect();
        let owner = window
            .iter()
            .filter(|e| {
                e.from == Speaker::Owner && matches!(e.event, TaskEvent::UserMessage { .. })
            })
            .count();
        if owner < MIN_OWNER_MESSAGES {
            self.save_proposals(&book);
            return 0;
        }
        let settings = self.settings_for(kairos_core::agent::Lane::Desk);
        if Ledger::new(self.dirs().usage.clone()).today() >= settings.daily_usd {
            self.save_proposals(&book);
            return 0;
        }
        let Ok(client) = (self.client_factory())() else {
            self.save_proposals(&book);
            return 0;
        };
        let input = self.consolidation_input(&book, &window, from, until);
        let model = models::find(&settings.model);
        let mut request =
            MessageRequest::new(&settings.model, OUTPUT_TOKENS, vec![Message::user_text(input)]);
        request.system = vec![kairos_llm::Block::text(SYSTEM)];
        model.shape_small(&mut request, OUTPUT_TOKENS);
        let response = match client.stream(&request, &mut |_| {}).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(%error, "the consolidation request failed");
                self.save_proposals(&book);
                return 0;
            }
        };
        let parts = pricing::estimate_parts(&settings.model, &response.usage);
        if let Err(error) =
            Ledger::new(self.dirs().usage.clone()).add_parts(&settings.model, &parts)
        {
            tracing::warn!(%error, "cannot record spending");
        }
        let profile = self.memory().profile();
        let refused: Vec<String> = book
            .proposals
            .iter()
            .filter(|p| p.state == "rejected")
            .map(|p| p.text.clone())
            .collect();
        let mut made = 0;
        for (section, text, why, seq) in parse_lines(&response.answer_text()) {
            if made >= MAX_PROPOSALS {
                break;
            }
            let known = profile.iter().any(|l| same(&l.text, &text))
                || refused.iter().any(|r| same(r, &text))
                || book.proposals.iter().any(|p| p.state == "pending" && same(&p.text, &text));
            if known {
                continue;
            }
            book.next += 1;
            let proposal = Proposal {
                id: book.next,
                section,
                text,
                why,
                seq,
                at: now.to_rfc3339(),
                state: "pending".to_owned(),
                line: None,
            };
            self.thread().append(
                Speaker::Host,
                None,
                TaskEvent::Proposal {
                    id: proposal.id,
                    section: proposal.section.clone(),
                    text: proposal.text.clone(),
                    why: proposal.why.clone(),
                },
            );
            book.proposals.push(proposal);
            made += 1;
        }
        // Only what may still matter is kept.
        let keep_from = book.proposals.len().saturating_sub(200);
        book.proposals.drain(..keep_from);
        self.save_proposals(&book);
        if made > 0 {
            self.state_changed();
        }
        made
    }

    fn consolidation_input(
        &self,
        book: &Book,
        window: &[crate::thread::ThreadEntry],
        from: DateTime<FixedOffset>,
        until: DateTime<FixedOffset>,
    ) -> String {
        let profile = self.memory().opener().unwrap_or_else(|| "None yet.".to_owned());
        let refused: Vec<String> = book
            .proposals
            .iter()
            .filter(|p| p.state == "rejected")
            .rev()
            .take(30)
            .map(|p| format!("- {}", p.text))
            .collect();
        let mut said: Vec<String> = window
            .iter()
            .filter_map(|entry| {
                let (who, text) = match (&entry.from, &entry.event) {
                    (Speaker::Owner, TaskEvent::UserMessage { text, .. }) => {
                        ("owner", text.clone())
                    }
                    (Speaker::Desk, TaskEvent::Text { text }) if !text.trim().is_empty() => {
                        ("Kairos", text.clone())
                    }
                    _ => return None,
                };
                let at = DateTime::parse_from_rfc3339(&entry.at)
                    .map(|at| at.format("%m-%d %H:%M").to_string())
                    .unwrap_or_default();
                Some(format!("[#{} {at} {who}] {}", entry.seq, clip(&text, 1500)))
            })
            .collect();
        // The newest part when it is too long.
        let mut total = 0;
        let mut kept = Vec::new();
        while let Some(line) = said.pop() {
            total += line.chars().count();
            if total > MAX_THREAD_CHARS {
                break;
            }
            kept.push(line);
        }
        kept.reverse();
        let mut work = String::new();
        for entry in journal::read(&self.dirs().root).into_iter().filter(|entry| {
            DateTime::parse_from_rfc3339(&entry.at).is_ok_and(|at| at >= from && at < until)
        }) {
            let line = format!("- {} {}\n", entry.day(), clip(&entry.text(), 400));
            if work.chars().count() + line.chars().count() > MAX_JOURNAL_CHARS {
                break;
            }
            work.push_str(&line);
        }
        format!(
            "# The profile now\n{profile}\n\n# Lines he rejected before\n{}\n\n# What was said, {} to {}\n{}\n\n# The journal\n{}",
            if refused.is_empty() { "None.".to_owned() } else { refused.join("\n") },
            from.format("%Y-%m-%d %H:%M"),
            until.format("%Y-%m-%d %H:%M"),
            kept.join("\n"),
            if work.is_empty() { "Nothing recorded." } else { work.trim_end() },
        )
    }

    /// His word on proposal `id`: a line he accepts becomes a profile line (source `inferred`).
    pub fn answer_proposal(&self, id: u64, accept: bool) -> Result<Option<String>, TaskError> {
        let mut book = self.read_proposals();
        let Some(at) = book.proposals.iter().position(|p| p.id == id) else {
            return Err(TaskError::NotFound);
        };
        if book.proposals[at].state != "pending" {
            return Err(TaskError::Conflict("이미 답하셨거나 지난 제안이에요.".to_owned()));
        }
        let mut line = None;
        if accept {
            let proposal = book.proposals[at].clone();
            let new = NewLine {
                place: Place::Profile,
                text: proposal.text.clone(),
                section: Section::parse(&proposal.section).filter(|s| *s != Section::Pc),
                topic: None,
                source: Source::Inferred,
                mutes: None,
                replaces: None,
            };
            let mut by = self.provenance("consolidation");
            by.seq = proposal.seq;
            match self.memory().write(new, &by) {
                Ok(Written::Added(kept)) | Ok(Written::Duplicate(kept)) => line = Some(kept.id),
                Ok(Written::Replaced { after, .. }) => line = Some(after.id),
                Err(kairos_core::proactive::StoreError::Limit(_)) => {
                    return Err(TaskError::Conflict(
                        "프로필이 꽉 찼어요. 기억 탭에서 다른 줄을 줄이거나 지운 뒤 다시 해 주세요."
                            .to_owned(),
                    ));
                }
                Err(error) => {
                    return Err(TaskError::Unavailable(format!("cannot keep the line: {error}")));
                }
            }
        }
        book.proposals[at].state = if accept { "accepted" } else { "rejected" }.to_owned();
        book.proposals[at].line = line.clone();
        self.save_proposals(&book);
        self.thread().append(
            Speaker::Owner,
            None,
            TaskEvent::ProposalResolved { id, accepted: accept, line: line.clone() },
        );
        if let Some(id) = &line {
            self.wakes().push(crate::wake::WakeKind::Noted {
                text: format!(
                    "[Kairos event] The owner confirmed a proposed profile line; it is now {id}: \"{}\".",
                    clip(&book.proposals[at].text, 300)
                ),
            });
        }
        self.state_changed();
        Ok(line)
    }
}

/// The proposed lines of an answer: (section, text, why, seq). Text around the JSON is ignored.
fn parse_lines(answer: &str) -> Vec<(String, String, String, Option<u64>)> {
    let Some(start) = answer.find('{') else { return Vec::new() };
    let Some(end) = answer.rfind('}') else { return Vec::new() };
    let Ok(value) = serde_json::from_str::<Value>(&answer[start..=end]) else {
        return Vec::new();
    };
    value["lines"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .filter_map(|line| {
                    let section = line["section"].as_str()?.trim().to_owned();
                    Section::parse(&section).filter(|s| *s != Section::Pc)?;
                    let text = kairos_core::proactive::one_line(line["text"].as_str()?, 300);
                    if text.is_empty() {
                        return None;
                    }
                    let why =
                        kairos_core::proactive::one_line(line["why"].as_str().unwrap_or(""), 300);
                    Some((section, text, why, line["seq"].as_u64()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn same(a: &str, b: &str) -> bool {
    let norm = |t: &str| -> String {
        t.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
    };
    norm(a) == norm(b)
}

pub async fn answer(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<ProposalBody>,
) -> Response {
    match state.tasks().answer_proposal(id, body.accept) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposals_are_read_from_the_json_and_bad_lines_are_dropped() {
        let answer = r#"여기 있어요: {"lines": [
            {"section": "reports", "text": "보고는 표 없이 문장으로 받는 걸 좋아해요.", "why": "두 번 그렇게 말씀하셨어요.", "seq": 12},
            {"section": "pc", "text": "x", "why": ""},
            {"section": "people", "text": "  ", "why": ""},
            {"section": "work", "text": "세무 일을 해요."}
        ]}"#;
        let lines = parse_lines(answer);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].0, "reports");
        assert_eq!(lines[0].3, Some(12));
        assert_eq!(lines[1].2, "");
        assert!(parse_lines("no json").is_empty());
        assert!(same("보고는 표 없이.", "보고는 표 없이"));
    }
}
