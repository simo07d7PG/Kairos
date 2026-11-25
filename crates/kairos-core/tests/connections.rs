//! Connected tools in the agent loop: searching instead of listing when there
//! are many, tasks keeping the tools they started with, and the WSL tool.

use std::{
    fs,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use kairos_core::{
    Config, DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Host, Outcome, Settings, Task},
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    connections::Connections,
    testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, RecordedRequest, message_stream},
};
use kairos_tools::{
    mcp::{ServerSpec, vault::MemoryVault},
    testing::serve_fake,
    wsl::Wsl,
};
use serde_json::{Value, json};

#[derive(Default)]
struct TestHost {
    allow: bool,
    approvals: Mutex<Vec<ApprovalRequest>>,
    /// Called when a tool starts.
    on_tool: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Host for TestHost {
    fn event(&self, event: AgentEvent<'_>) {
        if matches!(event, AgentEvent::ToolStarted { .. })
            && let Some(hook) = self.on_tool.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
        {
            hook();
        }
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.approvals.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        self.allow
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
    }
}

fn settings(model: &str) -> Settings {
    Settings {
        model: model.to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        max_turns: 10,
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete, ApprovalCategory::Send],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::Auto,
        mcp_timeout: Duration::from_secs(30),
        compact_at_tokens: 0,
        max_images: 20,
        memory_approval: MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn client(server: &MockServer) -> Client {
    let options = ClientOptions {
        base_url: server.base_url.clone(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    Client::new("test-key", options).expect("client")
}

struct Setup {
    _temp: tempfile::TempDir,
    workdir: std::path::PathBuf,
    dirs: DataDirs,
}

fn setup() -> Setup {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("data dirs");
    Setup { _temp: temp, workdir, dirs }
}

/// A toolbox with one fake in-process server with `tools` tools in total.
async fn toolbox_with(tools: usize, search_after: usize) -> Toolbox {
    let mut config = Config::default();
    config.mcp.windows_registry = false;
    config.tools.mcp_search_after = search_after;
    let connections = Connections::new(&config, Arc::new(MemoryVault::new()));
    let (near, far) = tokio::io::duplex(64 * 1024);
    tokio::spawn(serve_fake(far, tools - 1));
    connections.hub().attach_stream(ServerSpec::stdio("fake", "unused", &[]), near);
    connections.settle(Duration::from_secs(20)).await;
    assert_eq!(connections.hub().status()[0].tools, tools);
    Toolbox { mcp: Some(connections), ..testing::toolbox() }
}

fn done() -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "ok"})], "end_turn"))
}

async fn run_once(
    setup: &Setup,
    settings: &Settings,
    toolbox: &Toolbox,
    host: &TestHost,
    server: &MockServer,
) -> agent::Report {
    agent::run(
        &client(server),
        settings,
        toolbox,
        host,
        &setup.dirs,
        Task::new("do it", &setup.workdir),
    )
    .await
    .expect("run")
}

fn tools_of(request: &RecordedRequest) -> Vec<Value> {
    request.body["tools"].as_array().cloned().expect("tools")
}

fn names(tools: &[Value]) -> Vec<String> {
    tools.iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect()
}

#[tokio::test]
async fn many_tools_are_searched_not_listed() {
    let setup = setup();
    let toolbox = toolbox_with(60, 40).await;
    let server = MockServer::start(vec![done()]).await;
    run_once(&setup, &settings("claude-opus-5-5"), &toolbox, &TestHost::default(), &server).await;

    let request = &server.requests()[0];
    let tools = tools_of(request);
    let search: Vec<_> =
        tools.iter().filter(|t| t["type"] == "tool_search_tool_bm25_20251119").collect();
    assert_eq!(search.len(), 1, "one search tool");
    assert_eq!(search[0]["name"], "tool_search_tool_bm25");
    assert!(search[0].get("defer_loading").is_none());

    let deferred: Vec<_> = tools
        .iter()
        .filter(|t| t["name"].as_str().is_some_and(|n| n.starts_with("mcp__")))
        .collect();
    assert_eq!(deferred.len(), 60);
    assert!(deferred.iter().all(|t| t["defer_loading"] == true));
    assert!(deferred.iter().all(|t| t.get("cache_control").is_none()));
    // Kairos's own tools stay loaded, so the request always has tools that are not deferred.
    let loaded = names(
        &tools.iter().filter(|t| t.get("defer_loading").is_none()).cloned().collect::<Vec<_>>(),
    );
    assert!(loaded.contains(&"shell".to_owned()) && loaded.contains(&"ask_user".to_owned()));
    // The system prompt tells the model about the search.
    let system = request.body["system"][0]["text"].as_str().expect("system");
    assert!(system.contains("tool search tool") && system.contains("fake"));
}

