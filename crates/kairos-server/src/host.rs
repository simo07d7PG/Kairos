//! The owner's side of a run, as the server plays it: the desk's host and a job's host.
//!
//! Neither waits for him. An act that needs his yes, or a question, becomes a decision record
//! on disk (`decisions`), the call returns at once, and the card is drawn into the thread from
//! the stored call. His answer resumes the work later, from the records.

use std::sync::{Arc, Mutex, PoisonError};

use kairos_core::{
    address::ChangedBy,
    agent::{
        AgentEvent, ApprovalRequest, Asked, Decision, Host, PlanStep as AgentPlanStep, RuleScope,
        UserMessage,
    },
    notify::Kind as NoticeKind,
    rules::RuleSpec,
};
use kairos_llm::Block;
use serde_json::Value;

use crate::{
    activity::Activity,
    attachments::{self, AttachmentInfo},
    decisions::{self, Ask, Record},
    events::{PlanStep, Status, TaskEvent},
    jobs::TaskManager,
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
        // Drawn by the host from the stored promise or line.
        AgentEvent::Promise { .. } | AgentEvent::Remembered { .. } | AgentEvent::Goal { .. } => {
            return None;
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
        Status::Paused => "paused by the owner",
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
        TaskEvent::ApprovalRequested { action, reasons, headline, .. } => {
            let text = if reasons.iter().any(|r| r == "checkpoint") {
                action.clone()
            } else {
                format!("허락 필요: {}", headline.as_deref().unwrap_or(action))
            };
            activity.emit(id, title, NoticeKind::Approval, &text);
        }
        TaskEvent::QuestionAsked { question, .. } => {
            activity.emit(id, title, NoticeKind::Question, question);
        }
        TaskEvent::Tamper { kind, .. } => {
            let text = format!(
                "명령이 Kairos의 보호된 파일({})을 바꿈. 확인 전까지 그 파일은 신뢰하지 않음.",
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
                    activity.emit(id, title, NoticeKind::Finished, &format!("일부만 완료. {did}"))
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

/// The decision record for an act a run asks about, with the files it depends on.
pub(crate) fn action_of(request: &ApprovalRequest, workdir: &std::path::Path) -> Ask {
    let preconditions = if request.stored {
        decisions::preconditions(workdir, &request.tool, &request.input)
    } else {
        Vec::new()
    };
    Ask::Action {
        tool: request.tool.clone(),
        input_sha256: decisions::call_sha256(&request.tool, &request.input),
        input: request.input.clone(),
        effect: request.effect,
        label: request.action.clone(),
        reasons: request.reasons.clone(),
        offer: request.offer.clone(),
        stored: request.stored,
        preconditions,
    }
}

/// The thread's card for a decision record, drawn from the stored call.
pub(crate) fn card_event(record: &Record) -> Option<TaskEvent> {
    Some(match &record.ask {
        Ask::Action { tool, input, effect, label, reasons, offer, .. } => {
            let headline = decisions::headline(tool, input, *effect);
            TaskEvent::ApprovalRequested {
                id: record.id,
                action: label.clone(),
                reasons: reasons.clone(),
                offer: offer.as_ref().map(RuleOfferView::from),
                effect: Some(effect.as_str().to_owned()),
                tool: Some(tool.clone()),
                input: Some(input.clone()),
                grantable: offer
                    .as_ref()
                    .is_some_and(|o| o.always && kairos_core::grants::grantable(&o.spec)),
                expires_at: record.expires_at.clone(),
                headline: headline.as_ref().map(|(sentence, _)| sentence.clone()),
                noun: headline.map(|(_, noun)| noun),
            }
        }
        Ask::Question { question } => {
            TaskEvent::QuestionAsked { id: record.id, question: question.clone() }
        }
        Ask::Checkpoint { .. } => return None,
    })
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
        let open_before = self.manager.decisions().open_for(&owner);
        let card = self.manager.decisions().park(&owner, ask);
        // The same call parked again keeps its one card.
        if open_before.iter().any(|open| open.id == card.id) {
            return card.id;
        }
        if let Some(event) = card_event(&card) {
            self.record(event);
        }
        self.manager.state_changed();
        card.id
    }

    fn workdir(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(&self.entry.lock().summary.workdir)
    }
}

impl Host for JobHost {
    fn event(&self, event: AgentEvent<'_>) {
        if let AgentEvent::Promise { id } = event {
            if let Some(item) = self.manager.followups().get(id) {
                self.manager.thread().append(
                    Speaker::Job,
                    Some(&self.job_id()),
                    crate::followups::promise_event(&item, "made"),
                );
                self.manager.journal_promise(&item, "made");
                self.manager.state_changed();
            }
            return;
        }
        if let AgentEvent::Remembered { id, action } = event {
            self.manager.draw_remembered(Speaker::Job, Some(&self.job_id()), id, action, None);
            return;
        }
        if let AgentEvent::Goal { id, action } = event {
            self.manager.draw_goal(Speaker::Job, Some(&self.job_id()), id, action);
            return;
        }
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
        if !request.stored
            && let Some(remember) = self.manager.decisions().take_approved(
                &self.job_id(),
                &decisions::call_sha256(&request.tool, &request.input),
                &request.action,
            )
        {
            return match (remember, &request.offer) {
                (Some(Remember::Task), Some(_)) => Decision::AllowForTask,
                _ => Decision::Allow,
            };
        }
        Decision::Parked(self.park(action_of(request, &self.workdir())))
    }

    async fn ask(&self, question: &str) -> Asked {
        Asked::Parked(self.park(Ask::Question { question: question.to_owned() }))
    }

    fn granted(&self, request: &ApprovalRequest, grant: &str, ok: bool, output: &str) {
        let ask = action_of(request, &self.workdir());
        self.manager.decisions().record_granted(&self.job_id(), ask, grant, ok, output);
    }

    fn pause_requested(&self) -> bool {
        self.entry.lock().pause
    }

    fn set_address(&self, address: &str) -> Result<String, String> {
        let job = self.job_id();
        self.manager
            .change_address(address, ChangedBy::Kairos, Speaker::Job, Some(&job))
            .map_err(|error| error.english())
    }

    fn unattended(&self) -> bool {
        self.entry.lock().job.unattended
    }

    fn thread_seq(&self) -> Option<u64> {
        self.manager.thread().last_owner_seq()
    }

    fn thread_docs(&self) -> Vec<kairos_core::recall::Doc> {
        self.manager.thread().docs(None)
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
        let (taken, notes) = {
            let mut state = self.entry.lock();
            (std::mem::take(&mut state.queued), std::mem::take(&mut state.job.follow_ups))
        };
        if taken.is_empty() && notes.is_empty() {
            return Vec::new();
        }
        if !taken.is_empty() {
            self.entry.live(TaskEvent::Queue { messages: Vec::new() });
        }
        // What the host learned while the job ran: a decided card, an act it ran.
        let mut messages: Vec<UserMessage> = notes
            .iter()
            .map(|note| {
                if note.owner {
                    let text = note
                        .text
                        .strip_prefix(OWNER_THROUGH_DESK)
                        .unwrap_or(&note.text)
                        .trim()
                        .to_owned();
                    self.entry.push(TaskEvent::UserMessage {
                        text,
                        attachments: Vec::new(),
                        steered: true,
                    });
                }
                UserMessage { content: vec![Block::text(&note.text)] }
            })
            .collect();
        if notes.iter().any(|note| !note.owner) {
            self.entry.save();
        }
        messages.extend(taken.iter().map(|message| {
            self.entry.push(TaskEvent::UserMessage {
                text: message.text.clone(),
                attachments: message.attachments.clone(),
                steered: true,
            });
            let files = attachments::describe(self.manager.thread().dir(), &message.attachments);
            let mut content = vec![Block::text(OWNER_THROUGH_DESK), Block::text(&message.text)];
            content.extend(attachments::claude_content(&files));
            UserMessage { content }
        }));
        messages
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
    /// The thread entry of his newest message in this wake.
    pub seq: Mutex<Option<u64>>,
    /// What the records hold about his message, for the now-block.
    pub recall: Vec<String>,
    /// The wake is not his doing (a promise came due, a watched place changed): a job it opens
    /// never uses the screen.
    pub unattended: bool,
}

impl DeskHost {
    fn record(&self, event: TaskEvent) {
        self.manager.thread().append(Speaker::Desk, None, event);
    }
}

impl Host for DeskHost {
    fn event(&self, event: AgentEvent<'_>) {
        if let AgentEvent::Promise { id } = event {
            if let Some(item) = self.manager.followups().get(id) {
                self.record(crate::followups::promise_event(&item, "made"));
                self.manager.journal_promise(&item, "made");
                self.manager.state_changed();
            }
            return;
        }
        if let AgentEvent::Remembered { id, action } = event {
            self.manager.draw_remembered(Speaker::Desk, None, id, action, None);
            return;
        }
        if let AgentEvent::Goal { id, action } = event {
            self.manager.draw_goal(Speaker::Desk, None, id, action);
            return;
        }
        // What this request carried is what the conversation holds now (the context line).
        let request = match &event {
            AgentEvent::TurnFinished { usage, .. } => Some(
                usage.input_tokens
                    + usage.cache_read_input_tokens
                    + usage.cache_creation_input_tokens,
            ),
            _ => None,
        };
        if let Some(used) = request {
            self.manager.desk().note_request(used);
        }
        if let Some(event) = task_event(event) {
            let changed = matches!(event, TaskEvent::ToolStarted { .. }) || request.is_some();
            if let TaskEvent::ToolStarted { name, summary } = &event {
                self.manager.desk().set_step(Some((name.clone(), summary.clone())));
            }
            self.record(event);
            if changed {
                self.manager.state_changed();
            }
        }
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        let decisions = self.manager.decisions();
        if !request.stored
            && decisions
                .take_approved(
                    decisions::DESK,
                    &decisions::call_sha256(&request.tool, &request.input),
                    &request.action,
                )
                .is_some()
        {
            return Decision::Allow;
        }
        let open_before = decisions.open_for(decisions::DESK);
        let card =
            decisions.park(decisions::DESK, action_of(request, &self.manager.desk_workdir()));
        if !open_before.iter().any(|open| open.id == card.id)
            && let Some(event) = card_event(&card)
        {
            announce_event(self.manager.activity(), "~thread", "Kairos", &event);
            self.record(event);
            self.manager.state_changed();
        }
        Decision::Parked(card.id)
    }

    fn granted(&self, request: &ApprovalRequest, grant: &str, ok: bool, output: &str) {
        let ask = action_of(request, &self.manager.desk_workdir());
        self.manager.decisions().record_granted(decisions::DESK, ask, grant, ok, output);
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
                crate::wake::WakeKind::Owner { seq, text, attachments, .. } => {
                    *self.latest.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some((text.clone(), attachments.clone()));
                    *self.seq.lock().unwrap_or_else(PoisonError::into_inner) = Some(seq);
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
        let mut lines = self.manager.situation();
        lines.extend(self.manager.onboarding_lines());
        lines.extend(self.recall.iter().cloned());
        lines
    }

    fn thread_seq(&self) -> Option<u64> {
        *self.seq.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn thread_docs(&self) -> Vec<kairos_core::recall::Doc> {
        self.manager.thread().docs(None)
    }

    fn start_job(&self, goal: &str, done_when: &str) -> Result<String, String> {
        self.manager
            .open_job(goal, done_when, self.unattended)
            .map_err(|error| crate::jobs::error_text(&error))
    }

    fn set_address(&self, address: &str) -> Result<String, String> {
        self.manager
            .change_address(address, ChangedBy::Kairos, Speaker::Desk, None)
            .map_err(|error| error.english())
    }

    fn erase_plan(&self, input: &Value) -> Result<(String, Value), String> {
        self.manager.erase_plan_for_card(input)
    }

    fn propose(
        &self,
        items: &[kairos_core::proactive::suggestions::NewSuggestion],
        outside: bool,
    ) -> Result<String, String> {
        self.manager.propose_card(items, outside)
    }

    fn build_extension(
        &self,
        draft: kairos_core::proactive::extensions::NewDraft,
        outside: bool,
    ) -> Result<String, String> {
        self.manager.draft_extension(draft, outside)
    }

    fn tell_job(&self) -> Result<String, String> {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some((text, attachments)) = latest else {
            return Err("There is no message of the owner in this wake to pass on.".to_owned());
        };
        self.manager.tell_job(&text, &attachments).map_err(|error| crate::jobs::error_text(&error))
    }
}
