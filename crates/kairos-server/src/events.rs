//! What happens in a run, as the screens and the stored logs see it.

use kairos_core::agent;
use serde::{Deserialize, Serialize};

use crate::{
    attachments::AttachmentInfo,
    changes::ChangedFile,
    extensions::ExtensionPreview,
    rules_api::{Remember, RuleOfferView, RuleScopeView, RuleView},
};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// A job waiting in line for the one at work to end.
    Queued,
    Running,
    /// Parked: an approval waits for the owner. Nothing runs meanwhile.
    WaitingApproval,
    /// Parked: a question (or the checkpoint) waits for the owner. Nothing runs meanwhile.
    WaitingAnswer,
    /// The owner paused it: it stopped between two steps and keeps its place until he resumes.
    Paused,
    Completed,
    /// Reported part of the work done, or said "done" with work still pending.
    Partial,
    /// Reported that it could not go on.
    Blocked,
    /// Ended in a way that does not show the work was done; the owner has to look.
    NeedsConfirmation,
    Refused,
    BudgetExceeded,
    TurnLimit,
    Failed,
    Stopped,
    /// The server went away while it was running.
    Interrupted,
}

impl Status {
    /// Not ended: running, in line, paused, or parked on the owner.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Running
                | Self::WaitingApproval
                | Self::WaitingAnswer
                | Self::Paused
        )
    }

    /// Parked on the owner: a card waits, and nothing runs.
    pub fn is_waiting(self) -> bool {
        matches!(self, Self::WaitingApproval | Self::WaitingAnswer)
    }

    /// Ended before finishing the work, so it can be continued.
    pub fn is_resumable(self) -> bool {
        matches!(self, Self::Interrupted | Self::Stopped | Self::BudgetExceeded | Self::Failed)
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskEvent {
    TurnStarted {
        turn: u32,
    },
    BlockStarted {
        kind: String,
    },
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    Retrying {
        attempt: u32,
    },
    ToolStarted {
        name: String,
        summary: String,
    },
    ToolFinished {
        ok: bool,
        output: String,
    },
    TurnFinished {
        cost_usd: f64,
    },
    ServerTool {
        name: String,
    },
    Waiting {
        reason: String,
    },
    /// A card the owner answers: an act that waits for his yes (a decision record). `id` is
    /// the record's number, the same in the job's log and in the thread.
    ApprovalRequested {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        action: String,
        /// Why it asks; `checkpoint` for the question whether to go on spending.
        reasons: Vec<String>,
        /// What he may remember with the answer, if anything.
        #[serde(default)]
        offer: Option<RuleOfferView>,
        /// `outward`, `irreversible`, ... (none on cards of earlier versions).
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        effect: Option<String>,
        /// The exact call the card is drawn from: the tool and its input.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        tool: Option<String>,
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable, type = "unknown"))]
        input: Option<serde_json::Value>,
        /// "이런 건 앞으로 묻지 말고" can be offered: a grant may cover this kind of act.
        #[serde(default)]
        grantable: bool,
        /// RFC 3339; the act expires unanswered then.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        expires_at: Option<String>,
        /// What a recognisable act is about to do (`메일 발송 요청`), and the same as a noun
        /// phrase (`메일 보내기`); none when the call is not recognisable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        headline: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        noun: Option<String>,
    },
    ApprovalResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        approved: bool,
        /// What he chose to remember with an approval.
        #[serde(default)]
        remember: Option<Remember>,
        /// `card` or `typed` (a short yes in the thread).
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        by: Option<String>,
        /// The grant he gave with the approval.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        grant: Option<String>,
    },
    /// A decision changed state after his answer: `executing`, `done`, `failed`, `expired`,
    /// `superseded` or `unknown`. `result` is what the act said when it ran.
    Decision {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        state: String,
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        result: Option<String>,
    },
    /// The changes of a report were undone (as far as they could be).
    Undone {
        /// The undo record: the job's id or `desk-<wake>`.
        key: String,
        report: UndoView,
    },
    /// He marked a report as seen.
    Reviewed {
        job: String,
    },
    /// An action that needs approval went ahead because a rule covers it.
    AutoApproved {
        action: String,
        rule: RuleView,
        scope: RuleScopeView,
    },
    QuestionAsked {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        question: String,
    },
    QuestionAnswered {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        answer: Option<String>,
    },
    /// The run was continued after it had ended.
    Resumed,
    /// Words of the owner: in the thread, what he typed; in a job, what reached it.
    UserMessage {
        text: String,
        #[serde(default)]
        attachments: Vec<AttachmentInfo>,
        /// Delivered to a run that was going (`tell_job`, or a message during a desk turn).
        #[serde(default)]
        steered: bool,
    },
    /// Live only: the messages waiting to be delivered to the running job.
    Queue {
        messages: Vec<QueuedMessage>,
    },
    /// Live only: the job's summary changed.
    Summary {
        task: TaskSummary,
    },
    /// A file that grants power changed during a call without Kairos or the owner writing it.
    /// Kairos does not trust it until he decides.
    Tamper {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        /// `rules`, `schedules`, `config`, `skills`, `memory` or `extensions`.
        kind: String,
        files: Vec<String>,
        /// The earlier copy is kept, so the change can be undone.
        can_restore: bool,
    },
    /// He decided about a [`TaskEvent::Tamper`]: `kept` or `restored`.
    TamperResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        outcome: String,
    },
    /// Files the run created or changed.
    FilesChanged {
        files: Vec<ChangedFile>,
    },
    /// A screenshot Claude took; `file` is its name in the job's screens folder.
    Screenshot {
        file: String,
    },
    /// Older screenshots were deleted to stay within the per-job cap.
    ScreensDropped {
        #[cfg_attr(test, ts(type = "number"))]
        count: usize,
    },
    /// Claude replaced its plan checklist.
    Plan {
        steps: Vec<PlanStep>,
    },
    /// A note from Kairos itself (cleaned, length-capped text).
    Notice {
        title: String,
        body: String,
    },
    /// A promise: `made`, `edited`, `snoozed`, `cancelled`, `due` (its time came), `changed`
    /// (what it watches changed) or `kept` (it ended).
    Promise {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        action: String,
        what: String,
        /// When it comes due next (RFC 3339).
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        next: Option<String>,
        /// How it repeats, in words (`매일 09:00`).
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        every: Option<String>,
        /// What it watches, in words.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        watch: Option<String>,
        /// `due`: the time it was set for (RFC 3339), and whether the app was off then.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        at: Option<String>,
        #[serde(default)]
        missed: bool,
        /// `changed`: what changed, in words.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        change: Option<String>,
    },
    /// He came back for the first time today and Kairos has something to tell: the causes,
    /// counted. Drawn before the desk speaks, so what it says has a visible reason.
    Returned {
        /// When he was last here (RFC 3339).
        since: String,
        /// Jobs that ended since.
        #[cfg_attr(test, ts(type = "number"))]
        ended: usize,
        /// Cards waiting for him.
        #[cfg_attr(test, ts(type = "number"))]
        waiting: usize,
        /// Promises due later today.
        #[cfg_attr(test, ts(type = "number"))]
        due: usize,
        /// Things put aside more than 30 days ago, not mentioned before.
        #[cfg_attr(test, ts(type = "number"))]
        held: usize,
        /// Messages held back while he was away (quiet hours, the daily limit).
        #[cfg_attr(test, ts(type = "number"))]
        kept: usize,
        /// New files in Downloads and Desktop, named beside the other causes.
        #[serde(default)]
        #[cfg_attr(test, ts(type = "number"))]
        new_files: usize,
        /// His connected calendar has entries today.
        #[serde(default)]
        calendar: bool,
    },
    /// Something kept about the owner: `added` or `replaced` by Kairos (shown with a way to take
    /// it back), `cancelled`, `edited` or `forgotten` by him. Drawn from the stored line.
    Remembered {
        /// `P3` (the profile) or `N12` (the notes).
        id: String,
        action: String,
        /// The line as it is after the change (or as it was, when forgotten).
        text: String,
        /// What it said before a replacement.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        before: Option<String>,
        /// `owner`, `observed`, `outside`, `inferred`, `pc` or `earlier`.
        source: String,
        /// The profile's section, or the note's topic.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        section: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        topic: Option<String>,
    },
    /// How Kairos addresses the owner changed: by him (the settings, an undo), or by Kairos at
    /// his request (`set_address`), shown with a way to take it back.
    Addressed {
        before: String,
        after: String,
    },
    /// He picked another model for the conversation (`chosen`), or went back to the settings'
    /// one. It applies from the next answer and the next job on.
    ModelChanged {
        before: String,
        after: String,
        /// The name of `after`, e.g. `Claude Sonnet 5.5`.
        #[serde(default)]
        name: String,
        #[serde(default)]
        chosen: bool,
    },
    /// The daily consolidation proposes a line for his profile; nothing is kept until he says
    /// it is right.
    Proposal {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        section: String,
        text: String,
        /// Why Kairos thinks so, in his language.
        why: String,
    },
    /// He answered a proposal; `line` is the profile line it became.
    ProposalResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        accepted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        line: Option<String>,
    },
    /// After a long job, a skill the model drafted; nothing is kept until he presses [저장].
    SkillDraft {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        name: String,
        description: String,
        content: String,
        /// The job's tool turns.
        #[cfg_attr(test, ts(type = "number"))]
        turns: usize,
        /// A skill of that name exists and would be replaced (its history keeps it).
        #[serde(default)]
        replaces: bool,
    },
    /// He kept a drafted skill, or not.
    SkillDraftResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        saved: bool,
        name: String,
    },
    /// Next steps Kairos proposes on a card: at a plan review (`review`), as the day's plan at
    /// his first return (`today`), or because he asked (`asked`). Drawn from the stored items;
    /// he answers each with 하기, 나중에 or 그만.
    Suggestions {
        /// The card's number.
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        kind: String,
        items: Vec<SuggestionView>,
    },
    /// He answered one item of a card: `do`, `later` or `stop`.
    SuggestionAnswered {
        /// The item.
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        #[cfg_attr(test, ts(type = "number"))]
        card: u64,
        answer: String,
    },
    /// A draft of an extension of the app (a panel, an automation or a skill) the desk made with
    /// `build_extension`; nothing is kept until he presses [추가].
    ExtensionDraft {
        /// The draft's number (`XD-3`).
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        /// `panel`, `automation` or `skill`.
        kind: String,
        name: String,
        /// What need of his it serves.
        #[serde(default)]
        why: String,
        /// Drafted in a session that had read outside content.
        #[serde(default)]
        outside: bool,
        /// The extension it would change, and its name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable, type = "number"))]
        replaces: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        replaces_name: Option<String>,
        /// What it would add: a panel drawn with the data of the moment, or the rest in words.
        #[serde(default)]
        preview: ExtensionPreview,
    },
    /// A draft was answered: `added`, `dismissed` or `revised` (he asked for changes), or
    /// `replaced` (Kairos drafted the same thing again).
    ExtensionDraftResolved {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        answer: String,
        name: String,
        /// The extension it became.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable, type = "number"))]
        extension: Option<u64>,
    },
    /// A goal of his: `added`, `updated`, `done` or `dropped` by Kairos (an added one is shown
    /// with a way to take it back), `cancelled` or `closed` by him, or `ended` (its week is over).
    Goal {
        #[cfg_attr(test, ts(type = "number"))]
        id: u64,
        action: String,
        text: String,
        /// `week` or `ongoing`.
        horizon: String,
        /// A week goal's last day, `YYYY-MM-DD`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional = nullable))]
        until: Option<String>,
    },
    /// Onboarding: "대표님에 대해 이해한 내용", the profile as it stands, each line to confirm or correct,
    /// and what Kairos cannot see yet.
    Review {
        lines: Vec<ReviewLine>,
        cannot_see: Vec<String>,
    },
    /// Onboarding: a connection Kairos offers (`mail`), one card each.
    Offer {
        kind: String,
    },
    /// In the thread: a job was opened, started, parked or resumed. `state` is `queued`,
    /// `started`, `waiting`, `resumed` or `told` (his words were passed to it).
    Job {
        job: String,
        title: String,
        state: String,
    },
    Finished {
        status: Status,
        message: String,
        answer: Option<String>,
        transcript: Option<String>,
        /// What the run reported about its work, with what the checks found.
        #[serde(default)]
        report: Option<ReportView>,
        /// Why the run needs confirmation (`no_report`, `mismatch`, `question`,
        /// `context_window`, `early_stop`, `empty`, `desk_limit`).
        #[serde(default)]
        reason: Option<String>,
        /// The changes it recorded, which 되돌리기 can take back.
        #[serde(default)]
        #[cfg_attr(test, ts(optional = nullable))]
        undo: Option<UndoRef>,
    },
}

