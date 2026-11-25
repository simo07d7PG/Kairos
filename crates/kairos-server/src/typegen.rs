//! Writes the TypeScript shapes of the API (`web/src/generated/api.ts`) from the Rust types, and
//! fails when the committed file is stale.
//!
//! Regenerate with `KAIROS_UPDATE_TYPES=1 cargo test -p kairos-server typegen`.

use std::{fs, path::Path};

use ts_rs::{Config, TS};

use crate::{
    AnswerBody, AppInfo, ApprovalBody, CreateTask, EditBody, FolderChoice, FolderRequest, HoldBody,
    Info, KeyBody, McpInfo, MessageBody, Notable, OpenRequest, PresenceBody, SkillItem, VoiceInfo,
    attachments::{AttachmentInfo, Kind, Upload},
    changes::ChangedFile,
    config_api::{ConfigChanges, ConfigField, ConfigView},
    connections_api::{
        ConnectionBody, ConnectionPatch, ConnectionView, ConnectionsView, RecommendedView,
        RegistryView, ToolView, VarBody, VarView,
    },
    manage::{
        DeletedItem, DeletedSkills, FileText, HistoryItem, MemoryFile, MemoryList, ModelCost,
        SkillDetail, SkillFile, Usage, UsageDay, UsageTask, VersionText,
    },
    proactive_api::{
        AnswerItemBody, BacklogBody, BacklogItem, BriefingBody, LastTask, MoveBody,
        ProactiveStatus, RuleBody, ScheduleBody, ScheduleView, TickView, WatcherBody, WatcherView,
    },
    projects::{Project, ProjectBody},
    remote::{
        AddressChoice, AuditEntry, DevicePatch, DeviceView, PairingBody, PairingView,
        RemoteSettingsBody, RemoteView, SessionView,
    },
    rules_api::{Remember, RuleItem, RuleOfferView, RuleScopeView, RuleView},
    search::{Field, Hit},
    security_api::{
        IsolationInfo, Location, OpenChange, ResolveBody, SecurityEvent, SecurityInfo,
        SecurityView, TokenInfo,
    },
    skill_exchange::{
        ImportBody, ImportDecision, ImportFile, ImportOutcome, ImportPreview, ImportResult,
        ImportSkill, Skipped,
    },
    tasks::{
        HelperEnd, HelperLabel, MismatchView, PlanStatus, PlanStep, QueuedMessage, ReportState,
        ReportView, Status, TaskEvent, TaskOptions, TaskOrigin, TaskPatch, TaskSnapshot,
        TaskSummary,
    },
};

use crate::update::{UpdateOffer, UpdateStatus};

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
        TaskSummary::decl(&cfg),
        PlanStatus::decl(&cfg),
        PlanStep::decl(&cfg),
        QueuedMessage::decl(&cfg),
        ReportState::decl(&cfg),
        MismatchView::decl(&cfg),
        ReportView::decl(&cfg),
        HelperLabel::decl(&cfg),
        HelperEnd::decl(&cfg),
        TaskEvent::decl(&cfg),
        TaskSnapshot::decl(&cfg),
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
        VoiceInfo::decl(&cfg),
        UpdateOffer::decl(&cfg),
        UpdateStatus::decl(&cfg),
        Notable::decl(&cfg),
        PresenceBody::decl(&cfg),
        HoldBody::decl(&cfg),
        Info::decl(&cfg),
        SkillItem::decl(&cfg),
        KeyBody::decl(&cfg),
        CreateTask::decl(&cfg),
        MessageBody::decl(&cfg),
        ApprovalBody::decl(&cfg),
        AnswerBody::decl(&cfg),
        OpenRequest::decl(&cfg),
        FolderRequest::decl(&cfg),
        FolderChoice::decl(&cfg),
        TaskPatch::decl(&cfg),
        EditBody::decl(&cfg),
        Field::decl(&cfg),
        Hit::decl(&cfg),
        TaskOrigin::decl(&cfg),
        LastTask::decl(&cfg),
        RuleBody::decl(&cfg),
        ScheduleView::decl(&cfg),
        ScheduleBody::decl(&cfg),
        BacklogItem::decl(&cfg),
        BacklogBody::decl(&cfg),
        MoveBody::decl(&cfg),
        AnswerItemBody::decl(&cfg),
        WatcherView::decl(&cfg),
        WatcherBody::decl(&cfg),
        TickView::decl(&cfg),
        ProactiveStatus::decl(&cfg),
        BriefingBody::decl(&cfg),
        Project::decl(&cfg),
        ProjectBody::decl(&cfg),
        TaskOptions::decl(&cfg),
        RuleView::decl(&cfg),
        RuleOfferView::decl(&cfg),
        Remember::decl(&cfg),
        RuleScopeView::decl(&cfg),
        RuleItem::decl(&cfg),
        ConfigField::decl(&cfg),
        ConfigView::decl(&cfg),
        ConfigChanges::decl(&cfg),
        DeletedItem::decl(&cfg),
        HistoryItem::decl(&cfg),
        VersionText::decl(&cfg),
        MemoryFile::decl(&cfg),
        MemoryList::decl(&cfg),
        FileText::decl(&cfg),
        SkillFile::decl(&cfg),
        SkillDetail::decl(&cfg),
        DeletedSkills::decl(&cfg),
        ModelCost::decl(&cfg),
        UsageDay::decl(&cfg),
        UsageTask::decl(&cfg),
        Usage::decl(&cfg),
        ImportFile::decl(&cfg),
        ImportSkill::decl(&cfg),
        Skipped::decl(&cfg),
        ImportPreview::decl(&cfg),
        ImportDecision::decl(&cfg),
        ImportBody::decl(&cfg),
        ImportOutcome::decl(&cfg),
        ImportResult::decl(&cfg),
        IsolationInfo::decl(&cfg),
        TokenInfo::decl(&cfg),
        SecurityInfo::decl(&cfg),
        Location::decl(&cfg),
        SecurityEvent::decl(&cfg),
        OpenChange::decl(&cfg),
        SecurityView::decl(&cfg),
        ResolveBody::decl(&cfg),
        DeviceView::decl(&cfg),
        PairingView::decl(&cfg),
        AuditEntry::decl(&cfg),
        AddressChoice::decl(&cfg),
        RemoteView::decl(&cfg),
        RemoteSettingsBody::decl(&cfg),
        PairingBody::decl(&cfg),
        DevicePatch::decl(&cfg),
        SessionView::decl(&cfg),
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
