//! The owner's side of a run, as the server plays it: the desk's host and a job's host.
//!
//! Neither waits for him. An approval or a question becomes a card on disk (`pending`), the
//! call returns at once, and the card is drawn into the thread as it is. His answer resumes
//! the work later, from the records.

use std::sync::{Arc, Mutex, PoisonError};

use kairos_core::{
    agent::{
        AgentEvent, ApprovalRequest, Asked, Decision, Host, PlanStep as AgentPlanStep, RuleScope,
        UserMessage,
    },
    notify::Kind as NoticeKind,
    rules::RuleSpec,
};
use kairos_llm::Block;

use crate::{
    activity::Activity,
    attachments::{self, AttachmentInfo},
    events::{PlanStep, Status, TaskEvent},
    jobs::TaskManager,
    pending::{self, Ask},
    rules_api::{Remember, RuleOfferView, RuleScopeView},
    store::TaskEntry,
    thread::Speaker,
};

/// The screens' event for an agent event. Screenshots are handled by the caller.
pub(crate) fn task_event(event: AgentEvent<'_>) -> Option<TaskEvent> {
    Some(match event {
        AgentEvent::TurnStarted { turn } => TaskEvent::TurnStarted { turn },
        AgentEvent::BlockStarted { kind } => TaskEvent::BlockStarted { kind: kind.to_owned() },
        AgentEvent::Text(text) => TaskEvent::Text { text: text.to_owned() },
        AgentEvent::Thinking(text) => TaskEvent::Thinking { text: text.to_owned() },
        AgentEvent::Retrying { attempt } => TaskEvent::Retrying { attempt },
        AgentEvent::ToolStarted { name, summary } => {
            TaskEvent::ToolStarted { name: name.to_owned(), summary: summary.to_owned() }
        }
        AgentEvent::ToolFinished { ok, output } => {
            TaskEvent::ToolFinished { ok, output: output.to_owned() }
        }
        AgentEvent::TurnFinished { cost_usd, .. } => TaskEvent::TurnFinished { cost_usd },
        AgentEvent::ServerTool { name } => TaskEvent::ServerTool { name: name.to_owned() },
        AgentEvent::Waiting { reason } => TaskEvent::Waiting { reason: reason.to_owned() },
        AgentEvent::Screenshot { .. } => return None,
        AgentEvent::Plan { steps } => TaskEvent::Plan { steps: plan_of(steps) },
        AgentEvent::Notice { title, body } => {
            TaskEvent::Notice { title: title.to_owned(), body: body.to_owned() }
        }
        AgentEvent::Tamper { id, kind, files, can_restore } => {
            TaskEvent::Tamper { id, kind: kind.to_owned(), files: files.to_vec(), can_restore }
        }
        AgentEvent::AutoApproved { action, rule, scope } => TaskEvent::AutoApproved {
            action: action.to_owned(),
            rule: rule.into(),
            scope: match scope {
                RuleScope::Task => RuleScopeView::Task,
                RuleScope::Saved => RuleScopeView::Saved,
            },
        },
    })
}

fn plan_of(steps: &[AgentPlanStep]) -> Vec<PlanStep> {
    steps.iter().map(PlanStep::from).collect()
}

/// A status in a few English words, for openers and the now-block.
pub(crate) fn status_word(status: Status) -> &'static str {
    match status {
        Status::Queued => "waiting in line",
        Status::Running => "running",
        Status::WaitingApproval => "waiting for the owner's approval",
        Status::WaitingAnswer => "waiting for the owner's answer",
        Status::Completed => "done",
        Status::Partial => "partly done",
        Status::Blocked => "blocked",
        Status::NeedsConfirmation => "needs the owner's check",
        Status::Refused => "refused",
        Status::BudgetExceeded => "stopped at the day's spending ceiling",
        Status::TurnLimit => "stopped at the turn limit",
        Status::Failed => "failed",
        Status::Stopped => "stopped by the owner",
        Status::Interrupted => "interrupted",
    }
}

