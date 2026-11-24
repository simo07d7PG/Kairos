//! Memory and skill writes made through the stores are Kairos's own; writes
//! made around them are changes nobody announced.

use std::fs;

use kairos_tools::{
    memory::Memory,
    skills::Skills,
    trust::{self, Kind, Report},
};
use serde_json::json;

#[test]
fn memory_writes_through_the_tool_are_recorded_and_others_are_not() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("memories");
    fs::create_dir_all(&root).expect("root");
    trust::watch(Kind::Memory, &root);
    let (_task, _) = trust::task_started();
    let memory = Memory::new(root.clone());
    memory
        .execute(&json!({"command": "create", "path": "/memories/a.md", "file_text": "one"}))
        .expect("create");
    assert!(trust::scan(std::slice::from_ref(&root)).is_empty());

    fs::write(root.join("a.md"), "two").expect("write around the tool");
    let reports = trust::scan(std::slice::from_ref(&root));
    let [Report::Tampered(change)] = reports.as_slice() else { panic!("{reports:?}") };
    assert_eq!(change.files, ["a.md"]);
    // The changed note stays untrusted even if the tool writes another one meanwhile.
    memory
        .execute(&json!({"command": "create", "path": "/memories/b.md", "file_text": "x"}))
        .expect("create b");
    assert!(trust::is_untrusted(&root));
    assert_eq!(trust::changed_files(&root), ["a.md"]);
}

#[test]
fn skill_saves_and_deletes_through_the_tool_are_recorded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("skills");
    fs::create_dir_all(&root).expect("root");
    trust::watch(Kind::Skills, &root);
    let (_task, _) = trust::task_started();
    let skills = Skills::new(root.clone());
    skills
        .execute(&json!({"command": "save", "name": "deploy", "description": "Deploys.", "content": "Steps."}))
        .expect("save");
    assert!(trust::scan(std::slice::from_ref(&root)).is_empty());
    skills.execute(&json!({"command": "delete", "name": "deploy"})).expect("delete");
    assert!(trust::scan(std::slice::from_ref(&root)).is_empty());
}
