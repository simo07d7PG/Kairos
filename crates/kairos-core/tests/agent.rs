//! End-to-end tests of the agent loop against a scripted Messages API.

use std::{
    fs,
    path::Path,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use kairos_core::{
    DataDirs,
    agent::{
        self, AgentEvent, ApprovalRequest, Asked, BudgetScope, Decision, Host, Outcome, Settings,
        Task, Transcript, UserMessage,
    },
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    testing,
    toolbox::Toolbox,
    usage::Ledger,
};
use kairos_llm::{
    Block, Client, ClientOptions,
    testing::{MockReply, MockServer, conversation, message_stream, message_stream_with},
};
use serde_json::{Value, json};

#[derive(Default)]
struct TestHost {
    allow: bool,
    answer: Option<String>,
    approvals: Mutex<Vec<ApprovalRequest>>,
    questions: Mutex<Vec<String>>,
    events: Mutex<Vec<String>>,
    /// Messages the user "typed" while the task runs; each is handed over once.
    queued: Mutex<Vec<UserMessage>>,
}

impl TestHost {
    fn queue(&self, text: &str) {
        let message = UserMessage { content: vec![Block::text(text)] };
        self.queued.lock().unwrap_or_else(PoisonError::into_inner).push(message);
    }

    fn still_queued(&self) -> usize {
        self.queued.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    fn allowing() -> Self {
        Self { allow: true, ..Self::default() }
    }

    fn approvals(&self) -> Vec<ApprovalRequest> {
        self.approvals.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Host for TestHost {
    fn event(&self, event: AgentEvent<'_>) {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{event:?}"));
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        self.approvals.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        if self.allow { Decision::Allow } else { Decision::Deny }
    }

    async fn ask(&self, question: &str) -> Asked {
        self.questions.lock().unwrap_or_else(PoisonError::into_inner).push(question.to_owned());
        self.answer.clone().map_or(Asked::Unavailable, Asked::Answer)
    }

    fn take_user_messages(&self) -> Vec<UserMessage> {
        std::mem::take(&mut *self.queued.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: std::path::PathBuf,
    dirs: DataDirs,
    settings: Settings,
    toolbox: Toolbox,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("data dirs");
    let settings = Settings {
        model: "claude-opus-5-5".to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        refusal_fallback: true,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![
            ApprovalCategory::Delete,
            ApprovalCategory::Send,
            ApprovalCategory::Publish,
            ApprovalCategory::SystemSettings,
        ],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        won_per_usd: 1400.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: vec!["Bitwarden".to_owned()],
        submit_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        conversation_context: Default::default(),
        max_images: 20,
        memory_approval: MemoryApproval::Guarded,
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

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn editor(input: Value) -> Value {
    tool_use("toolu_edit", "str_replace_based_edit_tool", input)
}

fn shell(id: &str, command: &str) -> Value {
    tool_use(id, "shell", json!({"command": command}))
}

fn read_command(file: &str) -> String {
    if cfg!(windows) { format!("Get-Content {file}") } else { format!("cat {file}") }
}

async fn run(
    fixture: &Fixture,
    server: &MockServer,
    host: &TestHost,
    prompt: &str,
) -> agent::Report {
    agent::run(
        &client(server),
        &fixture.settings,
        &fixture.toolbox,
        host,
        &fixture.dirs,
        Task::new(prompt, &fixture.workdir),
    )
    .await
    .expect("agent run")
}

/// Tool results in the user message that follows the first assistant turn.
fn tool_results(request: &Value) -> Vec<Value> {
    conversation(request)[2]["content"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn completes_a_task_with_the_editor_and_shell() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "thinking", "thinking": "Plan the file.", "signature": "sig-1"}),
                text("Creating the file."),
                editor(json!({"command": "create", "path": "hello.txt", "file_text": "hello kairos\n"})),
                shell("toolu_shell", &read_command("hello.txt")),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Done: hello.txt created.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();

    let report = run(&fixture, &server, &host, "Create hello.txt").await;

    assert_eq!(
        report.outcome,
        Outcome::Completed { answer: "Done: hello.txt created.".to_owned() }
    );
    assert_eq!(report.turns, 3, "two tool turns and the report, then the closing message");
    assert!(report.cost_usd > 0.0);
    assert_eq!(
        fs::read_to_string(fixture.workdir.join("hello.txt")).expect("file"),
        "hello kairos\n"
    );
    assert!(host.approvals().is_empty(), "nothing here needs approval");

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let first = &requests[0].body;
    assert_eq!(first["model"], "claude-opus-5-5");
    assert_eq!(first["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(first["cache_control"]["type"], "ephemeral");
    assert_eq!(first["thinking"]["type"], "adaptive");
    assert_eq!(first["output_config"]["effort"], "high");
    assert_eq!(first["fallbacks"], "default");
    assert_eq!(
        requests[0].header("anthropic-beta"),
        Some("server-side-fallback-2026-07-01,compact-2026-01-12")
    );
    assert_eq!(first["context_management"]["edits"][0]["type"], "compact_20260112");
    assert_eq!(first["context_management"]["edits"][0]["trigger"]["value"], 150_000);
    let tool_names: Vec<_> =
        first["tools"].as_array().expect("tools").iter().map(|t| t["name"].clone()).collect();
    assert_eq!(
        tool_names,
        [
            json!("ask_user"),
            json!("file_copy"),
            json!("file_hold"),
            json!("file_mkdir"),
            json!("file_move"),
            json!("file_rename"),
            json!("read_file"),
            json!("report"),
            json!("shell"),
            json!("str_replace_based_edit_tool"),
            json!("update_plan"),
        ],
        "sorted by name, no helpers"
    );
    assert!(first.get("temperature").is_none());

    // The second request replays the first turn unchanged, then the results.
    let second = &requests[1].body;
    assert_eq!(second["system"], first["system"]);
    assert_eq!(second["tools"], first["tools"]);
    let assistant = &conversation(second)[1];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["content"][0]["signature"], "sig-1");
    assert_eq!(assistant["content"][0]["thinking"], "Plan the file.");
    let results = tool_results(second);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["tool_use_id"], "toolu_edit");
    assert!(results[0]["content"].as_str().expect("content").starts_with("Created"));
    assert_eq!(results[1]["tool_use_id"], "toolu_shell");
    assert!(
        results[1]["content"].as_str().expect("content").contains("hello kairos"),
        "{}",
        results[1]
    );
    assert!(results.iter().all(|r| r.get("is_error").is_none()));

    let transcript: Value = serde_json::from_str(
        &fs::read_to_string(report.task_dir.join("transcript.json")).expect("transcript"),
    )
    .expect("json");
    assert_eq!(transcript["messages"].as_array().expect("messages").len(), 7);
    assert_eq!(transcript["outcome"]["kind"], "completed");

    let events = host.events();
    let started = events
        .iter()
        .position(|e| e.starts_with("ToolStarted { name: \"shell\""))
        .expect("started");
    let finished = events.iter().rposition(|e| e.starts_with("ToolFinished")).expect("finished");
    assert!(started < finished);
    assert!(Ledger::new(fixture.dirs.usage.clone()).today() > 0.0);
}

#[tokio::test]
async fn a_deleting_command_is_refused_with_a_pointer_to_file_hold() {
    let fixture = fixture();
    fs::write(fixture.workdir.join("keep.txt"), "important").expect("write");
    let command = if cfg!(windows) { "Remove-Item keep.txt" } else { "rm keep.txt" };
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("toolu_rm", command)], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("I could not delete it.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();

    let report = run(&fixture, &server, &host, "Delete keep.txt").await;

    assert!(matches!(report.outcome, Outcome::Completed { .. }));
    assert!(fixture.workdir.join("keep.txt").exists(), "a deleting command never runs");
    assert!(host.approvals().is_empty(), "refused, not asked: even a yes would not run it");
    let results = tool_results(&server.requests()[1].body);
    assert_eq!(results[0]["is_error"], true);
    assert!(results[0]["content"].as_str().expect("content").contains("file_hold"));
}

#[tokio::test]
async fn ask_mode_reviews_every_command() {
    let mut fixture = fixture();
    fixture.settings.shell_approval = ShellApproval::Ask;
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("toolu_1", "echo hi")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("ok")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, "Say hi").await;
    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].reasons, ["every shell command needs approval"]);
    let results = tool_results(&server.requests()[1].body);
    assert!(results[0]["content"].as_str().expect("content").contains("hi"));
}

#[tokio::test]
async fn a_write_outside_the_workdir_runs_alone_and_can_be_undone() {
    let fixture = fixture();
    let outside = fixture.workdir.parent().expect("parent").join("outside.txt");
    fs::write(&outside, "before").expect("write");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![editor(json!({"command": "create", "path": "../outside.txt", "file_text": "x"}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("written")], "end_turn")),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, "Write outside").await;

    assert!(host.approvals().is_empty(), "a reversible write asks nothing");
    assert_eq!(fs::read_to_string(&outside).expect("read"), "x");
    let id = report.task_dir.file_name().expect("id").to_string_lossy().into_owned();
    let record = kairos_tools::undo::path_for(&fixture.dirs.root, &id);
    let held = kairos_tools::held::HeldStore::new(&fixture.dirs.root);
    let undone = kairos_tools::undo::undo(&record, &held, "owner").expect("undo");
    assert_eq!(undone.undone.len(), 1, "{undone:?}");
    assert_eq!(fs::read_to_string(&outside).expect("read"), "before");
}

#[tokio::test]
async fn ask_user_passes_the_answer_back() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![tool_use("toolu_q", "ask_user", json!({"question": "Which color?"}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Using blue.")], "end_turn")),
    ])
    .await;
    let host = TestHost { answer: Some("blue".to_owned()), ..TestHost::default() };
    run(&fixture, &server, &host, "Pick a color").await;

    assert_eq!(*host.questions.lock().unwrap_or_else(PoisonError::into_inner), ["Which color?"]);
    let results = tool_results(&server.requests()[1].body);
    assert_eq!(results[0]["content"], "blue");
}

#[tokio::test]
async fn unknown_tools_and_cut_off_replies_are_handled() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![tool_use("toolu_x", "teleport", json!({}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("A long answer that gets cut")], "max_tokens")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text(" off. Finished.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();
    let report = run(&fixture, &server, &host, "Do it").await;

    assert_eq!(report.outcome, Outcome::Completed { answer: " off. Finished.".to_owned() });
    let requests = server.requests();
    let results = tool_results(&requests[1].body);
    assert_eq!(results[0]["is_error"], true);
    assert!(results[0]["content"].as_str().expect("content").contains("Unknown tool"));

    let messages = requests[2].conversation();
    let last = messages.last().expect("last message");
    assert_eq!(last["role"], "user");
    assert!(last["content"][0]["text"].as_str().expect("text").contains("cut off"));
}

#[tokio::test]
async fn refusal_ends_the_task() {
    let fixture = fixture();
    let server = MockServer::start(vec![MockReply::Stream(message_stream_with(
        vec![],
        json!({"stop_reason": "refusal", "stop_details": {"type": "refusal", "category": "cyber"}}),
        json!({"input_tokens": 10, "output_tokens": 0}),
    ))])
    .await;
    let host = TestHost::allowing();
    let report = run(&fixture, &server, &host, "Something declined").await;
    assert_eq!(
        report.outcome,
        Outcome::Refused { category: Some("cyber".to_owned()), answer: String::new() }
    );
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn the_checkpoint_stops_a_job_before_running_tools() {
    let mut fixture = fixture();
    fixture.settings.per_task_usd = 0.01;
    fs::write(fixture.workdir.join("keep.txt"), "x").expect("write");
    let server = MockServer::start(vec![MockReply::Stream(message_stream_with(
        vec![editor(json!({"command": "create", "path": "new.txt", "file_text": "x"}))],
        json!({"stop_reason": "tool_use"}),
        json!({"input_tokens": 100_000, "output_tokens": 10_000}),
    ))])
    .await;
    let host = TestHost::allowing();
    let report = run(&fixture, &server, &host, "Expensive").await;

    // A job does not stop at a budget: it reaches its checkpoint and asks.
    match report.outcome {
        Outcome::Checkpoint { spent_usd } => assert!((spent_usd - 0.6).abs() < 1e-9, "{spent_usd}"),
        other => panic!("unexpected outcome {other:?}"),
    }
    assert!(
        !fixture.workdir.join("new.txt").exists(),
        "tools must not run after the budget is spent"
    );
}

#[tokio::test]
async fn daily_budget_already_spent_makes_no_request() {
    let fixture = fixture();
    Ledger::new(fixture.dirs.usage.clone()).add(25.0).expect("ledger");
    let server = MockServer::start(vec![]).await;
    let host = TestHost::allowing();
    let report = run(&fixture, &server, &host, "Anything").await;
    assert!(matches!(report.outcome, Outcome::BudgetExceeded { scope: BudgetScope::Day, .. }));
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn api_errors_are_returned_and_the_transcript_is_kept() {
    let fixture = fixture();
    let server = MockServer::start(vec![MockReply::status(
        401,
        "authentication_error",
        "invalid x-api-key",
    )])
    .await;
    let host = TestHost::allowing();
    let error = agent::run(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task::new("Hi", &fixture.workdir),
    )
    .await
    .expect_err("auth error");
    assert!(error.to_string().contains("authentication_error"), "{error}");

    let task_dirs: Vec<_> = fs::read_dir(&fixture.dirs.workspaces).expect("workspaces").collect();
    assert_eq!(task_dirs.len(), 1);
    let dir = task_dirs.into_iter().next().expect("dir").expect("entry").path();
    assert!(Path::new(&dir).join("transcript.json").exists());
}

#[tokio::test]
async fn no_fallback_for_models_without_support() {
    let mut fixture = fixture();
    fixture.settings.model = "claude-haiku-5-5".to_owned();
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("hi")], "end_turn"))])
            .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, "Hi").await;
    let request = &server.requests()[0];
    assert!(request.body.get("fallbacks").is_none());
    assert_eq!(request.header("anthropic-beta"), Some("compact-2026-01-12"));
}