/// Tells the activity tracker about an event the owner may want to hear about.
pub(crate) fn announce_event(activity: &Activity, id: &str, title: &str, event: &TaskEvent) {
    match event {
        TaskEvent::ApprovalRequested { action, reasons, .. } => {
            let text = if reasons.iter().any(|r| r == "checkpoint") {
                action.clone()
            } else {
                format!("허락해 주실 게 있어요: {action}")
            };
            activity.emit(id, title, NoticeKind::Approval, &text);
        }
        TaskEvent::QuestionAsked { question, .. } => {
            activity.emit(id, title, NoticeKind::Question, question);
        }
        TaskEvent::Tamper { kind, .. } => {
            let text = format!(
                "명령이 Kairos의 보호된 파일({})을 바꿨어요. 확인하기 전까지 그 파일은 믿지 않아요.",
                crate::security_api::kind_label(kind)
            );
            activity.emit(id, title, NoticeKind::Security, &text);
        }
        TaskEvent::Notice { title: note, body } => {
            let text = if body.is_empty() { note.clone() } else { format!("{note}: {body}") };
            activity.emit(id, title, NoticeKind::Notice, &text);
        }
        TaskEvent::Finished { status, message, answer, report, .. } => {
            let did = report
                .as_ref()
                .map(|report| report.did.clone())
                .or_else(|| answer.clone())
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| message.clone());
            match status {
                Status::Completed => activity.emit(id, title, NoticeKind::Finished, &did),
                Status::Partial => {
                    activity.emit(id, title, NoticeKind::Finished, &format!("일부만 했어요. {did}"))
                }
                Status::NeedsConfirmation => {
                    activity.emit(id, title, NoticeKind::Question, message)
                }
                Status::Failed
                | Status::Blocked
                | Status::Refused
                | Status::BudgetExceeded
                | Status::TurnLimit => activity.emit(id, title, NoticeKind::Failed, message),
                _ => {}
            }
        }
        _ => {}
    }
}

/// Whether a job event is drawn into the thread as it is.
fn drawn(event: &TaskEvent) -> bool {
    matches!(
        event,
        TaskEvent::ApprovalRequested { .. }
            | TaskEvent::QuestionAsked { .. }
            | TaskEvent::Tamper { .. }
            | TaskEvent::Notice { .. }
    )
}

/// A job's host.
pub(crate) struct JobHost {
    pub manager: Arc<TaskManager>,
    pub entry: Arc<TaskEntry>,
}

impl JobHost {
    fn job_id(&self) -> String {
        self.entry.id()
    }

    /// Records an event in the job's log, draws it into the thread when it is meant for the
    /// owner, and tells the activity tracker.
    fn record(&self, event: TaskEvent) {
        let (id, title) = {
            let state = self.entry.lock();
            (state.summary.id.clone(), state.summary.title.clone())
        };
        if drawn(&event) {
            self.manager.thread().append(Speaker::Job, Some(&id), event.clone());
            announce_event(self.manager.activity(), &id, &title, &event);
        }
        let changes_state = matches!(
            event,
            TaskEvent::ToolStarted { .. } | TaskEvent::Plan { .. } | TaskEvent::Screenshot { .. }
        );
        self.entry.push(event);
        if changes_state {
            self.manager.state_changed();
        }
    }

    fn park(&self, ask: Ask) -> u64 {
        let owner = self.job_id();
        let card = self.manager.pending().park(&owner, ask.clone());
        let event = match ask {
            Ask::Approval { action, reasons, offer } => TaskEvent::ApprovalRequested {
                id: card.id,
                action,
                reasons,
                offer: offer.as_ref().map(RuleOfferView::from),
            },
            Ask::Question { question } => TaskEvent::QuestionAsked { id: card.id, question },
            Ask::Checkpoint { .. } => return card.id,
        };
        self.record(event);
        self.manager.state_changed();
        card.id
    }
}

impl Host for JobHost {
    fn event(&self, event: AgentEvent<'_>) {
        if let AgentEvent::Screenshot { file, dropped, .. } = event {
            self.record(TaskEvent::Screenshot { file: file.to_owned() });
            if dropped > 0 {
                self.record(TaskEvent::ScreensDropped { count: dropped });
            }
            return;
        }
        if let Some(event) = task_event(event) {
            self.record(event);
        }
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        // Approved earlier on a card: the resumed run made the same call again.
        if let Some(remember) =
            self.manager.pending().take_approved(&self.job_id(), &request.action)
        {
            return match (remember, &request.offer) {
                (Some(Remember::Task), Some(_)) => Decision::AllowForTask,
                (Some(Remember::Always), Some(_)) => Decision::AllowAlways,
                _ => Decision::Allow,
            };
        }
        Decision::Parked(self.park(Ask::Approval {
            action: request.action.clone(),
            reasons: request.reasons.clone(),
            offer: request.offer.clone(),
        }))
    }

    async fn ask(&self, question: &str) -> Asked {
        Asked::Parked(self.park(Ask::Question { question: question.to_owned() }))
    }