/// One proposed next step, as its card shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestionView {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    pub title: String,
    pub why: String,
    /// What Kairos does on 하기.
    pub action: String,
    /// Offered once more after he said 나중에.
    #[serde(default)]
    pub again: bool,
}

impl From<&kairos_core::proactive::suggestions::Suggestion> for SuggestionView {
    fn from(item: &kairos_core::proactive::suggestions::Suggestion) -> Self {
        Self {
            id: item.id,
            title: item.title.clone(),
            why: item.why.clone(),
            action: item.action.clone(),
            again: item.again_of.is_some(),
        }
    }
}

/// A profile line as the onboarding review shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLine {
    pub id: String,
    pub section: String,
    pub text: String,
    pub source: String,
}

/// A report's undo record, as the thread shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoRef {
    pub key: String,
    /// Changes that can be taken back.
    #[cfg_attr(test, ts(type = "number"))]
    pub reversible: usize,
    /// Changes nothing can take back (commands, screen actions, outward acts).
    #[cfg_attr(test, ts(type = "number"))]
    pub unrecorded: usize,
}

/// One path in an undo's outcome.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoItem {
    /// `moved`, `copied`, `made`, `held`, `written` or `unrecorded`.
    pub kind: String,
    pub path: String,
    /// Why it was left: `missing`, `changed`, `occupied`, `not_empty`, `failed`,
    /// `not_reversible`.
    #[cfg_attr(test, ts(optional = nullable))]
    pub reason: Option<String>,
}