#[tokio::test]
async fn few_tools_are_listed_and_the_threshold_is_a_setting() {
    let setup = setup();
    for (tools, after) in [(30, 40), (60, 0), (41, 41)] {
        let toolbox = toolbox_with(tools, after).await;
        let server = MockServer::start(vec![done()]).await;
        run_once(&setup, &settings("claude-opus-5-5"), &toolbox, &TestHost::default(), &server)
            .await;
        let listed = tools_of(&server.requests()[0]);
        assert!(
            listed.iter().all(|t| t.get("defer_loading").is_none()
                && t["type"] != "tool_search_tool_bm25_20251119"),
            "{tools} tools with threshold {after}"
        );
        assert_eq!(names(&listed).iter().filter(|n| n.starts_with("mcp__")).count(), tools);
    }
    // One past the threshold turns searching on.
    let toolbox = toolbox_with(42, 41).await;
    let server = MockServer::start(vec![done()]).await;
    run_once(&setup, &settings("claude-opus-5-5"), &toolbox, &TestHost::default(), &server).await;
    assert!(
        tools_of(&server.requests()[0])
            .iter()
            .any(|t| t["type"] == "tool_search_tool_bm25_20251119")
    );
}

#[tokio::test]
async fn models_without_tool_search_get_every_tool() {
    let setup = setup();
    let toolbox = toolbox_with(60, 40).await;
    let server = MockServer::start(vec![done()]).await;
    // A model the table does not describe gets the plainest request: no tool search.
    run_once(&setup, &settings("claude-future-9"), &toolbox, &TestHost::default(), &server).await;
    let request = &server.requests()[0];
    let tools = tools_of(request);
    assert!(tools.iter().all(|t| t.get("defer_loading").is_none()));
    assert!(tools.iter().all(|t| t["name"] != "tool_search_tool_bm25"));
    assert_eq!(names(&tools).iter().filter(|n| n.starts_with("mcp__")).count(), 60);
    let system = request.body["system"][0]["text"].as_str().expect("system");
    assert!(!system.contains("tool search tool"));
}

#[tokio::test]
async fn the_tool_list_stays_the_same_for_every_turn_of_a_task() {
    let setup = setup();
    let toolbox = toolbox_with(60, 40).await;
    let call = json!({"type": "tool_use", "id": "toolu_1", "name": "mcp__fake__tool_3", "input": {"text": "hi"}});
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![call], "tool_use")),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    // The server list changes while the task runs: nothing of it reaches this task.
    let connections = toolbox.mcp.clone().expect("connections");
    *host.on_tool.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
        connections.hub().remove("fake");
    }));
    let report = run_once(&setup, &settings("claude-opus-5-5"), &toolbox, &host, &server).await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }), "{:?}", report.outcome);

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(tools_of(&requests[0]), tools_of(&requests[1]));
    // The call still worked: the task kept its tools although the server was removed.
    let result = &requests[1].conversation()[2]["content"][0];
    assert_eq!(result["type"], "tool_result");
    assert_ne!(result["is_error"], true, "{result}");
    assert!(result["content"].to_string().contains("tool_3: hi"), "{result}");
    // A task that starts now no longer sees the server.
    let server = MockServer::start(vec![done()]).await;
    run_once(&setup, &settings("claude-opus-5-5"), &toolbox, &TestHost::default(), &server).await;
    assert!(names(&tools_of(&server.requests()[0])).iter().all(|n| !n.starts_with("mcp__")));
}

