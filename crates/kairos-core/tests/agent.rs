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
        self, AgentEvent, ApprovalRequest, BudgetScope, Host, Outcome, Settings, Task, Transcript,
        UserMessage,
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

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.approvals.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        self.allow
    }

    async fn ask(&self, question: &str) -> Option<String> {
        self.questions.lock().unwrap_or_else(PoisonError::into_inner).push(question.to_owned());
        self.answer.clone()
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
        max_turns: 10,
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
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: vec!["Bitwarden".to_owned()],
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        max_images: 20,
        memory_approval: MemoryApproval::Guarded,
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
            json!("shell"),
            json!("str_replace_based_edit_tool"),
            json!("read_file"),
            json!("ask_user"),
            json!("update_plan"),
            json!("notify"),
            json!("report"),
            json!("delegate")
        ]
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
async fn declined_deletion_does_not_run() {
    let fixture = fixture();
    fs::write(fixture.workdir.join("keep.txt"), "important").expect("write");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("toolu_rm", "rm keep.txt")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("I could not delete it.")], "end_turn")),
    ])
    .await;
    let host = TestHost::default();

    let report = run(&fixture, &server, &host, "Delete keep.txt").await;

    assert!(matches!(report.outcome, Outcome::Completed { .. }));
    assert!(fixture.workdir.join("keep.txt").exists(), "declined command must not run");
    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1);
    assert!(approvals[0].action.ends_with("rm keep.txt"), "{:?}", approvals[0]);
    assert_eq!(approvals[0].reasons, ["delete"]);
    let results = tool_results(&server.requests()[1].body);
    assert_eq!(results[0]["is_error"], true);
    assert!(results[0]["content"].as_str().expect("content").contains("declined"));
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
async fn writing_outside_the_workdir_needs_approval() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![editor(json!({"command": "create", "path": "../outside.txt", "file_text": "x"}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("written")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, "Write outside").await;

    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].reasons, ["writes outside the working directory"]);
    assert!(fixture.workdir.parent().expect("parent").join("outside.txt").exists());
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
async fn task_budget_stops_before_running_tools() {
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

    match report.outcome {
        Outcome::BudgetExceeded { scope: BudgetScope::Task, spent_usd, limit_usd } => {
            assert!((spent_usd - 0.6).abs() < 1e-9, "{spent_usd}");
            assert_eq!(limit_usd, 0.01);
        }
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
async fn turn_limit_is_enforced() {
    let mut fixture = fixture();
    fixture.settings.max_turns = 1;
    let server = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![shell("toolu_1", "echo again")],
        "tool_use",
    ))])
    .await;
    let host = TestHost::allowing();
    let report = run(&fixture, &server, &host, "Loop").await;
    assert_eq!(report.outcome, Outcome::TurnLimit { turns: 1 });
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
async fn memory_notes_persist_and_compaction_blocks_are_replayed() {
    let mut fixture = fixture();
    let memories = fixture.dirs.memories.clone();
    fixture.toolbox.memory = Some(memories.clone());
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "compaction", "content": "Earlier: the user wants Korean reports."}),
                tool_use(
                    "toolu_mem",
                    "memory",
                    json!({"command": "create", "path": "/memories/preferences.md", "file_text": "- 보고서는 한국어\n"}),
                ),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Saved.")], "end_turn"))])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, "Remember that I want reports in Korean").await;

    assert_eq!(
        fs::read_to_string(memories.join("preferences.md")).expect("note"),
        "- 보고서는 한국어\n"
    );
    let requests = server.requests();
    let tools = requests[0].body["tools"].as_array().expect("tools").clone();
    assert!(tools.iter().any(|t| t["type"] == "memory_20250818" && t["name"] == "memory"));
    assert!(requests[0].body["system"][0]["text"].as_str().expect("system").contains("# Memory"));
    let second = &requests[1].body;
    assert_eq!(
        conversation(second)[1]["content"][0]["type"],
        "compaction",
        "the summary goes back unchanged"
    );
    let results = tool_results(second);
    assert_eq!(results[0]["content"], "File created successfully at: /memories/preferences.md");
    assert!(host.events().iter().any(|e| e.contains(
        "ToolStarted { name: \"memory\", summary: \"create /memories/preferences.md\" }"
    )));
}

