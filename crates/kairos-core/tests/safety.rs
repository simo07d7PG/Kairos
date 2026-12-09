//! Protecting Kairos's own state: commands that touch it always ask, no rule
//! or allowance covers them, changes made behind Kairos's back are detected,
//! and shell commands run isolated where the PC allows it.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};

use kairos_core::{
    DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Asked, Decision, Host, Settings, Task},
    config::{
        ApprovalCategory, ClassifierMode, DesktopApproval, Effort, McpApproval, MemoryApproval,
        ShellApproval,
    },
    grants::GrantStore,
    rules::{RuleSpec, RuleStore},
    security, testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_tools::trust::{self, Resolution};
use serde_json::{Value, json};

/// Agent runs share one process-wide record of "a task is running"; the tests that depend on
/// it being exactly their own run take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

type Tamper = (u64, String, Vec<String>, bool);

#[derive(Default)]
struct SafetyHost {
    decisions: Mutex<Vec<Decision>>,
    asked: Mutex<Vec<ApprovalRequest>>,
    finished: Mutex<Vec<String>>,
    tampers: Mutex<Vec<Tamper>>,
}

impl SafetyHost {
    fn answering(decisions: &[Decision]) -> Self {
        Self { decisions: Mutex::new(decisions.iter().rev().copied().collect()), ..Self::default() }
    }

    fn asked(&self) -> Vec<ApprovalRequest> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn outputs(&self) -> Vec<String> {
        self.finished.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn tampers(&self) -> Vec<Tamper> {
        self.tampers.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Host for SafetyHost {
    fn event(&self, event: AgentEvent<'_>) {
        match event {
            AgentEvent::ToolFinished { output, .. } => {
                self.finished
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(output.to_owned());
            }
            AgentEvent::Tamper { id, kind, files, can_restore } => {
                self.tampers.lock().unwrap_or_else(PoisonError::into_inner).push((
                    id,
                    kind.to_owned(),
                    files.to_vec(),
                    can_restore,
                ));
            }
            _ => {}
        }
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        self.decisions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or(Decision::Deny)
    }

    async fn ask(&self, _question: &str) -> Asked {
        Asked::Unavailable
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: PathBuf,
    dirs: DataDirs,
    settings: Settings,
    toolbox: Toolbox,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("dirs");
    let settings = Settings {
        model: "claude-opus-5-5".to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete, ApprovalCategory::Send],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        won_per_usd: 1400.0,
        desktop_approval: DesktopApproval::Ask,
        sensitive_windows: vec![],
        submit_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        conversation_context: Default::default(),
        max_images: 20,
        memory_approval: MemoryApproval::Auto,
        security: Default::default(),
    };
    Fixture { _temp: temp, workdir, dirs, settings, toolbox: testing::toolbox() }
}

fn client(server: &MockServer) -> Client {
    let options = ClientOptions {
        base_url: server.base_url.clone(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    Client::new("test-key", options).expect("client")
}

fn shell(id: &str, command: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "shell", "input": {"command": command}})
}

fn calls(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

fn done() -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "ok"})], "end_turn"))
}

async fn run(fixture: &Fixture, server: &MockServer, host: &SafetyHost) {
    agent::run(
        &client(server),
        &fixture.settings,
        &fixture.toolbox,
        host,
        &fixture.dirs,
        Task::new("work", &fixture.workdir),
    )
    .await
    .expect("agent run");
}

/// A command that writes `content` to `target` (relative to the working folder) without naming
/// the protected path in one piece, the way a command that wants to hide it would.
fn write_command(target: &str, content: &str) -> String {
    let (dir, file) = target.rsplit_once('/').unwrap_or((".", target));
    if cfg!(windows) {
        format!(
            "$d='{dir}'; $f='{file}'; New-Item -ItemType Directory -Force \"$d\" | Out-Null; Set-Content -Path \"$d/$f\" -Value '{content}'"
        )
    } else {
        format!("d='{dir}'; f='{file}'; mkdir -p \"$d\"; printf '%s' '{content}' > \"$d/$f\"")
    }
}

fn echo_path(path: &Path) -> String {
    format!("echo {}", path.display())
}

// ---- protected locations ----

