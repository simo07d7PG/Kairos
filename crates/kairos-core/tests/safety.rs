//! Protecting Kairos's own state: commands that touch it always ask, no rule
//! or allowance covers them, changes made behind Kairos's back are detected,
//! and shell commands run isolated where the PC allows it.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use kairos_core::{
    DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Decision, Host, Settings, Task},
    config::{
        ApprovalCategory, ClassifierMode, DesktopApproval, Effort, IsolationMode, IsolationNetwork,
        McpApproval, MemoryApproval, ShellApproval,
    },
    rules::{RuleSpec, RuleStore},
    security, testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_tools::{
    isolation::Network,
    testing::RecordingIsolation,
    trust::{self, Resolution},
};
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

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.decide(request).await != Decision::Deny
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        self.decisions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or(Decision::Deny)
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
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
        max_turns: 10,
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete, ApprovalCategory::Send],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        desktop_approval: DesktopApproval::Ask,
        sensitive_windows: vec![],
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        max_images: 20,
        memory_approval: MemoryApproval::Auto,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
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

fn shell_outside(id: &str, command: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "shell", "input": {"command": command, "outside_sandbox": true}})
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

fn harmless_delete() -> &'static str {
    if cfg!(windows) {
        "Remove-Item -Force -ErrorAction SilentlyContinue nothing.txt"
    } else {
        "rm -f nothing.txt"
    }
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
async fn obfuscated_and_inline_commands_ask_under_their_own_reasons() {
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
    let host = SafetyHost::answering(&[Decision::Deny, Decision::Deny]);
    run(&fixture, &server, &host).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 2);
    assert!(asked[0].reasons.contains(&"obfuscated command".to_owned()), "{:?}", asked[0]);
    assert!(asked[1].reasons.contains(&"inline code that cannot be checked".to_owned()));
    assert!(asked.iter().all(|r| r.offer.is_none()));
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
async fn a_command_that_edits_the_rules_file_is_detected_and_the_rules_stop_applying() {
    let _turn = SERIAL.lock().await;
    let fixture = fixture();
    let store = RuleStore::new(&fixture.dirs.root);
    store
        .add(RuleSpec::Shell {
            words: vec!["git".to_owned(), "push".to_owned()],
            reason: ApprovalCategory::Send,
        })
        .expect("rule");
    let before = fs::read_to_string(fixture.dirs.root.join("approval-rules.json")).expect("rules");
    let edit = write_command("../data/approval-rules.json", "{\"rules\":[]}");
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
    assert_eq!(asked.len(), 2, "the stored rule was not applied: {asked:?}");
    assert!(asked[1].action.contains("git push"));
    assert!(trust::is_untrusted(&fixture.dirs.root.join("approval-rules.json")));

    // Putting the earlier copy back makes the rules apply again.
    trust::resolve(*id, Resolution::Restore).expect("restore");
    assert_eq!(
        fs::read_to_string(fixture.dirs.root.join("approval-rules.json")).expect("rules"),
        before
    );
    assert!(!trust::is_untrusted(&fixture.dirs.root.join("approval-rules.json")));
    let entries = security::recent(&fixture.dirs.root, 5);
    assert_eq!(entries[0].event, "tamper");
    assert_eq!(entries[0].kind, "rules");
}

#[tokio::test]
async fn edits_to_each_kind_of_protected_file_are_detected() {
    let _turn = SERIAL.lock().await;
    for (relative, kind) in [
        ("../data/schedules.json", "schedules"),
        ("../data/watchers.json", "watchers"),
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
            .find(|(k, _)| k.as_str() == kind)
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
    fs::write(fixture.dirs.root.join("schedules.json"), "[]").expect("user edit");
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
    assert!(!trust::is_untrusted(&fixture.dirs.root.join("schedules.json")));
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

// ---- isolation ----

fn isolated_fixture(isolation: &Arc<RecordingIsolation>) -> Fixture {
    let mut fixture = fixture();
    fixture.toolbox.isolation = isolation.clone();
    fixture
}

#[tokio::test]
async fn commands_run_isolated_with_the_working_folder_writable_and_the_data_folder_hidden() {
    let _turn = SERIAL.lock().await;
    let isolation = RecordingIsolation::available();
    let mut fixture = isolated_fixture(&isolation);
    fixture.settings.security.isolation_network = IsolationNetwork::Listed;
    fixture.settings.security.isolation_hosts = vec!["github.com".to_owned()];
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", "echo hi")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[]);
    run(&fixture, &server, &host).await;
    let runs = isolation.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].command, "echo hi");
    assert_eq!(runs[0].writable, [fixture.workdir.clone()]);
    assert!(runs[0].denied.contains(&fixture.dirs.root));
    assert_eq!(runs[0].network, Network::Only(vec!["github.com".to_owned()]));
    assert!(host.asked().is_empty());
    assert!(host.outputs().iter().any(|o| o.contains("isolated-ran")), "{:?}", host.outputs());
    // The model is told about the escape hatch.
    let tools = server.requests()[0].body["tools"].clone();
    let shell_tool =
        tools.as_array().expect("tools").iter().find(|t| t["name"] == "shell").expect("shell");
    assert!(shell_tool["input_schema"]["properties"]["outside_sandbox"].is_object());
}