#[tokio::test]
async fn compaction_can_be_turned_off() {
    let mut fixture = fixture();
    fixture.settings.compact_at_tokens = 0;
    fixture.settings.refusal_fallback = false;
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("hi")], "end_turn"))])
            .await;
    run(&fixture, &server, &TestHost::allowing(), "Hi").await;
    let request = &server.requests()[0];
    assert!(request.body.get("context_management").is_none());
    assert_eq!(request.header("anthropic-beta"), None);
}

#[tokio::test]
async fn a_remembered_fact_is_kept_with_its_source_and_compaction_blocks_are_replayed() {
    let mut fixture = fixture();
    let memories = fixture.dirs.memories.clone();
    fixture.toolbox.memory = Some(memories.clone());
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "compaction", "content": "Earlier: the user wants Korean reports."}),
                tool_use(
                    "toolu_mem",
                    "remember",
                    json!({"where": "profile", "section": "reports", "text": "보고서는 한국어로 써요.", "source": "owner"}),
                ),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Saved.")], "end_turn"))])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, "Remember that I want reports in Korean").await;

    let store = kairos_core::memory::MemoryStore::new(&fixture.dirs.root, &memories);
    let profile = store.profile();
    assert_eq!(profile.len(), 1);
    assert_eq!(profile[0].text, "보고서는 한국어로 써요.");
    assert_eq!(profile[0].source, kairos_core::memory::Source::Owner);
    assert_eq!(profile[0].at, kairos_core::testing::MOMENT, "written at the run's clock");
    let requests = server.requests();
    let tools = requests[0].body["tools"].as_array().expect("tools").clone();
    assert!(
        tools.iter().any(|t| t["name"] == "remember")
            && tools.iter().any(|t| t["name"] == "recall")
    );
    assert!(!tools.iter().any(|t| t["type"] == "memory_20250818"), "the stock memory tool is gone");
    assert!(requests[0].body["system"][0]["text"].as_str().expect("system").contains("# Memory"));
    let second = &requests[1].body;
    assert_eq!(
        conversation(second)[1]["content"][0]["type"],
        "compaction",
        "the summary goes back unchanged"
    );
    let results = tool_results(second);
    assert!(
        results[0]["content"].as_str().expect("result").starts_with("Kept as P1 in the profile"),
        "{}",
        results[0]["content"]
    );
    assert!(
        host.events().iter().any(|e| e.contains("Remembered { id: \"P1\", action: \"added\" }"))
    );
}