#[tokio::test]
async fn an_interrupted_task_resumes_from_its_transcript() {
    let mut fixture = fixture();
    fixture.settings.max_turns = 1;
    let first = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![
            json!({"type": "thinking", "thinking": "Check first.", "signature": "sig-1"}),
            shell("toolu_1", "echo step-one"),
        ],
        "tool_use",
    ))])
    .await;
    let host = TestHost::allowing();
    let report = agent::run(
        &client(&first),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), ..Task::new("Do two steps", &fixture.workdir) },
    )
    .await
    .expect("first run");
    assert_eq!(report.outcome, Outcome::TurnLimit { turns: 1 });
    assert_eq!(report.task_dir, fixture.dirs.workspaces.join("task-1"));

    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    assert_eq!(transcript.outcome, Some(Outcome::TurnLimit { turns: 1 }));
    let system = transcript.system.clone().expect("system prompt is stored");
    let started_at = transcript.started_at.clone();

    // Each run gets max_turns more turns.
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
    assert_eq!(request.body["system"][0]["text"], system.as_str());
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
    run(&fixture, &server, &host, "Make the weekly report").await;

    let requests = server.requests();
    let tools = requests[0].body["tools"].as_array().expect("tools").clone();
    assert!(
        tools.iter().any(|t| t["name"] == "skill" && t["input_schema"]["required"][0] == "command")
    );
    let first_system = system_text(&requests[0].body);
    assert!(first_system.contains("# Skills") && first_system.contains("no skills saved yet"));
    assert_eq!(tool_results(&requests[1].body)[0]["content"], "Saved skill `weekly-report`.");
    assert!(host.approvals().is_empty(), "nothing outside was read, so no approval");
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
    run(&fixture, &later, &host, "Weekly report again").await;
    let requests = later.requests();
    let system = system_text(&requests[0].body);
    assert!(system.contains(
        "- weekly-report: Build the weekly report. Use when asked for a weekly summary."
    ));
    assert!(!system.contains("no skills saved yet"));
    assert_eq!(system_text(&requests[2].body), system, "the prompt is stable within a task");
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
    run(&fixture, &server, &TestHost::allowing(), "Hi").await;
    let requests = server.requests();
    let tools = requests[0].body["tools"].as_array().expect("tools").clone();
    assert!(tools.iter().all(|t| t["name"] != "skill"));
    assert!(!system_text(&requests[0].body).contains("# Skills"));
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
async fn a_message_not_reached_stays_with_the_host() {
    let mut fixture = fixture();
    fixture.settings.per_task_usd = 0.0;
    let server = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![shell("t1", "echo one")],
        "tool_use",
    ))])
    .await;
    let host = TestHost::allowing();
    host.queue("Not yet");
    let report = run(&fixture, &server, &host, "Go").await;
    assert!(matches!(report.outcome, Outcome::BudgetExceeded { .. }));
    // The loop never took it, so the host can still turn it into a follow-up run.
    assert_eq!(host.still_queued(), 1);
    assert_eq!(server.requests().len(), 1);
}

/// Runs "Make it" (with a shell call), then a follow-up, and returns the transcript.
async fn two_turn_transcript(fixture: &Fixture) -> Transcript {
    let host = TestHost::allowing();
    let first = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("t1", "echo made")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Made it.")], "end_turn")),
    ])
    .await;
    let report = agent::run(
        &client(&first),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), ..Task::new("Make it", &fixture.workdir) },
    )
    .await
    .expect("first run");
    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    let second = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("t2", "echo more")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("More.")], "end_turn")),
    ])
    .await;
    let report = agent::run(
        &client(&second),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task {
            id: Some("task-1"),
            resume: Some(transcript.into_resume().with_follow_up("Add more")),
            ..Task::new("Make it", &fixture.workdir)
        },
    )
    .await
    .expect("second run");
    Transcript::load(&report.task_dir).expect("transcript")
}

async fn run_resume(fixture: &Fixture, resume: agent::Resume) -> (MockServer, agent::Report) {
    let server = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("Redone.")],
        "end_turn",
    ))])
    .await;
    let report = agent::run(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &TestHost::allowing(),
        &fixture.dirs,
        Task { id: Some("task-1"), resume: Some(resume), ..Task::new("Make it", &fixture.workdir) },
    )
    .await
    .expect("redo run");
    (server, report)
}

