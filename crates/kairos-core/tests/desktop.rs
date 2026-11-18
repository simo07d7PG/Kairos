//! Screen control and web tools in the agent loop, with a fake desktop
//! that records what it was asked to do.

use std::{
    fs,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use kairos_core::{
    DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Host, Outcome, Settings, Task},
    config::{ApprovalCategory, DesktopApproval, Effort, McpApproval, ShellApproval},
    toolbox::Toolbox,
};
use kairos_desktop::{Action, Desktop, DesktopError, Screenshot, Support};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use serde_json::{Value, json};

#[derive(Default)]
struct FakeDesktop {
    actions: Mutex<Vec<String>>,
    window: Mutex<String>,
    /// The user counts as active for this many more checks.
    busy_checks: AtomicU32,
    stop_presses: AtomicU64,
    /// Simulates the user pressing Ctrl+Alt+Esc during the first action.
    stop_on_first_action: bool,
}

impl FakeDesktop {
    fn actions(&self) -> Vec<String> {
        self.actions.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Desktop for FakeDesktop {
    fn platform(&self) -> &'static str {
        "Fake"
    }

    fn support(&self) -> Support {
        Support::Ready
    }

    fn screenshot(&self) -> Result<Screenshot, DesktopError> {
        self.actions.lock().unwrap_or_else(PoisonError::into_inner).push("screenshot".to_owned());
        Ok(Screenshot { png: b"\x89PNG fake".to_vec(), width: 100, height: 50 })
    }

    fn zoom(&self, _region: [i64; 4]) -> Result<Screenshot, DesktopError> {
        self.screenshot()
    }

    fn perform(&self, action: &Action) -> Result<String, DesktopError> {
        if let Action::Click { at: Some((x, _)), .. } = action
            && *x >= 1000
        {
            return Err(DesktopError::Invalid(format!("({x}, ..) is outside the screenshot")));
        }
        let mut actions = self.actions.lock().unwrap_or_else(PoisonError::into_inner);
        actions.push(action.summary());
        if self.stop_on_first_action && actions.len() == 1 {
            self.stop_presses.fetch_add(1, Ordering::SeqCst);
        }
        Ok(if matches!(action, Action::CursorPosition) {
            "X=1, Y=2".to_owned()
        } else {
            "OK".to_owned()
        })
    }

    fn ui_elements(&self, _limit: usize) -> Result<String, DesktopError> {
        Ok("Window: \"Notes\"\n- Button \"Save\" at (10, 20)\n".to_owned())
    }

    fn foreground_window(&self) -> Option<String> {
        Some(self.window.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }

    fn user_active(&self) -> bool {
        // Counts down to zero; the loop retries if another thread raced us.
        let mut current = self.busy_checks.load(Ordering::SeqCst);
        while current > 0 {
            match self.busy_checks.compare_exchange(
                current,
                current - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
        false
    }

    fn stop_presses(&self) -> u64 {
        self.stop_presses.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct TestHost {
    deny: bool,
    approvals: Mutex<Vec<ApprovalRequest>>,
    events: Mutex<Vec<String>>,
}

impl TestHost {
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
        !self.deny
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: std::path::PathBuf,
    dirs: DataDirs,
    settings: Settings,
    desktop: Arc<FakeDesktop>,
    web: bool,
}

fn fixture_with(desktop: FakeDesktop) -> Fixture {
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
        require_approval: vec![ApprovalCategory::Delete],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: vec!["Bitwarden".to_owned()],
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
    };
    Fixture { _temp: temp, workdir, dirs, settings, desktop: Arc::new(desktop), web: false }
}

fn fixture() -> Fixture {
    fixture_with(FakeDesktop::default())
}

async fn run(fixture: &Fixture, server: &MockServer, host: &TestHost) -> agent::Report {
    let options = ClientOptions {
        base_url: server.base_url.clone(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    let client = Client::new("test-key", options).expect("client");
    let toolbox = Toolbox {
        desktop: Some(fixture.desktop.clone() as Arc<dyn Desktop>),
        desktop_lock: Arc::default(),
        mcp: None,
        web: fixture.web,
        memory: None,
    };
    agent::run(
        &client,
        &fixture.settings,
        &toolbox,
        host,
        &fixture.dirs,
        Task { prompt: "do it", workdir: &fixture.workdir },
    )
    .await
    .expect("agent run")
}

fn computer(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "toolset_name": "computer", "input": input})
}

fn done() -> MockReply {
    MockReply::Stream(message_stream(
        vec![json!({"type": "text", "text": "Finished."})],
        "end_turn",
    ))
}

fn results(server: &MockServer, request: usize) -> Vec<Value> {
    let body = &server.requests()[request].body;
    let messages = body["messages"].as_array().expect("messages");
    messages.last().expect("last")["content"].as_array().cloned().unwrap_or_default()
}

fn tool_types(server: &MockServer) -> Vec<String> {
    server.requests()[0].body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| {
            tool.get("type")
                .or_else(|| tool.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn batch_runs_in_order_with_one_approval() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "text", "text": "Opening the app."}),
                computer("c1", "left_click", json!({"coordinate": [10, 10]})),
                computer("c2", "type", json!({"text": "hi"})),
                computer("c3", "screenshot", json!({})),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "tool_use", "id": "u1", "name": "ui_elements", "input": {}}),
                computer("c4", "key", json!({"text": "ctrl+s"})),
            ],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host).await;

    assert_eq!(report.outcome, Outcome::Completed { answer: "Finished.".to_owned() });
    assert_eq!(
        fixture.desktop.actions(),
        ["click (10, 10)", "type \"hi\"", "screenshot", "key ctrl+s"]
    );
    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1, "asked once per task: {approvals:?}");
    assert_eq!(approvals[0].reasons, ["screen control"]);