/// What an undo did.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoView {
    pub undone: Vec<UndoItem>,
    pub skipped: Vec<UndoItem>,
    pub not_reversible: Vec<UndoItem>,
}

impl From<kairos_tools::undo::Report> for UndoView {
    fn from(report: kairos_tools::undo::Report) -> Self {
        let items = |list: Vec<kairos_tools::undo::Item>| {
            list.into_iter()
                .map(|item| UndoItem { kind: item.kind, path: item.path, reason: item.reason })
                .collect()
        };
        Self {
            undone: items(report.undone),
            skipped: items(report.skipped),
            not_reversible: items(report.not_reversible),
        }
    }
}

impl TaskEvent {
    /// Pieces of a stream that are merged or dropped before an event is stored.
    pub fn is_streaming(&self) -> bool {
        matches!(
            self,
            Self::Text { .. }
                | Self::Thinking { .. }
                | Self::BlockStarted { .. }
                | Self::Retrying { .. }
                | Self::TurnStarted { .. }
                | Self::TurnFinished { .. }
        )
    }
}

/// How a run said its work went.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportState {
    Done,
    Partial,
    Blocked,
}

/// Where a check found the report wrong or unsupported.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MismatchView {
    /// `missing_file`, `untouched_file`, `unlisted_change`, `pending_with_done`,
    /// `unverified_with_done` or `no_evidence`.
    pub kind: String,
    pub detail: String,
}