#[tokio::test]
async fn network_denied_and_allowed_reach_the_backend() {
    let _turn = SERIAL.lock().await;
    for (setting, expected) in
        [(IsolationNetwork::Deny, Network::Deny), (IsolationNetwork::Allow, Network::Allow)]
    {
        let isolation = RecordingIsolation::available();
        let mut fixture = isolated_fixture(&isolation);
        fixture.settings.security.isolation_network = setting;
        let server = MockServer::start(vec![
            calls(vec![shell("toolu_1", "echo hi")]),
            kairos_llm::testing::report_reply(),
            done(),
        ])
        .await;
        run(&fixture, &server, &SafetyHost::answering(&[])).await;
        assert_eq!(isolation.runs()[0].network, expected);
    }
}

#[tokio::test]
async fn a_failing_isolated_command_explains_how_to_leave_isolation() {
    let _turn = SERIAL.lock().await;
    let isolation = RecordingIsolation::failing();
    let fixture = isolated_fixture(&isolation);
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", "echo hi")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[]);
    run(&fixture, &server, &host).await;
    assert!(host.outputs().iter().any(|o| o.contains("process isolation")), "{:?}", host.outputs());
}

#[tokio::test]
async fn a_command_that_needs_approval_asks_and_says_it_runs_outside_isolation() {
    let _turn = SERIAL.lock().await;
    let isolation = RecordingIsolation::available();
    let fixture = isolated_fixture(&isolation);
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", harmless_delete())]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[Decision::Allow]);
    run(&fixture, &server, &host).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].action.contains("(outside isolation)"), "{}", asked[0].action);
    assert!(isolation.runs().is_empty(), "it ran outside the sandbox after approval");
}

#[tokio::test]
async fn asking_to_leave_isolation_always_asks_and_no_rule_covers_it() {
    let _turn = SERIAL.lock().await;
    let isolation = RecordingIsolation::available();
    let fixture = isolated_fixture(&isolation);
    let command = if cfg!(windows) { "Write-Output hi" } else { "echo hi" };
    let server = MockServer::start(vec![
        calls(vec![shell_outside("toolu_1", command)]),
        calls(vec![shell_outside("toolu_2", command)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[Decision::AllowAlways, Decision::Deny]);
    run(&fixture, &server, &host).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 2);
    assert!(
        asked
            .iter()
            .all(|r| r.reasons.contains(&"runs outside isolation".to_owned()) && r.offer.is_none())
    );
    assert!(asked[0].action.contains("(outside isolation)"));
    assert!(isolation.runs().is_empty());
}

#[tokio::test]
async fn isolation_turned_off_or_unavailable_runs_commands_as_before() {
    let _turn = SERIAL.lock().await;
    // Turned off in the settings although the PC supports it.
    let isolation = RecordingIsolation::available();
    let mut fixture = isolated_fixture(&isolation);
    fixture.settings.security.isolation = IsolationMode::Off;
    let command = if cfg!(windows) { "Write-Output hi" } else { "echo hi" };
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", command)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[]);
    run(&fixture, &server, &host).await;
    assert!(isolation.runs().is_empty());
    assert!(host.outputs().iter().any(|o| o.contains("hi")), "{:?}", host.outputs());
    let shell_tool = server.requests()[0].body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|t| t["name"] == "shell")
        .cloned()
        .expect("shell");
    assert!(shell_tool["input_schema"]["properties"]["outside_sandbox"].is_null());

    // The default toolbox has no isolation at all.
    let fixture = self::fixture();
    let server = MockServer::start(vec![
        calls(vec![shell("toolu_1", command)]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = SafetyHost::answering(&[]);
    run(&fixture, &server, &host).await;
    assert!(host.outputs().iter().any(|o| o.contains("hi")));
}