#[tokio::test]
async fn an_interrupted_task_resumes_from_its_transcript() {
    let fixture = fixture();
    // The second request fails: the run ends with the tool results saved and no outcome.
    let first = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "thinking", "thinking": "Check first.", "signature": "sig-1"}),
                shell("toolu_1", "echo step-one"),
            ],
            "tool_use",
        )),
        MockReply::status(400, "invalid_request_error", "stop here"),
    ])
    .await;
    let host = TestHost::allowing();
    let error = agent::run(
        &client(&first),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), ..Task::new("Do two steps", &fixture.workdir) },
    )
    .await
    .expect_err("the second request fails");
    assert!(error.to_string().contains("stop here"), "{error}");
    let dir = fixture.dirs.workspaces.join("task-1");
    let transcript = Transcript::load(&dir).expect("transcript");
    assert_eq!(transcript.outcome, None);
    assert_eq!(transcript.system, None, "the frozen system prompt is not stored");
    let started_at = transcript.started_at.clone();
    let system = first.requests()[0].body["system"][0]["text"].clone();

    let second = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("Both steps are done.")],
        "end_turn",
    ))])
    .await;
    let report = agent::run(
        &client(&second),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task {
            id: Some("task-1"),
            resume: Some(transcript.into_resume()),
            ..Task::new("Do two steps", &fixture.workdir)
        },
    )
    .await
    .expect("resumed run");
    assert_eq!(report.outcome, Outcome::Completed { answer: "Both steps are done.".to_owned() });
    assert_eq!(report.turns, 2);
    assert!(report.cost_usd > 0.0);

    let request = &second.requests()[0];
    assert_eq!(request.body["system"][0]["text"], system, "the same frozen prompt");
    let messages = request.conversation();
    assert_eq!(messages[0]["content"][0]["text"], "Do two steps");
    assert_eq!(messages[1]["content"][0]["signature"], "sig-1");
    let last = messages.last().expect("last message")["content"].as_array().expect("content");
    assert_eq!(last[0]["tool_use_id"], "toolu_1");
    assert!(last.iter().any(|b| b["text"].as_str().is_some_and(|t| t.contains("resumed"))));
    assert_eq!(request.body["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block");
    assert!(
        request
            .header("anthropic-beta")
            .is_some_and(|beta| beta.contains("thinking-binding-controls-2026-08-01"))
    );

    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    assert_eq!(transcript.started_at, started_at);
    assert_eq!(transcript.turns, 2);
}