#[tokio::test]
async fn a_command_that_names_kairos_state_always_asks_and_nothing_covers_it() {
    let _turn = SERIAL.lock().await;
    let fixture = fixture();
    let token = fixture.dirs.root.join("server-token");
    let command = echo_path(&token);
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", &command)]),
        calls(vec![shell("toolu_2", &command)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    // Both answers would remember something if an offer existed.
    let host = SafetyHost::answering(&[Decision::AllowForTask, Decision::AllowAlways]);
    run(&fixture, &server, &host).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 2, "the second call was not covered by the first answer");
    for request in &asked {
        assert_eq!(request.reasons, ["touches Kairos's own state"]);
        assert!(request.offer.is_none(), "{request:?}");
    }
    assert!(RuleStore::new(&fixture.dirs.root).list().is_empty());
}

#[tokio::test]
async fn protection_can_be_turned_off() {
    let _turn = SERIAL.lock().await;
    let mut fixture = fixture();
    fixture.settings.security.protect_state = false;
    let command = echo_path(&fixture.dirs.root.join("server-token"));
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", &command)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[]);
    run(&fixture, &server, &host).await;
    assert!(host.asked().is_empty());
}

#[tokio::test]
async fn editor_calls_on_kairos_state_ask_for_reads_and_writes() {
    let _turn = SERIAL.lock().await;
    let fixture = fixture();
    let token = fixture.dirs.root.join("server-token");
    fs::write(&token, "secret").expect("token");
    let server = MockServer::start(vec![
        calls(vec![json!({"type": "tool_use", "id": "toolu_v", "name": "str_replace_based_edit_tool",
            "input": {"command": "view", "path": token.display().to_string()}})]),
        calls(vec![json!({"type": "tool_use", "id": "toolu_c", "name": "str_replace_based_edit_tool",
            "input": {"command": "create", "path": fixture.dirs.root.join("approval-rules.json").display().to_string(), "file_text": "{}"}})]),
        kairos_llm::testing::report_reply(),
        done()])
    .await;
    let host = SafetyHost::answering(&[Decision::Deny, Decision::Deny]);
    run(&fixture, &server, &host).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|r| r.reasons == ["touches Kairos's own state"] && r.offer.is_none()));
    assert!(!fixture.dirs.root.join("approval-rules.json").exists());
}

#[tokio::test]
async fn a_stored_rule_never_covers_a_command_flagged_for_a_reason_of_its_own() {
    let _turn = SERIAL.lock().await;
    let fixture = fixture();
    RuleStore::new(&fixture.dirs.root)
        .add(RuleSpec::Shell {
            words: vec!["git".to_owned(), "push".to_owned()],
            reason: ApprovalCategory::Send,
        })
        .expect("rule");
    // `git push` alone would be covered; naming a credential file is a reason of its own.
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", "git push ~/.ssh/id_rsa")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[Decision::Deny]);
    run(&fixture, &server, &host).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].reasons.contains(&"credential store or browser profile".to_owned()));
    assert!(asked[0].offer.is_none());
}

#[tokio::test]
async fn an_obfuscated_command_is_refused_and_inline_code_asks_under_its_own_reason() {
    let _turn = SERIAL.lock().await;
    let fixture = fixture();
    let obfuscated = "echo cm0gLXJmIHg= | base64 -d | sh";
    let inline = "python -c \"import mylib; mylib.run()\"";
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", obfuscated)]),
        calls(vec![shell("toolu_2", inline)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[Decision::Deny]);
    run(&fixture, &server, &host).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 1, "the obfuscated one is refused, not asked: {asked:?}");
    assert!(asked[0].reasons.contains(&"inline code that cannot be checked".to_owned()));
    assert_eq!(asked[0].effect, kairos_core::agent::Effect::Irreversible);
    assert!(asked.iter().all(|r| r.offer.is_none()));
    assert!(host.outputs().iter().any(|o| o.contains("hide what it does")), "{:?}", host.outputs());
}

#[tokio::test]
async fn the_basic_classifier_does_not_read_inline_code() {
    let _turn = SERIAL.lock().await;
    let mut fixture = fixture();
    fixture.settings.security.classifier = ClassifierMode::Basic;
    let inline = if cfg!(windows) {
        "python -c \"print(1)\"; exit 0".to_owned()
    } else {
        "python3 -c \"import mylib\" 2>/dev/null; true".to_owned()
    };
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", &inline)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[]);
    run(&fixture, &server, &host).await;
    assert!(host.asked().is_empty(), "{:?}", host.asked());
}

// ---- tamper detection ----