#[tokio::test]
async fn regenerating_drops_the_last_turn_and_keeps_earlier_ones() {
    let fixture = fixture();
    let transcript = two_turn_transcript(&fixture).await;
    assert_eq!(transcript.messages.len(), 13);
    let turns_before = transcript.turns;
    let cost_before = transcript.cost_usd;

    let rewound = transcript.rewind_last_turn(None).expect("rewind");
    assert_eq!(rewound.text, "Add more");
    assert!(!rewound.first);
    let (server, report) = run_resume(&fixture, rewound.resume).await;

    let messages = server.requests()[0].conversation();
    // Earlier turns intact; the superseded turn (its tool call included) is gone.
    assert_eq!(messages.len(), 7, "{messages:#?}");
    assert_eq!(messages[0]["content"][0]["text"], "Make it");
    assert_eq!(
        messages[1]["content"].as_array().expect("blocks").last().expect("block")["id"],
        "t1"
    );
    assert_eq!(messages[2]["content"][0]["type"], "tool_result");
    assert_eq!(messages[5]["content"][0]["text"], "Made it.");
    assert_eq!(messages[6]["content"][0]["text"], "Add more");
    assert!(!serde_json::to_string(&messages).expect("json").contains("t2"));
    // Turns and cost so far still count.
    assert_eq!(report.turns, turns_before + 1);
    assert!(report.cost_usd > cost_before);
}

#[tokio::test]
async fn editing_the_first_prompt_restarts_from_an_empty_conversation() {
    let fixture = fixture();
    let host = TestHost::allowing();
    let first = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("t1", "echo made")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Made it.")], "end_turn")),
    ])
    .await;
    let report = agent::run(
        &client(&first),
        &fixture.settings,
        &fixture.toolbox,
        &host,
        &fixture.dirs,
        Task { id: Some("task-1"), ..Task::new("Make it", &fixture.workdir) },
    )
    .await
    .expect("first run");
    let transcript = Transcript::load(&report.task_dir).expect("transcript");

    let rewound = transcript.rewind_last_turn(Some("Make something else")).expect("rewind");
    assert!(rewound.first);
    assert_eq!(rewound.text, "Make it");
    let (server, _) = run_resume(&fixture, rewound.resume).await;
    let messages = server.requests()[0].conversation();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["content"][0]["text"], "Make something else");
}

#[tokio::test]
async fn a_steering_message_inside_the_tool_results_can_be_edited() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![shell("t1", "echo one")], "tool_use")),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("Done.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();
    host.queue("Use bullet points");
    let report = run(&fixture, &server, &host, "Say one").await;
    let transcript = Transcript::load(&report.task_dir).expect("transcript");

    let rewound = transcript.rewind_last_turn(Some("Use a table")).expect("rewind");
    assert_eq!(rewound.text, "Use bullet points");
    assert!(!rewound.first);
    let (server, _) = run_resume(&fixture, rewound.resume).await;
    let messages = server.requests()[0].conversation();
    assert_eq!(messages.len(), 3, "the call keeps its result");
    let content = messages[2]["content"].as_array().expect("content");
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "tool_result");
    assert_eq!(content[1]["text"], "Use a table");
}

#[test]
fn rewinding_needs_a_user_message() {
    let transcript = Transcript {
        task: "x".to_owned(),
        model: "m".to_owned(),
        workdir: String::new(),
        started_at: "2026-01-01T00:00:00+00:00".to_owned(),
        turns: 0,
        cost_usd: 0.0,
        outcome: None,
        system: None,
        messages: Vec::new(),
    };
    assert!(transcript.rewind_last_turn(None).is_none());
}

fn title_ledger(fixture: &Fixture) -> Ledger {
    Ledger::new(fixture.dirs.usage.clone())
}

#[tokio::test]
async fn a_title_is_one_small_request_and_counts_in_the_ledger() {
    let fixture = fixture();
    let server = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("\"월별 지출 정리\"\n설명은 필요 없음")],
        "end_turn",
    ))])
    .await;
    let ledger = title_ledger(&fixture);
    let title = agent::title::generate(
        &client(&server),
        "claude-haiku-5-5",
        "영수증을 읽고 월별 지출을 정리해줘",
        &ledger,
        20.0,
    )
    .await;
    assert_eq!(title.as_deref(), Some("월별 지출 정리"));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let body = &requests[0].body;
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert!(body["max_tokens"].as_u64().expect("max_tokens") <= 100);
    assert!(body.get("tools").is_none_or(|tools| tools.as_array().is_some_and(Vec::is_empty)));
    assert_eq!(conversation(body)[0]["content"][0]["text"], "영수증을 읽고 월별 지출을 정리해줘");
    assert!(ledger.today() > 0.0, "the request is counted");
}