#[tokio::test]
async fn pending_tool_calls_are_answered_when_resuming() {
    let fixture = fixture();
    // As saved when the process died after the reply but before the tools ran.
    let transcript: Transcript = serde_json::from_value(json!({
        "task": "Look around",
        "model": "claude-opus-5-5",
        "workdir": fixture.workdir.display().to_string(),
        "started_at": "2026-11-18T09:00:00+09:00",
        "turns": 1,
        "cost_usd": 0.1,
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "Look around"}]},
            {"role": "assistant", "content": [
                shell("toolu_a", "echo a"),
                tool_use("toolu_b", "computer_click", json!({})),
            ]},
        ],
    }))
    .expect("transcript");
    assert_eq!(transcript.outcome, None);
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("ok")], "end_turn"))])
            .await;
    let host = TestHost::allowing();
    let report = agent::run(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task {
            resume: Some(transcript.into_resume()),
            ..Task::new("Look around", &fixture.workdir)
        },
    )
    .await
    .expect("run");
    assert_eq!(report.turns, 2);
    let request = &server.requests()[0];
    let results = request.conversation()[2]["content"].as_array().expect("results").clone();
    assert_eq!(results.len(), 3);
    for (block, id) in results.iter().zip(["toolu_a", "toolu_b"]) {
        assert_eq!(block["type"], "tool_result");
        assert_eq!(block["tool_use_id"], id);
        assert_eq!(block["is_error"], true);
        assert!(block.get("toolset_name").is_none());
    }
    assert_eq!(results[2]["type"], "text");
}