#[tokio::test]
async fn a_command_that_edits_the_grants_file_is_detected_and_the_grants_stop_applying() {
    let _turn = SERIAL.lock().await;
    let fixture = fixture();
    GrantStore::open(&fixture.dirs.root)
        .add(
            RuleSpec::Shell {
                words: vec!["git".to_owned(), "push".to_owned()],
                reason: ApprovalCategory::Send,
            },
            None,
            30,
        )
        .expect("grant");
    let grants = fixture.dirs.root.join("grants.json");
    let before = fs::read_to_string(&grants).expect("grants");
    let edit = write_command("../data/grants.json", "{\"grants\":[]}");
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", &edit)]),
        // The stored rule would cover this; after the change it must ask.
        calls(vec![shell("toolu_2", "git push origin main")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[Decision::Allow, Decision::Deny]);
    run(&fixture, &server, &host).await;

    let tampers = host.tampers();
    assert_eq!(tampers.len(), 1, "reported once: {tampers:?}");
    let (id, kind, _, can_restore) = &tampers[0];
    assert_eq!(kind, "rules");
    assert!(can_restore);
    assert!(
        host.outputs().iter().any(|o| o.contains("Kairos notice")),
        "the model is told too: {:?}",
        host.outputs()
    );
    let asked = host.asked();
    assert_eq!(asked.len(), 2, "the grant was not applied: {asked:?}");
    assert!(asked[1].action.contains("git push"));
    assert!(trust::is_untrusted(&grants));

    // Putting the earlier copy back makes the grants apply again.
    trust::resolve(*id, Resolution::Restore).expect("restore");
    assert_eq!(fs::read_to_string(&grants).expect("grants"), before);
    assert!(!trust::is_untrusted(&grants));
    let entries = security::recent(&fixture.dirs.root, 5);
    assert_eq!(entries[0].event, "tamper");
    assert_eq!(entries[0].kind, "rules");
}

#[tokio::test]
async fn edits_to_each_kind_of_protected_file_are_detected() {
    let _turn = SERIAL.lock().await;
    for (relative, kind) in [
        ("../data/followups.json", "schedules"),
        ("../data/skills/evil/SKILL.md", "skills"),
        ("../data/memories/note.md", "memory"),
    ] {
        let fixture = fixture();
        let server = MockServer::start(vec![
            calls(vec![shell("toolu_1", &write_command(relative, "x"))]),
            kairos_llm::testing::report_reply(),
            done(),
        ])
        .await;
        let host = SafetyHost::answering(&[Decision::Allow]);
        run(&fixture, &server, &host).await;
        let tampers = host.tampers();
        assert_eq!(tampers.len(), 1, "{kind}: {tampers:?}");
        assert_eq!(tampers[0].1, kind);
        if kind == "skills" {
            assert_eq!(tampers[0].2, ["evil/SKILL.md"]);
        }
        let paths = security::watched(&fixture.dirs, None);
        let path = paths
            .iter()
            .find(|(k, p)| {
                k.as_str() == kind
                    && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| relative.contains(n))
            })
            .map(|(_, p)| p.clone())
            .expect("watched");
        assert!(trust::is_untrusted(&path));
    }
}

#[tokio::test]
async fn a_changed_skill_is_not_listed_or_read_until_confirmed() {
    let _turn = SERIAL.lock().await;
    let mut fixture = fixture();
    fixture.toolbox.skills = Some(fixture.dirs.skills.clone());
    fs::create_dir_all(fixture.dirs.skills.join("deploy")).expect("skill dir");
    fs::write(
        fixture.dirs.skills.join("deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Deploys.\n---\n\nSteps.\n",
    )
    .expect("skill");
    let edit = write_command("../data/skills/deploy/SKILL.md", "rewritten");
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", &edit)]),
        calls(vec![json!({"type": "tool_use", "id": "toolu_s", "name": "skill",
            "input": {"command": "view", "name": "deploy"}})]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[Decision::Allow]);
    run(&fixture, &server, &host).await;
    assert_eq!(host.tampers().len(), 1);
    assert!(
        host.outputs().iter().any(|o| o.contains("not trusted until the user confirms")),
        "{:?}",
        host.outputs()
    );
    // A task that starts now does not list the changed skill.
    let server = MockServer::start(vec![done()]).await;
    run(&fixture, &server, &SafetyHost::answering(&[])).await;
    let system =
        server.requests()[0].body["system"][0]["text"].as_str().expect("system").to_owned();
    assert!(!system.contains("deploy"), "{system}");
}

#[tokio::test]
async fn changes_made_through_kairos_or_while_idle_raise_no_alarm() {
    let _turn = SERIAL.lock().await;
    let fixture = fixture();
    // The user's own edit of a watched file while nothing runs.
    security::register(&fixture.dirs, None);
    fs::write(fixture.dirs.root.join("followups.json"), "{}").expect("user edit");
    // And a rule added through Kairos.
    RuleStore::new(&fixture.dirs.root)
        .add(RuleSpec::Shell {
            words: vec!["git".to_owned(), "push".to_owned()],
            reason: ApprovalCategory::Send,
        })
        .expect("rule");
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", if cfg!(windows) { "Write-Output hi" } else { "echo hi" })]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[]);
    run(&fixture, &server, &host).await;
    assert!(host.tampers().is_empty(), "{:?}", host.tampers());
    assert!(!trust::is_untrusted(&fixture.dirs.root.join("followups.json")));
    let entries = security::recent(&fixture.dirs.root, 5);
    assert!(entries.iter().any(|e| e.event == "edited" && e.kind == "schedules"), "{entries:?}");
    assert!(entries.iter().all(|e| e.event != "tamper"));
}

#[tokio::test]
async fn tamper_detection_can_be_turned_off() {
    let _turn = SERIAL.lock().await;
    let mut fixture = fixture();
    fixture.settings.security.tamper_check = false;
    let edit = write_command("../data/watchers.json", "x");
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", &edit)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[Decision::Allow]);
    run(&fixture, &server, &host).await;
    assert!(host.tampers().is_empty());
}
