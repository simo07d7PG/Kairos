//! Writes the TypeScript shapes of the API (`web/src/generated/api.ts`) from the Rust types, and
//! fails when the committed file is stale.
//!
//! Regenerate with `KAIROS_UPDATE_TYPES=1 cargo test -p kairos-server typegen`.

use std::{fs, path::Path};

use ts_rs::{Config, TS};

use crate::{
    AnswerBody, AppInfo, ApprovalBody, FolderChoice, FolderRequest, HoldBody, Info, KeyBody,
    McpInfo, MessageBody, MoveBody, Notable, OpenRequest, Posted, PresenceBody, ReviewedBody,
    SkillItem, ThreadSnapshot, ThreadWindow, UpdateState, UpdateStatus, VoiceInfo, WindowAction,
    WindowBody, WindowState,
    address_api::{AddressBody, AddressChangeView, AddressView},
    attachments::{AttachmentInfo, Kind, Upload},
    changes::ChangedFile,
    config_api::{ConfigChanges, ConfigField, ConfigView, ModelOption},
    connections_api::{
        ConnectionBody, ConnectionPatch, ConnectionView, ConnectionsView, RecommendedView,
        RegistryView, ToolView, VarBody, VarView,
    },
    consolidate::{ProposalBody, ProposalView},
    erase::{EraseBody, ErasedView},
    events::{
        MismatchView, PlanStatus, PlanStep, QueuedMessage, ReportState, ReportView, ReviewLine,
        Status, SuggestionView, TaskEvent, TaskKind, TaskSnapshot, TaskSummary, UndoItem, UndoRef,
        UndoView,
    },
    extensions::{
        AutomationView, ButtonView, ChartPoint, DraftAnswerBody, EnabledBody, ExtensionPreview,
        ExtensionVersionView, ExtensionView, ExtensionsView, ListItem, PanelBlock, PanelCard,
        PanelView, RemovedExtensionView, RevertBody, ReviseBody, SkillView, StatItem,
    },
    followups::{FollowUpView, FollowUpsView, PatchBody as FollowUpPatch, SnoozeBody},
    hands_api::{
        GrantChange, GrantView, GrantsView, HeldItemView, HeldView, RestoredView, UndoEntries,
        UndoEntryView,
    },
    initiative::{GoalCloseBody, GoalView, InitiativeView, SkipView, SuggestionBody},
    jobs::{ContextView, DeskModelView, DeskView, JobView, PendingView, StepView, ThreadState},
    manage::{
        DeletedItem, DeletedSkills, FileText, HistoryItem, ModelCost, SkillDetail, SkillFile,
        SpendParts, Usage, UsageDay, UsageTask, VersionText,
    },
    memory_api::{
        EditLineBody, JournalDay, JournalEntryView, LineView, MemoryView, RestoreLineBody,
        VersionView,
    },
    model_api::{ThreadModelBody, ThreadModelView},
    onboarding::OnboardingView,
    permissions_api::{
        FlagChange, FlagMoveBody, FlagView, MoveView, PermissionsView, ToolChoice, ToolGrantBody,
    },
    rules_api::{Remember, RuleOfferView, RuleScopeView, RuleView},
    security_api::{
        Location, OpenChange, ResolveBody, SecurityEvent, SecurityInfo, SecurityView, TokenInfo,
    },
    skill_drafts::DraftBody,
    thread::{Speaker, ThreadEntry},
};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/src/generated/api.ts");

const HEADER: &str = "// Generated from the Rust API types in crates/kairos-server. Do not edit.\n\
// Regenerate: KAIROS_UPDATE_TYPES=1 cargo test -p kairos-server typegen\n";

