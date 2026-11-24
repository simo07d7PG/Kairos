//! Writes the TypeScript shapes of the API (`web/src/generated/api.ts`) from the Rust types, and
//! fails when the committed file is stale.
//!
//! Regenerate with `KAIROS_UPDATE_TYPES=1 cargo test -p kairos-server typegen`.

use std::{fs, path::Path};

use ts_rs::{Config, TS};

use crate::{
    AnswerBody, ApprovalBody, CreateTask, EditBody, FolderChoice, FolderRequest, Info, KeyBody,
    McpInfo, MessageBody, OpenRequest, SkillItem,
    attachments::{AttachmentInfo, Kind, Upload},
    changes::ChangedFile,
    projects::{Project, ProjectBody},
    search::{Field, Hit},
    tasks::{
        PlanStatus, PlanStep, QueuedMessage, Status, TaskEvent, TaskPatch, TaskSnapshot,
        TaskSummary,
    },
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
        TaskSummary::decl(&cfg),
        PlanStatus::decl(&cfg),
        PlanStep::decl(&cfg),
        QueuedMessage::decl(&cfg),
        TaskEvent::decl(&cfg),
        TaskSnapshot::decl(&cfg),
        McpInfo::decl(&cfg),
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
        Project::decl(&cfg),
        ProjectBody::decl(&cfg),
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
