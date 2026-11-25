//! "Always allow" rules in the agent loop: what is offered with an approval,
//! what a choice stores, and what is never covered.

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use kairos_core::{
    DataDirs,
    agent::{
        self, AgentEvent, ApprovalRequest, Decision, Host, Resume, RuleScope, Settings, Task,
        Transcript,
    },
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    rules::{RuleSpec, RuleStore},
    testing,
    toolbox::Toolbox,
};
use kairos_desktop::{Action, Desktop, DesktopError, Screenshot, Support};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use serde_json::{Value, json};

/// Answers approvals from a script and records everything it is told.
#[derive(Default)]
struct RuleHost {
    decisions: Mutex<Vec<Decision>>,
    asked: Mutex<Vec<ApprovalRequest>>,
    auto: Mutex<Vec<(String, RuleSpec, RuleScope)>>,
    task_rules: Mutex<Vec<RuleSpec>>,
}

impl RuleHost {
    fn answering(decisions: &[Decision]) -> Self {
        Self { decisions: Mutex::new(decisions.iter().rev().copied().collect()), ..Self::default() }
    }

    fn asked(&self) -> Vec<ApprovalRequest> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn auto(&self) -> Vec<(String, RuleSpec, RuleScope)> {
        self.auto.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Host for RuleHost {
    fn event(&self, event: AgentEvent<'_>) {
        if let AgentEvent::AutoApproved { action, rule, scope } = event {
            self.auto.lock().unwrap_or_else(PoisonError::into_inner).push((
                action.to_owned(),
                rule.clone(),
                scope,
            ));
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

    fn task_rules(&self) -> Vec<RuleSpec> {
        self.task_rules.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn remember_for_task(&self, rule: &RuleSpec) {
        self.task_rules.lock().unwrap_or_else(PoisonError::into_inner).push(rule.clone());
    }
}

/// A host that can only say yes or no, like the terminal.
#[derive(Default)]
struct YesNoHost {
    asked: Mutex<Vec<ApprovalRequest>>,
}

impl Host for YesNoHost {
    fn event(&self, _event: AgentEvent<'_>) {}

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        true
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
    }
}

struct Fixture {
    temp: tempfile::TempDir,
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
        sensitive_windows: vec!["Bitwarden".to_owned()],
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        max_images: 20,
        memory_approval: MemoryApproval::Ask,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    };
    Fixture { temp, workdir, dirs, settings, toolbox: testing::toolbox() }
}

fn client(server: &MockServer) -> Client {
    let options = ClientOptions {
        base_url: server.base_url.clone(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    Client::new("test-key", options).expect("client")
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn calls(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

fn done() -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "ok"})], "end_turn"))
}

async fn run<H: Host>(fixture: &Fixture, server: &MockServer, host: &H, task: Task<'_>) {
    agent::run(&client(server), &fixture.settings, &fixture.toolbox, host, &fixture.dirs, task)
        .await
        .expect("agent run");
}

fn write_file(path: &std::path::Path) -> Value {
    tool_use(
        &format!("toolu_{}", path.display().to_string().len()),
        "str_replace_based_edit_tool",
        json!({"command": "create", "path": path.display().to_string(), "file_text": "hi"}),
    )
}

#[tokio::test]
async fn a_folder_rule_covers_that_folder_and_below_but_not_its_neighbours() {
    let fixture = fixture();
    let out = fixture.temp.path().join("reports").join("2026");
    let neighbour = fixture.temp.path().join("reports").join("2027");
    fs::create_dir_all(&out).expect("out");
    fs::create_dir_all(out.join("q1")).expect("q1");
    fs::create_dir_all(&neighbour).expect("neighbour");
    let server = MockServer::start(vec![
        calls(vec![write_file(&out.join("a.md"))]),
        calls(vec![write_file(&out.join("q1").join("b.md"))]),
        calls(vec![write_file(&neighbour.join("c.md"))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = RuleHost::answering(&[Decision::AllowAlways, Decision::Allow]);
    run(&fixture, &server, &host, Task::new("write reports", &fixture.workdir)).await;

    let asked = host.asked();
    assert_eq!(asked.len(), 2, "the write below the folder was covered");
    let offer = asked[0].offer.clone().expect("a folder offer");
    assert!(offer.always);
    let RuleSpec::Folder { path } = &offer.spec else { panic!("{offer:?}") };
    assert!(path.ends_with("2026"), "{path}");
    let neighbour_offer = asked[1].offer.clone().expect("offer for the neighbour");
    assert_ne!(neighbour_offer.spec, offer.spec);

    let auto = host.auto();
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0].2, RuleScope::Saved);
    assert_eq!(auto[0].1, offer.spec);
    for file in [out.join("a.md"), out.join("q1").join("b.md"), neighbour.join("c.md")] {
        assert!(file.is_file(), "{}", file.display());
    }
    let stored = RuleStore::new(&fixture.dirs.root).list();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].uses, 1);
}

#[tokio::test]
async fn the_data_folder_is_never_covered_by_a_rule() {
    let fixture = fixture();
    // A rule for the folder that holds the data folder.
    RuleStore::new(&fixture.dirs.root)
        .add(RuleSpec::Folder { path: fixture.temp.path().display().to_string() })
        .expect("rule");
    let outside = fixture.temp.path().join("elsewhere");
    fs::create_dir_all(&outside).expect("elsewhere");
    let rules_file = fixture.dirs.root.join("approval-rules.json");
    let server = MockServer::start(vec![
        calls(vec![write_file(&outside.join("fine.txt"))]),
        calls(vec![tool_use(
            "toolu_rules",
            "str_replace_based_edit_tool",
            json!({"command": "create", "path": rules_file.display().to_string(), "file_text": "{\"rules\":[]}"}),
        )]),
        calls(vec![write_file(&fixture.dirs.memories.join("note.md"))]),
        kairos_llm::testing::report_reply(),
        done()])
    .await;
    let host = RuleHost::answering(&[]);
    run(&fixture, &server, &host, Task::new("write", &fixture.workdir)).await;

    // The write beside the data folder was covered; the two inside it asked, with no offer.
    assert_eq!(host.auto().len(), 1);
    let asked = host.asked();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|request| request.offer.is_none()), "{asked:?}");
    assert!(outside.join("fine.txt").is_file());
    let text = fs::read_to_string(&rules_file).expect("rules file");
    assert!(text.contains("\"folder\""), "the denied write left the rules alone: {text}");
    assert!(!fixture.dirs.memories.join("note.md").exists());
}