/// The `report` of a run: its own account of the work, shown as written.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportView {
    pub status: ReportState,
    pub did: String,
    pub evidence: Vec<String>,
    pub not_verified: Vec<String>,
    pub pending: Vec<String>,
    pub files: Vec<String>,
    pub mismatches: Vec<MismatchView>,
}

impl From<&agent::WorkReport> for ReportView {
    fn from(report: &agent::WorkReport) -> Self {
        Self {
            status: match report.status {
                agent::ReportStatus::Done => ReportState::Done,
                agent::ReportStatus::Partial => ReportState::Partial,
                agent::ReportStatus::Blocked => ReportState::Blocked,
            },
            did: report.did.clone(),
            evidence: report.evidence.clone(),
            not_verified: report.not_verified.clone(),
            pending: report.pending.clone(),
            files: report.files.clone(),
            mismatches: report
                .mismatches
                .iter()
                .map(|m| MismatchView {
                    kind: match m.kind {
                        agent::MismatchKind::MissingFile => "missing_file",
                        agent::MismatchKind::UntouchedFile => "untouched_file",
                        agent::MismatchKind::UnlistedChange => "unlisted_change",
                        agent::MismatchKind::PendingWithDone => "pending_with_done",
                        agent::MismatchKind::UnverifiedWithDone => "unverified_with_done",
                        agent::MismatchKind::NoEvidence => "no_evidence",
                    }
                    .to_owned(),
                    detail: m.detail.clone(),
                })
                .collect(),
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
}

/// One line of the plan checklist Claude keeps.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: PlanStatus,
}

impl From<&agent::PlanStep> for PlanStep {
    fn from(step: &agent::PlanStep) -> Self {
        Self {
            text: step.text.clone(),
            status: match step.status {
                agent::PlanStatus::Pending => PlanStatus::Pending,
                agent::PlanStatus::InProgress => PlanStatus::InProgress,
                agent::PlanStatus::Done => PlanStatus::Done,
                agent::PlanStatus::Skipped => PlanStatus::Skipped,
            },
        }
    }
}

/// Words of the owner waiting to reach the running job.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedMessage {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
}