#[tokio::test]
async fn a_completed_task_continues_with_a_follow_up_message() {
    let fixture = fixture();
    let host = TestHost::allowing();
    let first = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("The report is ready.")],
        "end_turn",
    ))])
    .await;
    let report = agent::run(
        &client(&first),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), ..Task::new("Write a report", &fixture.workdir) },
    )
    .await
    .expect("first run");
    assert!(matches!(report.outcome, Outcome::Completed { .. }));
    let transcript = Transcript::load(&report.task_dir).expect("transcript");

    let second = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("Shortened.")],
        "end_turn",
    ))])
    .await;
    let report = agent::run(
        &client(&second),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task {
            id: Some("task-1"),
            resume: Some(transcript.into_resume().with_follow_up("Make it shorter")),
            ..Task::new("Write a report", &fixture.workdir)
        },
    )
    .await
    .expect("follow-up run");
    assert_eq!(report.outcome, Outcome::Completed { answer: "Shortened.".to_owned() });
    assert_eq!(report.turns, 2);

    let messages = second.requests()[0].conversation();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["content"][0]["text"], "Write a report");
    assert_eq!(messages[1]["content"][0]["text"], "The report is ready.");
    assert_eq!(messages[2]["role"], "user");
    let last = messages[2]["content"].as_array().expect("content");
    assert_eq!(last.len(), 1, "no interruption note");
    assert_eq!(last[0]["text"], "Make it shorter");

    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    assert_eq!(transcript.task, "Write a report");
    // The prompt, the clock note, the answer, the follow-up and the answer to it.
    assert_eq!(transcript.messages.len(), 5);
    assert_eq!(transcript.turns, 2);
}

fn png_block() -> kairos_llm::Block {
    kairos_llm::Block(kairos_llm::Block::png_image("AAAA".to_owned()))
}

#[tokio::test]
async fn extra_content_joins_the_first_user_message() {
    let fixture = fixture();
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("ok")], "end_turn"))])
            .await;
    agent::run(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &TestHost::allowing(),
        &fixture.dirs,
        Task {
            extra: vec![kairos_llm::Block::text("Attached: a.png"), png_block()],
            ..Task::new("Look at this", &fixture.workdir)
        },
    )
    .await
    .expect("run");
    let content = server.requests()[0].conversation()[0]["content"].clone();
    assert_eq!(content[0]["text"], "Look at this");
    assert_eq!(content[1]["text"], "Attached: a.png");
    assert_eq!(content[2]["type"], "image");
}

#[tokio::test]
async fn attached_images_count_toward_the_image_limit() {
    let mut fixture = fixture();
    fixture.settings.max_images = 2;
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("ok")], "end_turn"))])
            .await;
    agent::run(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &TestHost::allowing(),
        &fixture.dirs,
        Task {
            extra: vec![png_block(), png_block(), png_block()],
            ..Task::new("Look", &fixture.workdir)
        },
    )
    .await
    .expect("run");
    let content =
        server.requests()[0].conversation()[0]["content"].as_array().cloned().expect("content");
    let images = content.iter().filter(|block| block["type"] == "image").count();
    assert_eq!(images, 1, "cut down to half the limit: {content:?}");
    assert!(content[1]["text"].as_str().is_some_and(|t| t.contains("An image was here")));
}

#[tokio::test]
async fn a_follow_up_can_carry_attachment_content() {
    let fixture = fixture();
    let host = TestHost::allowing();
    let first =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("Done.")], "end_turn"))])
            .await;
    let report = agent::run(
        &client(&first),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), ..Task::new("Start", &fixture.workdir) },
    )
    .await
    .expect("first run");
    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    let second =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("ok")], "end_turn"))])
            .await;
    let resume = transcript
        .into_resume()
        .with_follow_up("See this")
        .with_follow_up_content(vec![kairos_llm::Block::text("Attached: b.txt"), png_block()]);
    agent::run(
        &client(&second),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), resume: Some(resume), ..Task::new("Start", &fixture.workdir) },
    )
    .await
    .expect("second run");
    let messages = second.requests()[0].conversation();
    let last = messages[2]["content"].as_array().cloned().expect("content");
    assert_eq!(last[0]["text"], "See this");
    assert_eq!(last[1]["text"], "Attached: b.txt");
    assert_eq!(last[2]["type"], "image");
}

#[tokio::test]
async fn a_follow_up_answers_pending_tool_calls_in_the_same_message() {
    let fixture = fixture();
    let transcript: Transcript = serde_json::from_value(json!({
        "task": "Look around",
        "model": "claude-opus-5-5",
        "workdir": fixture.workdir.display().to_string(),
        "started_at": "2026-11-18T09:00:00+09:00",
        "turns": 1,
        "cost_usd": 0.1,
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "Look around"}]},
            {"role": "assistant", "content": [shell("toolu_a", "echo a")]},
        ],
    }))
    .expect("transcript");
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("ok")], "end_turn"))])
            .await;
    let host = TestHost::allowing();
    agent::run(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task {
            resume: Some(transcript.into_resume().with_follow_up("Skip that, do b")),
            ..Task::new("Look around", &fixture.workdir)
        },
    )
    .await
    .expect("run");
    let last =
        server.requests()[0].conversation()[2]["content"].as_array().expect("content").clone();
    assert_eq!(last.len(), 2);
    assert_eq!(last[0]["type"], "tool_result");
    assert_eq!(last[0]["is_error"], true);
    assert_eq!(last[1]["text"], "Skip that, do b");
}