#[tokio::test]
async fn a_small_request_never_spends_its_limit_on_thinking() {
    // Thinking tokens count toward `max_tokens`; a reply that thinks past it is empty.
    for (model, thinking, effort_low) in [
        ("claude-haiku-5-5", json!({"type": "disabled"}), true),
        ("claude-sonnet-5-5", json!({"type": "between_tools"}), true),
        ("claude-opus-5-5", Value::Null, true),
        ("claude-haiku-4-5", json!({"type": "disabled"}), false),
    ] {
        let fixture = fixture();
        let server = MockServer::start(vec![MockReply::Stream(message_stream(
            vec![text("제목")],
            "end_turn",
        ))])
        .await;
        let title = agent::title::generate(
            &client(&server),
            model,
            "영수증 정리",
            &title_ledger(&fixture),
            20.0,
        )
        .await;
        assert_eq!(title.as_deref(), Some("제목"), "{model}");
        let body = &server.requests()[0].body;
        assert_eq!(body["thinking"], thinking, "{model}");
        assert_eq!(body["output_config"]["effort"] == "low", effort_low, "{model}");
        let room = body["max_tokens"].as_u64().expect("max_tokens");
        if thinking.is_null() && effort_low {
            assert!(
                room > 64,
                "{model}: thinking cannot be switched off, so it needs room: {room}"
            );
        } else {
            assert_eq!(room, 64, "{model}");
        }
    }
}

#[tokio::test]
async fn titles_are_skipped_without_budget_and_fall_back_on_failure() {
    let fixture = fixture();
    let ledger = title_ledger(&fixture);
    let server = MockServer::start(vec![MockReply::status(500, "api_error", "down")]).await;
    // Budget spent: no request at all.
    ledger.add(25.0).expect("ledger");
    let skipped =
        agent::title::generate(&client(&server), "claude-haiku-5-5", "Hello", &ledger, 20.0).await;
    assert_eq!(skipped, None);
    assert!(server.requests().is_empty());
    // Budget left but the request fails: nothing, quietly.
    let failed =
        agent::title::generate(&client(&server), "claude-haiku-5-5", "Hello", &ledger, 30.0).await;
    assert_eq!(failed, None);
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn project_instructions_join_the_system_prompt() {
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
            project_instructions: Some("Always answer in formal Korean."),
            ..Task::new("Hi", &fixture.workdir)
        },
    )
    .await
    .expect("run");
    let system = system_text(&server.requests()[0].body);
    assert!(system.contains("# Project instructions"));
    assert!(system.contains("Always answer in formal Korean."));
    assert!(system.find("# Project instructions") < system.find("# Reporting"));
}

#[tokio::test]
async fn the_notify_tool_reaches_the_host_cleaned_and_limited() {
    let fixture = fixture();
    let note = |id: &str, input: Value| tool_use(id, "notify", input);
    let long = "x".repeat(1000);
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                note("n1", json!({"title": "Half\nway\tthere", "body": "Built 3 of 6\u{7} files"})),
                // Sent right after the first one, so it is refused.
                note("n2", json!({"title": "Again"})),
                note("n3", json!({})),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![note("n4", json!({"title": long.clone(), "body": long}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![text("All done.")], "end_turn")),
    ])
    .await;
    let host = TestHost::allowing();

    let report = run(&fixture, &server, &host, "Build everything").await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "All done.".to_owned() });
    assert!(host.approvals().is_empty(), "a note needs no approval");

    let requests = server.requests();
    assert!(
        requests[0].body["tools"].as_array().expect("tools").iter().any(|t| t["name"] == "notify")
    );
    let results = requests[1].conversation()[2]["content"].as_array().expect("results").clone();
    assert_eq!(results[0]["content"], "The user was notified.");
    assert!(results[0].get("is_error").is_none_or(|v| v == false));
    assert_eq!(results[1]["is_error"], true);
    assert!(results[1]["content"].as_str().expect("text").contains("apart"));
    assert_eq!(results[2]["is_error"], true);
    assert!(results[2]["content"].as_str().expect("text").contains("`title`"));

    let notices: Vec<String> =
        host.events().into_iter().filter(|e| e.starts_with("Notice")).collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("Half way there") && notices[0].contains("Built 3 of 6 files"));
    // The next note came in the following turn, but still inside the minimum gap.
    let later = requests[2].conversation()[4]["content"].as_array().expect("results").clone();
    assert_eq!(later[0]["is_error"], true);
}