    let first = results(&server, 1);
    assert_eq!(first.len(), 3);
    assert!(
        first.iter().all(|r| r["toolset_name"] == "computer" && r.get("is_error").is_none()),
        "{first:?}"
    );
    assert_eq!(first[0]["content"], "OK");
    assert_eq!(first[2]["content"][0]["type"], "image");
    assert_eq!(first[2]["content"][0]["source"]["media_type"], "image/png");

    let second = results(&server, 2);
    assert!(second[0].get("toolset_name").is_none());
    assert!(second[0]["content"].as_str().expect("text").contains("Button \"Save\""));
    assert_eq!(second[1]["toolset_name"], "computer");

    let types = tool_types(&server);
    assert!(types.contains(&"computer_toolset_20260801".to_owned()), "{types:?}");
    assert!(types.contains(&"ui_elements".to_owned()));
    assert!(
        server.requests()[0].body["system"][0]["text"]
            .as_str()
            .expect("system")
            .contains("# Screen")
    );
    assert!(
        host.events()
            .iter()
            .any(|e| e.contains("ToolStarted { name: \"computer\", summary: \"click (10, 10)\" }"))
    );
}

#[tokio::test]
async fn a_failed_action_skips_the_rest_of_the_batch() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                computer("c1", "left_click", json!({"coordinate": [5000, 5]})),
                computer("c2", "type", json!({"text": "hi"})),
            ],
            "tool_use",
        )),
        done(),
    ])
    .await;
    run(&fixture, &server, &TestHost::default()).await;

    let results = results(&server, 1);
    assert_eq!(results[0]["is_error"], true);
    assert!(results[0]["content"].as_str().expect("text").contains("outside"));
    assert_eq!(results[1]["is_error"], true);
    assert_eq!(
        results[1]["content"],
        "Not executed: an earlier computer action in this turn failed."
    );
    assert_eq!(results[1]["toolset_name"], "computer");
    assert!(fixture.desktop.actions().is_empty());
}