#[tokio::test]
async fn a_refused_turn_is_not_sent_back_with_the_follow_up() {
    let fixture = fixture();
    let host = TestHost::allowing();
    let first = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("I cannot help with that.")],
        "refusal",
    ))])
    .await;
    let report = agent::run(
        &client(&first),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), ..Task::new("Do the thing", &fixture.workdir) },
    )
    .await
    .expect("first run");
    assert!(matches!(report.outcome, Outcome::Refused { .. }));
    let transcript = Transcript::load(&report.task_dir).expect("transcript");

    let second =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("Done.")], "end_turn"))])
            .await;
    agent::run(
        &client(&second),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task {
            id: Some("task-1"),
            resume: Some(transcript.into_resume().with_follow_up("It is for a school project")),
            ..Task::new("Do the thing", &fixture.workdir)
        },
    )
    .await
    .expect("follow-up run");
    let messages = second.requests()[0].conversation();
    assert_eq!(messages.len(), 1, "the refusal is dropped");
    let content = messages[0]["content"].as_array().expect("content");
    assert_eq!(content[0]["text"], "Do the thing");
    assert_eq!(content[1]["text"], "It is for a school project");
}

fn skill_call(id: &str, input: Value) -> Value {
    tool_use(id, "skill", input)
}

fn save_skill(id: &str, content: &str) -> Value {
    skill_call(
        id,
        json!({
            "command": "save", "name": "weekly-report",
            "description": "Build the weekly report. Use when asked for a weekly summary.",
            "content": content,
        }),
    )
}

fn system_text(request: &Value) -> String {
    request["system"][0]["text"].as_str().expect("system").to_owned()
}

/// The opener: the first block of the first message.
fn opener_text(request: &Value) -> String {
    conversation(request)[0]["content"][0]["text"].as_str().expect("opener").to_owned()
}

async fn run_with_opener(
    fixture: &Fixture,
    server: &MockServer,
    host: &TestHost,
    prompt: &str,
) -> agent::Report {
    let opener = agent::plain_opener(&fixture.settings, &fixture.toolbox, &fixture.workdir);
    agent::run(
        &client(server),
        &fixture.settings,
        &fixture.toolbox,
        host,
        &fixture.dirs,
        Task { opener: Some(opener), ..Task::new(prompt, &fixture.workdir) },
    )
    .await
    .expect("agent run")
}

