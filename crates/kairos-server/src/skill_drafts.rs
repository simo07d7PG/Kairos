//! Skills drafted after long jobs, as the design's section 5 has it: after a job of more than 15
//! tool turns the harness asks the model once, on the job's own conversation, for a text-only
//! skill; the draft is drawn in the thread with [저장] [안 해요], and nothing is kept until he
//! presses [저장]. What he keeps goes through the skill store with its history (`origin: owner`);
//! no model-written script is ever stored.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use kairos_core::{
    agent::{self, Lane, Transcript},
    prompt,
};
use kairos_llm::Role;
use kairos_tools::{memory::History, skills};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppState,
    events::{Status, TaskError, TaskEvent},
    jobs::{TaskManager, clip},
    task_error,
    thread::Speaker,
};

pub const FILE: &str = "skill-drafts.json";
/// A job of more than this many tool turns is asked once for a skill.
pub const SKILL_TURNS: usize = 15;

/// One drafted skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub id: u64,
    /// The job it came from.
    pub job: String,
    pub name: String,
    pub description: String,
    pub content: String,
    /// When it was drafted (RFC 3339).
    pub at: String,
    /// `pending`, `saved` or `dismissed`.
    pub state: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    next: u64,
    /// Jobs already asked, drafted or not, so none is asked twice.
    #[serde(default)]
    asked: Vec<String>,
    #[serde(default)]
    drafts: Vec<Draft>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
pub struct DraftBody {
    pub save: bool,
}

/// The tool turns of a job's conversation: the model's messages that called a tool.
pub fn tool_turns(transcript: &Transcript) -> usize {
    transcript
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .filter(|m| m.content.iter().any(|block| block.as_tool_use().is_some()))
        .count()
}

/// The draft in an answer: name, description and content, checked against the store's rules.
/// `None` for "nothing worth keeping" or anything that does not fit.
pub fn parse_draft(answer: &str) -> Option<(String, String, String)> {
    let start = answer.find('{')?;
    let end = answer.rfind('}')?;
    let value: Value = serde_json::from_str(&answer[start..=end]).ok()?;
    let field = |key: &str| value.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("");
    let (name, description, content) = (field("name"), field("description"), field("content"));
    if name.is_empty() || content.is_empty() || skills::check_name(name).is_err() {
        return None;
    }
    let description = kairos_core::proactive::one_line(description, skills::MAX_DESCRIPTION_CHARS);
    if description.is_empty() || content.len() > skills::MAX_BODY_BYTES {
        return None;
    }
    Some((name.to_owned(), description, content.to_owned()))
}

impl TaskManager {
    fn drafts_path(&self) -> std::path::PathBuf {
        self.dirs().root.join(FILE)
    }