fn render() -> String {
    let cfg = Config::default();
    let decls = [
        Kind::decl(&cfg),
        AttachmentInfo::decl(&cfg),
        Upload::decl(&cfg),
        ChangedFile::decl(&cfg),
        Status::decl(&cfg),
        TaskKind::decl(&cfg),
        TaskSummary::decl(&cfg),
        PlanStatus::decl(&cfg),
        PlanStep::decl(&cfg),
        QueuedMessage::decl(&cfg),
        ReportState::decl(&cfg),
        MismatchView::decl(&cfg),
        ReportView::decl(&cfg),
        ReviewLine::decl(&cfg),
        SuggestionView::decl(&cfg),
        ListItem::decl(&cfg),
        StatItem::decl(&cfg),
        ChartPoint::decl(&cfg),
        ButtonView::decl(&cfg),
        PanelBlock::decl(&cfg),
        PanelView::decl(&cfg),
        AutomationView::decl(&cfg),
        SkillView::decl(&cfg),
        ExtensionPreview::decl(&cfg),
        TaskEvent::decl(&cfg),
        TaskSnapshot::decl(&cfg),
        Speaker::decl(&cfg),
        ThreadEntry::decl(&cfg),
        ThreadWindow::decl(&cfg),
        StepView::decl(&cfg),
        DeskModelView::decl(&cfg),
        ContextView::decl(&cfg),
        DeskView::decl(&cfg),
        JobView::decl(&cfg),
        PendingView::decl(&cfg),
        ThreadState::decl(&cfg),
        ThreadSnapshot::decl(&cfg),
        Posted::decl(&cfg),
        McpInfo::decl(&cfg),
        VarView::decl(&cfg),
        ConnectionView::decl(&cfg),
        RegistryView::decl(&cfg),
        ConnectionsView::decl(&cfg),
        ToolView::decl(&cfg),
        VarBody::decl(&cfg),
        ConnectionBody::decl(&cfg),
        ConnectionPatch::decl(&cfg),
        RecommendedView::decl(&cfg),
        AppInfo::decl(&cfg),
        WindowAction::decl(&cfg),
        WindowState::decl(&cfg),
        WindowBody::decl(&cfg),
        UpdateState::decl(&cfg),
        UpdateStatus::decl(&cfg),
        AddressView::decl(&cfg),
        AddressChangeView::decl(&cfg),
        AddressBody::decl(&cfg),
        EraseBody::decl(&cfg),
        ErasedView::decl(&cfg),
        VoiceInfo::decl(&cfg),
        Notable::decl(&cfg),
        PresenceBody::decl(&cfg),
        HoldBody::decl(&cfg),
        Info::decl(&cfg),
        SkillItem::decl(&cfg),
        KeyBody::decl(&cfg),
        MessageBody::decl(&cfg),
        ApprovalBody::decl(&cfg),
        AnswerBody::decl(&cfg),
        OpenRequest::decl(&cfg),
        FolderRequest::decl(&cfg),
        FolderChoice::decl(&cfg),
        FollowUpView::decl(&cfg),
        FollowUpsView::decl(&cfg),
        FollowUpPatch::decl(&cfg),
        SnoozeBody::decl(&cfg),
        RuleView::decl(&cfg),
        RuleOfferView::decl(&cfg),
        Remember::decl(&cfg),
        RuleScopeView::decl(&cfg),
        MoveBody::decl(&cfg),
        ReviewedBody::decl(&cfg),
        GrantView::decl(&cfg),
        GrantChange::decl(&cfg),
        GrantsView::decl(&cfg),
        UndoRef::decl(&cfg),
        UndoItem::decl(&cfg),
        UndoView::decl(&cfg),
        UndoEntryView::decl(&cfg),
        UndoEntries::decl(&cfg),
        HeldItemView::decl(&cfg),
        HeldView::decl(&cfg),
        RestoredView::decl(&cfg),
        ConfigField::decl(&cfg),
        ModelOption::decl(&cfg),
        ConfigView::decl(&cfg),
        ConfigChanges::decl(&cfg),
        ThreadModelView::decl(&cfg),
        ThreadModelBody::decl(&cfg),
        DeletedItem::decl(&cfg),
        HistoryItem::decl(&cfg),
        VersionText::decl(&cfg),
        LineView::decl(&cfg),
        JournalDay::decl(&cfg),
        ProposalView::decl(&cfg),
        MemoryView::decl(&cfg),
        VersionView::decl(&cfg),
        JournalEntryView::decl(&cfg),
        EditLineBody::decl(&cfg),
        RestoreLineBody::decl(&cfg),
        ProposalBody::decl(&cfg),
        DraftBody::decl(&cfg),
        OnboardingView::decl(&cfg),
        MoveView::decl(&cfg),
        FlagView::decl(&cfg),
        ToolChoice::decl(&cfg),
        FlagChange::decl(&cfg),
        PermissionsView::decl(&cfg),
        FlagMoveBody::decl(&cfg),
        ToolGrantBody::decl(&cfg),
        FileText::decl(&cfg),
        SkillFile::decl(&cfg),
        SkillDetail::decl(&cfg),
        DeletedSkills::decl(&cfg),
        ModelCost::decl(&cfg),
        SpendParts::decl(&cfg),
        UsageDay::decl(&cfg),
        UsageTask::decl(&cfg),
        Usage::decl(&cfg),
        TokenInfo::decl(&cfg),
        SecurityInfo::decl(&cfg),
        Location::decl(&cfg),
        SecurityEvent::decl(&cfg),
        OpenChange::decl(&cfg),
        SecurityView::decl(&cfg),
        ResolveBody::decl(&cfg),
        SuggestionBody::decl(&cfg),
        GoalCloseBody::decl(&cfg),
        GoalView::decl(&cfg),
        SkipView::decl(&cfg),
        InitiativeView::decl(&cfg),
        ExtensionView::decl(&cfg),
        RemovedExtensionView::decl(&cfg),
        ExtensionsView::decl(&cfg),
        PanelCard::decl(&cfg),
        ExtensionVersionView::decl(&cfg),
        DraftAnswerBody::decl(&cfg),
        ReviseBody::decl(&cfg),
        EnabledBody::decl(&cfg),
        RevertBody::decl(&cfg),
    ];
    let mut out = String::from(HEADER);
    for decl in decls {
        out.push_str(&format!("\nexport {decl}\n"));
    }
    out
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[test]
fn generated_api_types_are_current() {
    let expected = render();
    let path = Path::new(FILE);
    if std::env::var_os("KAIROS_UPDATE_TYPES").is_some() {
        fs::write(path, &expected).expect("write the generated types");
        return;
    }
    let current = fs::read_to_string(path).unwrap_or_default();
    assert!(
        normalize(&current) == expected,
        "web/src/generated/api.ts is out of date; run `KAIROS_UPDATE_TYPES=1 cargo test -p kairos-server typegen` and commit it"
    );
}