#[tokio::test]
async fn allowing_a_command_for_the_task_carries_into_later_runs_but_stores_nothing() {
    let fixture = fixture();
    let host = RuleHost::answering(&[Decision::AllowForTask]);
    let first = MockServer::start(vec![
        calls(vec![tool_use("toolu_1", "shell", json!({"command": "git push origin a"}))]),
        calls(vec![tool_use("toolu_2", "shell", json!({"command": "git push origin b"}))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    run(&fixture, &first, &host, Task { id: Some("t1"), ..Task::new("push", &fixture.workdir) })
        .await;
    assert_eq!(host.asked().len(), 1);
    assert_eq!(host.auto().len(), 1);
    assert_eq!(host.auto()[0].2, RuleScope::Task);
    assert_eq!(
        host.task_rules.lock().expect("lock").as_slice(),
        [RuleSpec::Shell {
            words: vec!["git".into(), "push".into()],
            reason: ApprovalCategory::Send
        }]
    );
    assert!(RuleStore::new(&fixture.dirs.root).list().is_empty());

    // A later run of the same conversation starts with it (the host hands it back).
    let second = MockServer::start(vec![
        calls(vec![tool_use("toolu_3", "shell", json!({"command": "git push origin c"}))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let transcript = Transcript::load(&fixture.dirs.workspaces.join("t1")).expect("transcript");
    run(
        &fixture,
        &second,
        &host,
        Task {
            id: Some("t1"),
            resume: Some(transcript.into_resume().with_follow_up("again")),
            ..Task::new("push", &fixture.workdir)
        },
    )
    .await;
    assert_eq!(host.asked().len(), 1, "no new question");
    assert_eq!(host.auto().len(), 2);

    // A different conversation has no such rule.
    let third = MockServer::start(vec![
        calls(vec![tool_use("toolu_4", "shell", json!({"command": "git push origin d"}))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let other = RuleHost::answering(&[Decision::Allow]);
    run(&fixture, &third, &other, Task { id: Some("t2"), ..Task::new("push", &fixture.workdir) })
        .await;
    assert_eq!(other.asked().len(), 1);
}

#[tokio::test]
async fn shell_rules_ignore_force_flags_chains_and_ask_every_command() {
    let mut fixture = fixture();
    RuleStore::new(&fixture.dirs.root)
        .add(RuleSpec::Shell {
            words: vec!["git".into(), "push".into()],
            reason: ApprovalCategory::Send,
        })
        .expect("rule");
    let server = MockServer::start(vec![
        calls(vec![tool_use("toolu_1", "shell", json!({"command": "git push origin main"}))]),
        calls(vec![tool_use(
            "toolu_2",
            "shell",
            json!({"command": "git push --force origin main"}),
        )]),
        calls(vec![tool_use(
            "toolu_3",
            "shell",
            json!({"command": "git push origin main && echo hi"}),
        )]),
        calls(vec![tool_use(
            "toolu_4",
            "shell",
            json!({"command": "git push origin main; git push -f"}),
        )]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = RuleHost::answering(&[Decision::Allow, Decision::Allow, Decision::Allow]);
    run(&fixture, &server, &host, Task::new("push", &fixture.workdir)).await;
    assert_eq!(host.auto().len(), 1, "only the plain push");
    let asked = host.asked();
    assert_eq!(asked.len(), 3);
    assert!(asked.iter().all(|request| request.offer.is_none()), "{asked:?}");

    // With every command reviewed, rules do not apply and nothing is offered.
    fixture.settings.shell_approval = ShellApproval::Ask;
    let server = MockServer::start(vec![
        calls(vec![tool_use("toolu_5", "shell", json!({"command": "git push origin main"}))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = RuleHost::answering(&[Decision::Allow]);
    run(&fixture, &server, &host, Task::new("push", &fixture.workdir)).await;
    assert_eq!(host.asked().len(), 1);
    assert!(host.asked()[0].offer.is_none());
    assert!(host.auto().is_empty());
}

#[tokio::test]
async fn a_host_that_only_says_yes_or_no_still_works_and_never_stores_anything() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        calls(vec![tool_use("toolu_1", "shell", json!({"command": "git push origin a"}))]),
        calls(vec![tool_use("toolu_2", "shell", json!({"command": "git push origin b"}))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = YesNoHost::default();
    run(&fixture, &server, &host, Task::new("push", &fixture.workdir)).await;
    let asked = host.asked.lock().expect("lock").clone();
    assert_eq!(asked.len(), 2, "every push asks");
    assert!(asked[0].offer.is_some(), "the offer is there; a yes/no host just ignores it");
    assert!(RuleStore::new(&fixture.dirs.root).list().is_empty());
}

#[tokio::test]
async fn memory_changes_are_remembered_only_in_ask_mode_and_never_after_outside_content() {
    let mut fixture = fixture();
    fixture.toolbox.memory = Some(fixture.dirs.memories.clone());
    let create = |id: &str, path: &str| {
        tool_use(id, "memory", json!({"command": "create", "path": path, "file_text": "x"}))
    };
    let server = MockServer::start(vec![
        calls(vec![create("toolu_1", "/memories/a.md")]),
        calls(vec![create("toolu_2", "/memories/b.md")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = RuleHost::answering(&[Decision::AllowForTask]);
    run(&fixture, &server, &host, Task::new("remember", &fixture.workdir)).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 1);
    let offer = asked[0].offer.clone().expect("offer");
    assert_eq!(offer.spec, RuleSpec::Memory);
    assert!(!offer.always, "memory changes are never stored as rules");
    assert_eq!(host.auto().len(), 1);
    assert!(RuleStore::new(&fixture.dirs.root).list().is_empty());

    // Guarded mode after reading outside content: asked, with nothing to remember.
    fixture.settings.memory_approval = MemoryApproval::Guarded;
    let outside = Resume {
        messages: vec![
            kairos_llm::Message::user_text("look it up"),
            kairos_llm::Message::assistant(vec![kairos_llm::Block(
                json!({"type": "web_search_tool_result", "tool_use_id": "srv_1", "content": []}),
            )]),
        ],
        system: None,
        turns: 1,
        cost_usd: 0.0,
        started_at: None,
        follow_up: Some("now remember it".to_owned()),
        follow_up_content: Vec::new(),
    };
    let server = MockServer::start(vec![
        calls(vec![create("toolu_3", "/memories/c.md")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = RuleHost::answering(&[Decision::AllowForTask]);
    run(
        &fixture,
        &server,
        &host,
        Task { resume: Some(outside), ..Task::new("look it up", &fixture.workdir) },
    )
    .await;
    let asked = host.asked();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].reasons[0].contains("after reading"), "{:?}", asked[0].reasons);
    assert!(asked[0].offer.is_none());
    assert!(host.auto().is_empty());
}

// ---- screen control ----

struct FakeDesktop {
    window: Mutex<String>,
    clicks: Mutex<u32>,
}

impl Desktop for FakeDesktop {
    fn platform(&self) -> &'static str {
        "Fake"
    }

    fn support(&self) -> Support {
        Support::Ready
    }

    fn screenshot(&self) -> Result<Screenshot, DesktopError> {
        Ok(Screenshot { png: b"\x89PNG fake".to_vec(), width: 100, height: 50 })
    }

    fn zoom(&self, _region: [i64; 4]) -> Result<Screenshot, DesktopError> {
        self.screenshot()
    }

    fn perform(&self, _action: &Action) -> Result<String, DesktopError> {
        *self.clicks.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok("OK".to_owned())
    }

    fn ui_elements(&self, _limit: usize) -> Result<String, DesktopError> {
        Ok(String::new())
    }

    fn foreground_window(&self) -> Option<String> {
        Some(self.window.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }

    fn user_active(&self) -> bool {
        false
    }

    fn stop_presses(&self) -> u64 {
        0
    }
}

fn click(id: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "left_click", "toolset_name": "computer", "input": {"coordinate": [5, 5]}})
}

#[tokio::test]
async fn screen_actions_can_be_allowed_for_the_task_but_sensitive_windows_always_ask() {
    let mut fixture = fixture();
    let desktop =
        Arc::new(FakeDesktop { window: Mutex::new("Notes".into()), clicks: Mutex::new(0) });
    fixture.toolbox.desktop = Some(desktop.clone() as Arc<dyn Desktop>);
    let server = MockServer::start(vec![
        calls(vec![click("toolu_1")]),
        calls(vec![click("toolu_2")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = RuleHost::answering(&[Decision::AllowForTask]);
    run(&fixture, &server, &host, Task::new("click", &fixture.workdir)).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 1, "the second click was covered");
    let offer = asked[0].offer.clone().expect("offer");
    assert_eq!(offer.spec, RuleSpec::Screen);
    assert!(!offer.always, "screen control is never a stored rule");
    assert_eq!(host.auto().len(), 1);
    assert_eq!(*desktop.clicks.lock().expect("lock"), 2);

    // In a password manager, a task-wide choice does not apply.
    *desktop.window.lock().expect("lock") = "Bitwarden - Vault".to_owned();
    let server = MockServer::start(vec![
        calls(vec![click("toolu_3")]),
        calls(vec![click("toolu_4")]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = RuleHost::answering(&[Decision::AllowForTask, Decision::Allow, Decision::Allow]);
    run(&fixture, &server, &host, Task::new("click", &fixture.workdir)).await;
    let asked = host.asked();
    // First click: the screen question (remembered), then the sensitive one. The second
    // click: covered by the task choice, but the sensitive question comes back.
    let sensitive: Vec<_> = asked
        .iter()
        .filter(|r| r.reasons.iter().any(|reason| reason == "sensitive window"))
        .collect();
    assert_eq!(sensitive.len(), 2, "{asked:?}");
    assert!(sensitive.iter().all(|request| request.offer.is_none()));
    assert!(RuleStore::new(&fixture.dirs.root).list().is_empty());
}

// ---- switching models in a conversation ----

#[tokio::test]
async fn a_conversation_can_continue_on_another_model() {
    let fixture = fixture();
    let first = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![
            json!({"type": "thinking", "thinking": "Hmm.", "signature": "sig-1"}),
            json!({"type": "text", "text": "First answer."}),
        ],
        "end_turn",
    ))])
    .await;
    let host = RuleHost::default();
    run(&fixture, &first, &host, Task { id: Some("m1"), ..Task::new("hello", &fixture.workdir) })
        .await;
    let transcript = Transcript::load(&fixture.dirs.workspaces.join("m1")).expect("transcript");
    assert_eq!(transcript.model, "claude-opus-5-5");

    let mut other = fixture.settings.clone();
    other.model = "claude-sonnet-5-5".to_owned();
    other.effort = Effort::Low;
    let second = MockServer::start(vec![done()]).await;
    agent::run(
        &client(&second),
        &other,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task {
            id: Some("m1"),
            resume: Some(transcript.into_resume().with_follow_up("and now?")),
            ..Task::new("hello", &fixture.workdir)
        },
    )
    .await
    .expect("resumed on another model");

    let request = &second.requests()[0];
    assert_eq!(request.body["model"], "claude-sonnet-5-5");
    assert_eq!(request.body["output_config"]["effort"], "low");
    // Earlier turns, thinking included, are sent as they were; the API is told
    // to drop any thinking block it cannot verify instead of failing.
    assert_eq!(request.conversation()[1]["content"][0]["signature"], "sig-1");
    assert_eq!(request.body["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block");
    assert!(
        request
            .header("anthropic-beta")
            .is_some_and(|beta| beta.contains("thinking-binding-controls-2026-08-01"))
    );
    let transcript = Transcript::load(&fixture.dirs.workspaces.join("m1")).expect("transcript");
    assert_eq!(
        transcript.model, "claude-sonnet-5-5",
        "the transcript names the model of the last run"
    );
}