#[tokio::test]
async fn search_results_stay_in_the_history_for_the_next_turn() {
    let setup = setup();
    let toolbox = toolbox_with(60, 40).await;
    let blocks = vec![
        json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "tool_search_tool_bm25",
               "input": {"query": "tool number 7"}}),
        json!({"type": "tool_search_tool_result", "tool_use_id": "srvtoolu_1", "content": {
            "type": "tool_search_tool_search_result",
            "tool_references": [{"type": "tool_reference", "tool_name": "mcp__fake__tool_7"}]}}),
        json!({"type": "tool_use", "id": "toolu_2", "name": "mcp__fake__tool_7", "input": {"text": "x"}}),
    ];
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(blocks, "tool_use")),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let report =
        run_once(&setup, &settings("claude-opus-5-5"), &toolbox, &TestHost::default(), &server)
            .await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }), "{:?}", report.outcome);
    let requests = server.requests();
    let history =
        requests[1].conversation()[1]["content"].as_array().expect("assistant turn").clone();
    let kinds: Vec<_> = history.iter().filter_map(|b| b["type"].as_str()).collect();
    assert_eq!(kinds, ["server_tool_use", "tool_search_tool_result", "tool_use"]);
    assert_eq!(history[1]["content"]["tool_references"][0]["tool_name"], "mcp__fake__tool_7");
    assert!(
        requests[1].conversation()[2]["content"][0]["content"].to_string().contains("tool_7: x")
    );
}

fn toolbox_with_wsl() -> Toolbox {
    Toolbox { wsl: Some(Wsl { distro: "Ubuntu".to_owned() }), ..testing::toolbox() }
}

#[tokio::test]
async fn the_bash_tool_exists_only_with_wsl_and_uses_its_own_approval() {
    let setup = setup();
    // Without WSL there is no bash tool.
    let server = MockServer::start(vec![done()]).await;
    run_once(
        &setup,
        &settings("claude-opus-5-5"),
        &testing::toolbox(),
        &TestHost::default(),
        &server,
    )
    .await;
    assert!(!names(&tools_of(&server.requests()[0])).contains(&"bash".to_owned()));

    // With it, the prompt says when to use it.
    let push = json!({"type": "tool_use", "id": "toolu_b", "name": "bash", "input": {"command": "git push origin main"}});
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![push], "tool_use")),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    let toolbox = toolbox_with_wsl();
    run_once(&setup, &settings("claude-opus-5-5"), &toolbox, &host, &server).await;
    let requests = server.requests();
    let tools = tools_of(&requests[0]);
    let bash = tools.iter().find(|t| t["name"] == "bash").expect("bash tool");
    assert!(bash["description"].as_str().expect("text").contains("Ubuntu"));
    assert!(bash["input_schema"]["properties"]["command"].is_object());
    let system = requests[0].body["system"][0]["text"].as_str().expect("system");
    assert!(system.contains("# bash (WSL)") && system.contains("/mnt/c/x"));

    // Same classification as the shell: a push needs approval, and it names bash.
    let approvals = host.approvals.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(approvals.len(), 1);
    assert!(approvals[0].action.contains("bash in WSL (Ubuntu)"), "{:?}", approvals[0]);
    let offer = approvals[0].offer.as_ref().expect("a rule is offered");
    assert!(matches!(offer.spec, kairos_core::rules::RuleSpec::WslShell { .. }), "{offer:?}");
    // Declined, so it did not run.
    let result = &requests[1].conversation()[2]["content"][0];
    assert_eq!(result["is_error"], true);
    assert!(result["content"].to_string().contains("declined"));
}

#[tokio::test]
async fn a_read_only_run_gets_no_bash_tool() {
    let setup = setup();
    let server = MockServer::start(vec![done()]).await;
    let toolbox = toolbox_with_wsl();
    let mut task = Task::new("look", &setup.workdir);
    task.mode = agent::RunMode::ReadOnly;
    agent::run(
        &client(&server),
        &settings("claude-opus-5-5"),
        &toolbox,
        &TestHost::default(),
        &setup.dirs,
        task,
    )
    .await
    .expect("run");
    let names = names(&tools_of(&server.requests()[0]));
    assert!(!names.contains(&"bash".to_owned()) && !names.contains(&"shell".to_owned()));
}