    fn read_drafts(&self) -> Book {
        std::fs::read_to_string(self.drafts_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save_drafts(&self, book: &Book) {
        if let Err(error) = crate::store::write_atomic(&self.drafts_path(), book) {
            tracing::warn!(%error, "cannot save the skill drafts");
        }
    }

    /// Drafts waiting for his word.
    pub fn pending_drafts(&self) -> Vec<Draft> {
        self.read_drafts().drafts.into_iter().filter(|d| d.state == "pending").collect()
    }

    /// A job ended with `status`: a long one that went well is asked once for a skill, in the
    /// background.
    pub(crate) fn draft_skill_soon(&self, job: &str, status: Status) {
        if self.toolbox().skills.is_none() || !matches!(status, Status::Completed | Status::Partial)
        {
            return;
        }
        let Some(manager) = self.me_arc() else { return };
        let job = job.to_owned();
        tokio::spawn(async move {
            if let Err(why) = manager.draft_skill(&job).await {
                tracing::info!(%job, %why, "no skill draft");
            }
        });
    }

    /// Asks the model once for a skill from job `job` and draws the draft. Returns why not.
    pub async fn draft_skill(self: &Arc<Self>, job: &str) -> Result<u64, String> {
        let dir = self.dirs().workspaces.join(job);
        let transcript = Transcript::load(&dir)?;
        let turns = tool_turns(&transcript);
        if turns <= SKILL_TURNS {
            return Err(format!("{turns} tool turns"));
        }
        {
            let mut book = self.read_drafts();
            if book.asked.iter().any(|asked| asked == job) {
                return Err("asked before".to_owned());
            }
            book.asked.push(job.to_owned());
            self.save_drafts(&book);
        }
        let settings = self.settings_for(Lane::Job);
        let spent = kairos_core::usage::Ledger::new(self.dirs().usage.clone()).today();
        if spent >= settings.daily_usd {
            return Err("the day's ceiling is reached".to_owned());
        }
        let client = (self.client_factory())()?;
        let request = prompt::SKILL_REQUEST.replace("{turns}", &turns.to_string());
        let (answer, _) = agent::ask_once(
            &client,
            &settings,
            &self.toolbox(),
            self.dirs(),
            transcript.messages,
            &request,
            None,
            Lane::Job,
        )
        .await
        .map_err(|error| error.to_string())?;
        let Some((name, description, content)) = parse_draft(&answer) else {
            return Err("nothing worth keeping".to_owned());
        };
        let mut book = self.read_drafts();
        book.next += 1;
        let draft = Draft {
            id: book.next,
            job: job.to_owned(),
            name,
            description,
            content,
            at: self.toolbox().clock.now().to_rfc3339(),
            state: "pending".to_owned(),
        };
        book.drafts.push(draft.clone());
        self.save_drafts(&book);
        let replaces = skills::Skills::new(self.dirs().skills.clone()).read(&draft.name).is_ok();
        self.thread().append(
            Speaker::Host,
            Some(job),
            TaskEvent::SkillDraft {
                id: draft.id,
                name: draft.name.clone(),
                description: draft.description.clone(),
                content: draft.content.clone(),
                turns,
                replaces,
            },
        );
        self.state_changed();
        Ok(draft.id)
    }

    /// His word on draft `id`: [저장] keeps it in the skill store with its history.
    pub fn answer_draft(&self, id: u64, save: bool) -> Result<(), TaskError> {
        let mut book = self.read_drafts();
        let Some(at) = book.drafts.iter().position(|d| d.id == id) else {
            return Err(TaskError::NotFound);
        };
        if book.drafts[at].state != "pending" {
            return Err(TaskError::Conflict("이미 답하신 초안이에요.".to_owned()));
        }
        let draft = book.drafts[at].clone();
        if save {
            if self.toolbox().skills.is_none() {
                return Err(TaskError::Conflict(
                    "배운 방법이 꺼져 있어서 저장할 수 없어요.".to_owned(),
                ));
            }
            let root = self.dirs().skills.clone();
            let mut store = skills::Skills::new(root.clone());
            if let Some(dir) = skills::history_dir(&root) {
                store = store.with_history(History {
                    dir,
                    time: self.toolbox().clock.now().to_rfc3339(),
                    task: Some(draft.job.clone()),
                    origin: Some("owner".to_owned()),
                });
            }
            let input = json!({
                "command": "save",
                "name": draft.name,
                "description": draft.description,
                "content": draft.content,
            });
            store.execute(&input).map_err(|why| {
                TaskError::BadRequest(format!("배운 방법을 저장하지 못했어요: {why}"))
            })?;
        }
        book.drafts[at].state = if save { "saved" } else { "dismissed" }.to_owned();
        self.save_drafts(&book);
        self.thread().append(
            Speaker::Owner,
            None,
            TaskEvent::SkillDraftResolved { id, saved: save, name: draft.name.clone() },
        );
        if save {
            self.wakes().push(crate::wake::WakeKind::Noted {
                text: format!(
                    "[Kairos event] The owner kept the skill `{}`: {}",
                    draft.name,
                    clip(&draft.description, 200)
                ),
            });
        }
        self.state_changed();
        Ok(())
    }
}

pub async fn answer(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<DraftBody>,
) -> Response {
    match state.tasks().answer_draft(id, body.save) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_is_read_from_the_json_and_checked() {
        let answer = r#"초안이에요: {"name": "monthly-report", "description": "월말 보고서를 만들 때", "content": "1. 엑셀을 연다\n2. 합계를 맞춘다"}"#;
        let (name, description, content) = parse_draft(answer).expect("draft");
        assert_eq!(
            (name.as_str(), description.as_str()),
            ("monthly-report", "월말 보고서를 만들 때")
        );
        assert!(content.starts_with("1. "));
        assert!(parse_draft("{}").is_none(), "nothing worth keeping");
        assert!(
            parse_draft(r#"{"name": "Bad Name", "description": "x", "content": "y"}"#).is_none()
        );
        assert!(parse_draft(r#"{"name": "ok", "description": "", "content": "y"}"#).is_none());
        assert!(parse_draft("no json").is_none());
    }
}