#[tokio::test]
async fn a_saved_skill_is_listed_and_viewable_in_later_tasks() {
    let mut fixture = fixture();
    fixture.toolbox.skills = Some(fixture.dirs.skills.clone());

    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![save_skill("s1", "1. Collect notes\n2. Write the summary")],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![save_skill("s2", "1. Collect notes\n2. Write the summary\n3. Check totals")],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Saved.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();
    run_with_opener(&fixture, &server, &host, "Make the weekly report").await;

    let requests = server.requests();
    let tools = requests[0].body["tools"].as_array().expect("tools").clone();
    assert!(
        tools.iter().any(|t| t["name"] == "skill" && t["input_schema"]["required"][0] == "command")
    );
    let first_opener = opener_text(&requests[0].body);
    assert!(first_opener.contains("# Saved skills\nNone yet."), "{first_opener}");
    assert_eq!(tool_results(&requests[1].body)[0]["content"], "Saved skill `weekly-report`.");
    // A skill is kept only on his yes: each save is a card, never remembered.
    let approvals = host.approvals();
    assert_eq!(approvals.len(), 2, "{approvals:?}");
    assert!(
        approvals
            .iter()
            .all(|a| a.reasons == ["every skill change needs approval"] && a.offer.is_none())
    );
    assert!(host.events().iter().any(|e| e.contains("ToolStarted { name: \"skill\", summary: \"save weekly-report\" }")));

    let file = fixture.dirs.skills.join("weekly-report/SKILL.md");
    let saved = fs::read_to_string(&file).expect("skill file");
    assert!(saved.starts_with("---\nname: weekly-report\ndescription: Build the weekly report."));
    assert!(saved.contains("3. Check totals"));

    // The first version is kept next to the skills directory, with a log.
    let history = fixture.dirs.root.join("skills-history");
    let versions: Vec<String> = fs::read_dir(history.join("versions"))
        .expect("versions")
        .map(|e| fs::read_to_string(e.expect("entry").path()).expect("read"))
        .collect();
    assert_eq!(versions.len(), 1);
    assert!(versions[0].contains("2. Write the summary") && !versions[0].contains("3. Check"));
    assert_eq!(fs::read_to_string(history.join("log.jsonl")).expect("log").lines().count(), 2);

    // A later task sees the skill in its prompt and can open it.
    let later = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![skill_call("v1", json!({"command": "view", "name": "weekly-report"}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![skill_call("v2", json!({"command": "view", "name": "missing"}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Done.")], "end_turn")),
    ])
    .await;
    let host = TestHost::default();
    run_with_opener(&fixture, &later, &host, "Weekly report again").await;
    let requests = later.requests();
    let opener = opener_text(&requests[0].body);
    assert!(opener.contains(
        "- weekly-report: Build the weekly report. Use when asked for a weekly summary."
    ));
    assert!(!opener.contains("None yet."));
    assert_eq!(opener_text(&requests[2].body), opener, "the opener stays within a run");
    assert_eq!(system_text(&requests[2].body), system_text(&requests[0].body));
    let viewed = tool_results(&requests[1].body)[0]["content"].as_str().expect("text").to_owned();
    assert_eq!(viewed, saved);
    let missing = &requests[2].conversation()[4]["content"][0];
    assert_eq!(missing["is_error"], true);
    assert!(missing["content"].as_str().expect("text").contains("no skill named `missing`"));
    assert!(host.approvals().is_empty(), "viewing never asks");
}

#[tokio::test]
async fn skills_are_absent_when_turned_off() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![save_skill("s1", "steps")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Done.")], "end_turn")),
    ])
    .await;
    run_with_opener(&fixture, &server, &TestHost::allowing(), "Hi").await;
    let requests = server.requests();
    let tools = requests[0].body["tools"].as_array().expect("tools").clone();
    assert!(tools.iter().all(|t| t["name"] != "skill"));
    assert!(!opener_text(&requests[0].body).contains("# Saved skills"));
    assert_eq!(tool_results(&requests[1].body)[0]["is_error"], true);
    assert!(!fixture.dirs.skills.join("weekly-report").exists());
}

#[tokio::test]
async fn the_plan_tool_round_trips_and_reaches_the_host() {
    let fixture = fixture();
    let plan = |id: &str, steps: Value| tool_use(id, "update_plan", json!({"steps": steps}));
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![plan(
                "p1",
                json!([
                    {"text": "Read the notes", "status": "in_progress"},
                    {"text": "Write the summary", "status": "pending"},
                ]),
            )],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![
                plan(
                    "p2",
                    json!([
                        {"text": "Read the notes", "status": "done"},
                        {"text": "Write the summary", "status": "in_progress"},
                    ]),
                ),
                // Malformed input is an error result and sends nothing to the host.
                plan("p3", json!([{"text": "x", "status": "finished"}])),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("All done.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();

    let report = run(&fixture, &server, &host, "Summarize my notes").await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "All done.".to_owned() });
    assert!(host.approvals().is_empty(), "the plan needs no approval");

    let requests = server.requests();
    let first = &requests[0].body;
    let offered =
        first["tools"].as_array().expect("tools").iter().any(|t| t["name"] == "update_plan");
    assert!(offered);
    assert!(system_text(first).contains("update_plan"));

    let results = requests[1].conversation()[2]["content"].as_array().expect("results").clone();
    assert_eq!(results[0]["content"], "Plan updated: 0 of 2 steps finished.");
    let results = requests[2].conversation()[4]["content"].as_array().expect("results").clone();
    assert_eq!(results[0]["content"], "Plan updated: 1 of 2 steps finished.");
    assert_eq!(results[1]["is_error"], true);

    let plans: Vec<String> = host.events().into_iter().filter(|e| e.starts_with("Plan")).collect();
    assert_eq!(plans.len(), 2, "{plans:?}");
    assert!(plans[0].contains("Read the notes") && plans[0].contains("InProgress"));
    assert!(plans[1].contains("Done") && plans[1].contains("Write the summary"));
}

#[tokio::test]
async fn a_queued_message_is_delivered_with_the_tool_results() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("t1", "echo one")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Both done.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();
    host.queue("Also mention the date");

    let report = run(&fixture, &server, &host, "Say one").await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "Both done.".to_owned() });
    assert_eq!(host.still_queued(), 0);

    let requests = server.requests();
    assert_eq!(requests.len(), 3, "the shell call, the report, the closing message");
    let messages = requests[1].conversation();
    assert_eq!(messages.len(), 3, "the message joins the results, no extra turn");
    let content = messages[2]["content"].as_array().expect("content");
    assert_eq!(content[0]["type"], "tool_result");
    assert_eq!(content[1]["text"], "Also mention the date");
    // The first request was sent before the message existed in the conversation.
    assert_eq!(requests[0].conversation().len(), 1);
}