#[tokio::test]
async fn declining_screen_access_leaves_the_screen_alone() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![computer("c1", "screenshot", json!({}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![computer("c2", "left_click", json!({"coordinate": [1, 1]}))],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let host = TestHost { deny: true, ..TestHost::default() };
    run(&fixture, &server, &host).await;

    assert!(fixture.desktop.actions().is_empty());
    assert_eq!(host.approvals().len(), 1, "the answer is remembered for the task");
    assert!(results(&server, 1)[0]["content"].as_str().expect("text").contains("declined"));
    assert!(results(&server, 2)[0]["content"].as_str().expect("text").contains("declined"));
}

#[tokio::test]
async fn sensitive_windows_always_ask() {
    let mut fixture = fixture();
    fixture.settings.desktop_approval = DesktopApproval::Auto;
    *fixture.desktop.window.lock().unwrap_or_else(PoisonError::into_inner) =
        "Vault - Bitwarden".to_owned();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                computer("c1", "screenshot", json!({})),
                computer("c2", "left_click", json!({"coordinate": [1, 1]})),
            ],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;

    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1, "screenshots do not ask, clicks in a sensitive window do");
    assert_eq!(approvals[0].reasons, ["sensitive window"]);
    assert!(approvals[0].action.contains("Bitwarden"));
    assert_eq!(fixture.desktop.actions(), ["screenshot", "click (1, 1)"]);
}

#[tokio::test]
async fn input_waits_while_the_user_is_active() {
    let fixture =
        fixture_with(FakeDesktop { busy_checks: AtomicU32::new(2), ..FakeDesktop::default() });
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![computer("c1", "type", json!({"text": "x"}))],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;

    let waits = host.events().iter().filter(|e| e.starts_with("Waiting")).count();
    assert_eq!(waits, 1, "announced once while waiting");
    assert_eq!(fixture.desktop.actions(), ["type \"x\""]);
}

#[tokio::test]
async fn emergency_shortcut_stops_the_task() {
    let fixture =
        fixture_with(FakeDesktop { stop_on_first_action: true, ..FakeDesktop::default() });
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                computer("c1", "left_click", json!({"coordinate": [1, 1]})),
                computer("c2", "type", json!({"text": "x"})),
            ],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let report = run(&fixture, &server, &TestHost::default()).await;

    assert!(
        matches!(report.outcome, Outcome::Stopped { ref reason } if reason.contains("Ctrl+Alt+Esc")),
        "{report:?}"
    );
    assert_eq!(fixture.desktop.actions(), ["click (1, 1)"]);
    assert_eq!(server.requests().len(), 1, "nothing more is sent to Claude");
}

#[tokio::test]
async fn models_without_the_toolset_get_no_screen_tools() {
    let mut fixture = fixture();
    fixture.settings.model = "claude-opus-4-8".to_owned();
    let server = MockServer::start(vec![done()]).await;
    run(&fixture, &server, &TestHost::default()).await;
    let types = tool_types(&server);
    assert!(!types.iter().any(|t| t.starts_with("computer") || t == "ui_elements"), "{types:?}");
    assert!(
        !server.requests()[0].body["system"][0]["text"]
            .as_str()
            .expect("system")
            .contains("# Screen")
    );
}

#[tokio::test]
async fn web_tools_match_the_model_and_report_server_tool_use() {
    let mut fixture = fixture();
    fixture.web = true;
    let server = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![
            json!({"type": "server_tool_use", "id": "srv_1", "name": "web_search", "input": {"query": "kairos"}}),
            json!({"type": "web_search_tool_result", "tool_use_id": "srv_1", "content": []}),
            json!({"type": "text", "text": "Found it."}),
        ],
        "end_turn",
    ))])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host).await;

    assert_eq!(report.outcome, Outcome::Completed { answer: "Found it.".to_owned() });
    let types = tool_types(&server);
    assert!(
        types.contains(&"web_search_20260209".to_owned())
            && types.contains(&"web_fetch_20260209".to_owned())
    );
    assert!(
        host.events().iter().any(|e| e == "ServerTool { name: \"web_search\" }"),
        "{:?}",
        host.events()
    );

    fixture.settings.model = "claude-haiku-5-5".to_owned();
    let server = MockServer::start(vec![done()]).await;
    run(&fixture, &server, &TestHost::default()).await;
    let types = tool_types(&server);
    assert!(types.contains(&"web_search_20250305".to_owned()), "{types:?}");
}