/// What a stored run is.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// A conversation of an earlier version (`task.json`): read only, shown under 기록.
    #[default]
    Conversation,
    /// Work the desk handed to the job lane.
    Job,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: String,
    #[serde(default)]
    pub kind: TaskKind,
    /// What the owner asked first; for a job, its goal.
    pub prompt: String,
    /// Shown in lists: the first line of the prompt, or the name the owner gave.
    #[serde(default)]
    pub title: String,
    pub workdir: String,
    pub status: Status,
    pub created_at: String,
    pub turns: u32,
    pub cost_usd: f64,
    /// Files attached to the first prompt.
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
    /// A job: how it can check that it is finished.
    #[serde(default)]
    pub done_when: String,
    /// A job: when it last started running (RFC 3339).
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub started_at: Option<String>,
    /// A job: when it ended (RFC 3339).
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub finished_at: Option<String>,
}

/// A run's summary, log, plan and waiting messages, as one page needs them.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub task: TaskSummary,
    pub events: Vec<TaskEvent>,
    /// Claude's latest plan checklist for the current run; empty when it made none.
    #[serde(default)]
    pub plan: Vec<PlanStep>,
    /// Messages sent to the job that it has not taken yet.
    #[serde(default)]
    pub queued: Vec<QueuedMessage>,
}

/// What went wrong with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    NotFound,
    BadRequest(String),
    /// The request is understood but not allowed.
    Forbidden(String),
    Conflict(String),
    Unavailable(String),
}