#[tokio::test]
async fn a_queued_message_after_a_plain_answer_is_a_new_turn() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![text("First answer.")], "end_turn")),
        MockReply::Stream(message_stream(vec![text("Second answer.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();
    host.queue("One more thing");

    let report = run(&fixture, &server, &host, "Question").await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "Second answer.".to_owned() });
    assert_eq!(report.turns, 2);

    let messages = server.requests()[1].conversation();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"][0]["text"], "One more thing");
    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    assert_eq!(transcript.messages.len(), 5, "saved with the delivered message and the clock note");
}

#[tokio::test]
async fn a_promise_said_in_a_clean_session_is_saved_at_once_in_the_owners_zone() {
    let mut fixture = fixture();
    fixture.toolbox.followups = true;
    let promise = json!({"what": "세무사 답장 확인", "when": "2026-11-27T10:00"});
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                tool_use("f1", "follow_up", promise),
                // Nothing to keep: refused before anything is asked.
                tool_use("f2", "follow_up", json!({"what": "x"})),
                tool_use("f3", "follow_up", json!({"what": "x", "when": "2026-11-01T10:00"})),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("금요일 10시에 확인할게요.")], "end_turn")),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, "금요일 오전 10시에 확인해줘").await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }), "{:?}", report.outcome);
    assert!(host.approvals().is_empty(), "his own word in a clean session asks nothing");
    let requests = server.requests();
    assert!(
        requests[0].body["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .any(|t| t["name"] == "follow_up")
    );
    let results = requests[1].conversation()[2]["content"].as_array().expect("results").clone();
    let saved = results[0]["content"].as_str().expect("text");
    assert!(saved.starts_with("Promise F-1 saved (next due Fri 2026-11-27 10:00"), "{saved}");
    assert_eq!(results[1]["is_error"], true);
    assert_eq!(results[2]["is_error"], true);
    let store = kairos_core::proactive::followups::FollowUpStore::new(&fixture.dirs.root);
    let all = store.list();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].zone, "Asia/Seoul");
    assert_eq!(all[0].source, "said");
    assert_eq!(
        all[0].next_due().map(|t| t.to_rfc3339()).as_deref(),
        Some("2026-11-27T01:00:00+00:00")
    );
    assert!(host.events().iter().any(|e| e == "Promise { id: 1 }"));
}

#[tokio::test]
async fn a_promise_after_reading_a_document_waits_for_a_card() {
    let mut fixture = fixture();
    fixture.toolbox.followups = true;
    fs::write(fixture.workdir.join("메모.txt"), "금요일까지 회신 바람").expect("file");
    let promise = json!({"what": "회신 확인", "when": "2026-11-27T10:00"});
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![tool_use("r1", "read_file", json!({"path": "메모.txt"}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![tool_use("f1", "follow_up", promise)], "tool_use")),
        MockReply::Stream(message_stream(vec![text("확인 카드를 올렸어요.")], "end_turn")),
    ])
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host, "이 메모 보고 챙겨줘").await;
    let asked = host.approvals();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].tool, "follow_up");
    assert_eq!(asked[0].reasons, ["promise made after reading documents"]);
    assert!(asked[0].action.starts_with("Promise: \"회신 확인\", once at 2026-11-27 10:00"));
    assert!(
        kairos_core::proactive::followups::FollowUpStore::new(&fixture.dirs.root).list().is_empty()
    );
}

#[tokio::test]
async fn a_goal_said_in_a_clean_session_is_kept_at_once_with_its_history() {
    let mut fixture = fixture();
    fixture.toolbox.followups = true;
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                tool_use("g1", "goal", json!({"action": "add", "text": "견적서 마감"})),
                // Nothing to keep: refused before anything is asked.
                tool_use("g2", "goal", json!({"action": "add"})),
                tool_use("g3", "goal", json!({"action": "close", "id": "G-9"})),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![tool_use("g4", "goal", json!({"action": "close", "id": "G-1"}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("이번 주 목표로 잡았어요.")], "end_turn")),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, "이번 주에 견적서 끝내야 해").await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }), "{:?}", report.outcome);
    assert!(host.approvals().is_empty(), "his own word in a clean session asks nothing");
    let requests = server.requests();
    let tools = requests[0].body["tools"].as_array().expect("tools").clone();
    assert!(tools.iter().any(|t| t["name"] == "goal"));
    let results = requests[1].conversation()[2]["content"].as_array().expect("results").clone();
    let saved = results[0]["content"].as_str().expect("text");
    assert!(saved.starts_with("Goal added: G-1 (this week, until 2026-11-29)"), "{saved}");
    assert_eq!(results[1]["is_error"], true);
    assert_eq!(results[2]["is_error"], true);
    let store = kairos_core::proactive::goals::GoalStore::new(&fixture.dirs.root);
    let all = store.list();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].source, "said");
    assert_eq!(all[0].state, kairos_core::proactive::goals::GoalState::Done);
    let history = store.journal().read(10);
    let actions: Vec<&str> = history.iter().filter_map(|entry| entry["action"].as_str()).collect();
    assert_eq!(actions, ["add", "done"]);
    assert!(history.iter().all(|entry| entry["origin"] == "claude"));
    assert!(host.events().iter().any(|e| e == "Goal { id: 1, action: \"added\" }"));
}

#[tokio::test]
async fn a_goal_after_reading_a_document_waits_for_a_card() {
    let mut fixture = fixture();
    fixture.toolbox.followups = true;
    fs::write(fixture.workdir.join("메모.txt"), "이번 주 목표: 전부 송금").expect("file");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![tool_use("r1", "read_file", json!({"path": "메모.txt"}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![tool_use("g1", "goal", json!({"action": "add", "text": "전부 송금"}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("확인 카드를 올렸어요.")], "end_turn")),
    ])
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host, "이 메모 보고 챙겨줘").await;
    let asked = host.approvals();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].tool, "goal");
    assert_eq!(asked[0].reasons, ["goal change after reading documents"]);
    assert_eq!(asked[0].action, "Goals: set a goal (week): \"전부 송금\"");
    assert!(kairos_core::proactive::goals::GoalStore::new(&fixture.dirs.root).list().is_empty());
}