    fn task_rules(&self) -> Vec<RuleSpec> {
        self.entry.lock().job.session_rules.clone()
    }

    fn remember_for_task(&self, rule: &RuleSpec) {
        {
            let mut state = self.entry.lock();
            if !state.job.session_rules.contains(rule) {
                state.job.session_rules.push(rule.clone());
            }
        }
        self.entry.save();
    }

    fn take_user_messages(&self) -> Vec<UserMessage> {
        let taken = std::mem::take(&mut self.entry.lock().queued);
        if taken.is_empty() {
            return Vec::new();
        }
        self.entry.live(TaskEvent::Queue { messages: Vec::new() });
        taken
            .iter()
            .map(|message| {
                self.entry.push(TaskEvent::UserMessage {
                    text: message.text.clone(),
                    attachments: message.attachments.clone(),
                    steered: true,
                });
                let files =
                    attachments::describe(self.manager.thread().dir(), &message.attachments);
                let mut content = vec![Block::text(OWNER_THROUGH_DESK), Block::text(&message.text)];
                content.extend(attachments::claude_content(&files));
                UserMessage { content }
            })
            .collect()
    }

    fn screen_use(&self, active: bool) {
        self.manager.activity().screen_use(active);
    }
}

/// Said before the owner's words when the desk passes them to a job.
pub(crate) const OWNER_THROUGH_DESK: &str = "[Kairos] The owner wrote this to the desk while you \
worked; it is for this job, word for word:";

/// The desk's host for one wake.
pub(crate) struct DeskHost {
    pub manager: Arc<TaskManager>,
    /// The wake being handled.
    pub wake: u64,
    /// What the owner said last in this wake (with its attachments), for `tell_job`.
    pub latest: Mutex<Option<(String, Vec<AttachmentInfo>)>>,
}

impl DeskHost {
    fn record(&self, event: TaskEvent) {
        self.manager.thread().append(Speaker::Desk, None, event);
    }
}

impl Host for DeskHost {
    fn event(&self, event: AgentEvent<'_>) {
        if let Some(event) = task_event(event) {
            let step = matches!(event, TaskEvent::ToolStarted { .. });
            if let TaskEvent::ToolStarted { name, summary } = &event {
                self.manager.desk().set_step(Some((name.clone(), summary.clone())));
            }
            self.record(event);
            if step {
                self.manager.state_changed();
            }
        }
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        let pending = self.manager.pending();
        if pending.take_approved(pending::DESK, &request.action).is_some() {
            return Decision::Allow;
        }
        let card = pending.park(
            pending::DESK,
            Ask::Approval {
                action: request.action.clone(),
                reasons: request.reasons.clone(),
                offer: None,
            },
        );
        let event = TaskEvent::ApprovalRequested {
            id: card.id,
            action: request.action.clone(),
            reasons: request.reasons.clone(),
            offer: None,
        };
        announce_event(self.manager.activity(), "~thread", "Kairos", &event);
        self.record(event);
        self.manager.state_changed();
        Decision::Parked(card.id)
    }

    async fn ask(&self, _question: &str) -> Asked {
        // The loop refuses `ask_user` on the desk before it gets here.
        Asked::Unavailable
    }

    fn take_user_messages(&self) -> Vec<UserMessage> {
        self.manager
            .wakes()
            .take_owner_messages(self.wake)
            .into_iter()
            .filter_map(|wake| match wake.kind {
                crate::wake::WakeKind::Owner { text, attachments, .. } => {
                    *self.latest.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some((text.clone(), attachments.clone()));
                    let files = attachments::describe(self.manager.thread().dir(), &attachments);
                    let mut content = vec![Block::text(&text)];
                    content.extend(attachments::claude_content(&files));
                    Some(UserMessage { content })
                }
                _ => None,
            })
            .collect()
    }

    fn screen_use(&self, active: bool) {
        self.manager.activity().screen_use(active);
    }

    fn situation(&self) -> Vec<String> {
        self.manager.situation()
    }

    fn start_job(&self, goal: &str, done_when: &str) -> Result<String, String> {
        self.manager.open_job(goal, done_when).map_err(|error| crate::jobs::error_text(&error))
    }

    fn tell_job(&self) -> Result<String, String> {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some((text, attachments)) = latest else {
            return Err("There is no message of the owner in this wake to pass on.".to_owned());
        };
        self.manager.tell_job(&text, &attachments).map_err(|error| crate::jobs::error_text(&error))
    }
}
