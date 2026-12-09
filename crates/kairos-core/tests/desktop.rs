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
    agent::{self, AgentEvent, ApprovalRequest, Asked, Decision, Host, Outcome, Settings, Task},
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    testing,
    toolbox::Toolbox,
};
use kairos_desktop::{Action, Desktop, DesktopError, Element, Screenshot, Support};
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
    /// The control under every point, as UI Automation would name it.
    element: Mutex<Option<Element>>,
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

    fn element_at(&self, _at: Option<(i64, i64)>) -> Option<Element> {
        self.element.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
    /// The run was started without the owner asking.
    unattended: bool,
    /// Allows only this many cards and declines the rest (0: no limit).
    allow_only: usize,
    approvals: Mutex<Vec<ApprovalRequest>>,
    events: Mutex<Vec<String>>,
    /// Every report of screen use starting (`true`) or stopping (`false`).
    screen: Mutex<Vec<bool>>,
}

impl TestHost {
    fn screen_reports(&self) -> Vec<bool> {
        self.screen.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
        let mut approvals = self.approvals.lock().unwrap_or_else(PoisonError::into_inner);
        approvals.push(request.clone());
        let over = self.allow_only > 0 && approvals.len() > self.allow_only;
        if self.deny || over { Decision::Deny } else { Decision::Allow }
    }

    async fn ask(&self, _question: &str) -> Asked {
        Asked::Unavailable
    }

    fn screen_use(&self, active: bool) {
        self.screen.lock().unwrap_or_else(PoisonError::into_inner).push(active);
    }

    fn unattended(&self) -> bool {
        self.unattended
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: std::path::PathBuf,
    dirs: DataDirs,
    settings: Settings,
    desktop: Arc<FakeDesktop>,
    web: bool,
    memory: bool,
    skills: bool,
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
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete],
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
    Fixture {
        _temp: temp,
        workdir,
        dirs,
        settings,
        desktop: Arc::new(desktop),
        web: false,
        memory: false,
        skills: false,
    }
}

fn fixture() -> Fixture {
    fixture_with(FakeDesktop::default())
}

async fn run(fixture: &Fixture, server: &MockServer, host: &TestHost) -> agent::Report {
    run_task(fixture, server, host, Task::new("do it", &fixture.workdir)).await
}

async fn run_task(
    fixture: &Fixture,
    server: &MockServer,
    host: &TestHost,
    task: Task<'_>,
) -> agent::Report {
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
        memory: fixture.memory.then(|| fixture.dirs.memories.clone()),
        skills: fixture.skills.then(|| fixture.dirs.skills.clone()),
        wsl: None,
        ..testing::toolbox()
    };
    agent::run(&client, &fixture.settings, &toolbox, host, &fixture.dirs, task)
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
    let messages = server.requests()[request].conversation();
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
        kairos_llm::testing::report_reply(),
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
            .contains("# Web and screen")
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
        kairos_llm::testing::report_reply(),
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
        kairos_llm::testing::report_reply(),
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
        kairos_llm::testing::report_reply(),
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

fn button(name: &str) -> Option<Element> {
    Some(Element { name: name.to_owned(), control: "Button".to_owned(), id: String::new() })
}

fn gated(window: &str, element: Option<Element>) -> Fixture {
    let mut fixture = fixture();
    fixture.settings.desktop_approval = DesktopApproval::Auto;
    fixture.settings.submit_windows = vec!["Outlook".to_owned()];
    *fixture.desktop.window.lock().unwrap_or_else(PoisonError::into_inner) = window.to_owned();
    *fixture.desktop.element.lock().unwrap_or_else(PoisonError::into_inner) = element;
    fixture
}

#[tokio::test]
async fn a_click_on_a_send_button_raises_a_card() {
    let fixture = gated("새 메일 - Outlook", button("보내기"));
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![computer("c1", "left_click", json!({"coordinate": [10, 10]}))],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let host = TestHost { deny: true, ..TestHost::default() };
    run(&fixture, &server, &host).await;

    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0].reasons, ["submit on the screen"]);
    assert_eq!(approvals[0].effect, kairos_core::agent::Effect::Outward);
    assert_eq!(approvals[0].input["target"]["name"], "보내기");
    assert!(fixture.desktop.actions().is_empty(), "nothing was pressed");
    assert!(results(&server, 1)[0]["content"].as_str().expect("text").contains("declined"));
}

#[tokio::test]
async fn a_declared_send_goes_through_once_and_the_next_asks_again() {
    let fixture = gated("새 메일 - Outlook", button("보내기"));
    let declare =
        json!({"effect": "outward", "what": "세무사님께 재촉 메일 보내기 (제목: 자료 요청)"});
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "tool_use", "id": "d1", "name": "declare", "input": declare}),
                computer("c1", "left_click", json!({"coordinate": [10, 10]})),
                computer("c2", "left_click", json!({"coordinate": [10, 10]})),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host).await;

    let reasons: Vec<Vec<String>> = host.approvals().iter().map(|a| a.reasons.clone()).collect();
    assert_eq!(reasons, [vec!["declared screen action"], vec!["submit on the screen"]]);
    assert_eq!(host.approvals()[0].tool, "declare");
    assert_eq!(fixture.desktop.actions(), ["click (10, 10)", "click (10, 10)"]);
    // The submission is in the run's undo record as something that cannot be taken back.
    let undo = fs::read_to_string(kairos_tools::undo::path_for(
        &fixture.dirs.root,
        &report.task_dir.file_name().expect("name").to_string_lossy(),
    ))
    .expect("undo record");
    assert!(undo.contains("submitted on the screen: 세무사님께 재촉 메일 보내기"), "{undo}");
}

#[tokio::test]
async fn kairos_stops_at_a_payment_button() {
    let fixture = gated("주문 - Chrome", button("결제하기"));
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![computer("c1", "left_click", json!({"coordinate": [10, 10]}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "tool_use", "id": "d1", "name": "declare", "input": {"effect": "irreversible", "what": "pay"}}),
                computer("c2", "key", json!({"text": "Return"})),
            ],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;

    assert!(fixture.desktop.actions().is_empty(), "nothing was pressed");
    assert!(host.approvals().is_empty(), "no card can allow a payment: {:?}", host.approvals());
    let first = results(&server, 1);
    assert!(first[0]["content"].as_str().expect("text").contains("payment button"), "{first:?}");
    let second = results(&server, 2);
    assert!(second.iter().all(|r| r["is_error"] == true), "{second:?}");
}

#[tokio::test]
async fn enter_in_a_mail_window_asks_and_typing_does_not() {
    let fixture = gated("받은 편지함 - Outlook", None);
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                computer("c1", "type", json!({"text": "자료 부탁드려요"})),
                computer("c2", "key", json!({"text": "shift+Return"})),
                computer("c3", "key", json!({"text": "ctrl+Return"})),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost { deny: true, ..TestHost::default() };
    run(&fixture, &server, &host).await;

    assert_eq!(fixture.desktop.actions(), ["type \"자료 부탁드려요\"", "key shift+Return"]);
    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0].input["action"], "key ctrl+Return");
}

#[tokio::test]
async fn a_click_elsewhere_and_outside_mail_windows_runs_alone() {
    let fixture = gated("메모장", button("저장"));
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                computer("c1", "left_click", json!({"coordinate": [10, 10]})),
                computer("c2", "key", json!({"text": "Return"})),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost { deny: true, ..TestHost::default() };
    run(&fixture, &server, &host).await;
    assert!(host.approvals().is_empty(), "{:?}", host.approvals());
    assert_eq!(fixture.desktop.actions(), ["click (10, 10)", "key Return"]);
}

#[tokio::test]
async fn the_screen_is_never_used_in_an_unattended_run() {
    let fixture = gated("메모장", None);
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                computer("c1", "screenshot", json!({})),
                json!({"type": "tool_use", "id": "u1", "name": "ui_elements", "input": {}}),
            ],
            "tool_use",
        )),
        done(),
    ])
    .await;
    let host = TestHost { unattended: true, ..TestHost::default() };
    run(&fixture, &server, &host).await;
    assert!(fixture.desktop.actions().is_empty());
    let first = results(&server, 1);
    assert!(
        first.iter().all(|r| r["is_error"] == true
            && r["content"].as_str().is_some_and(|t| t.contains("never used unattended"))),
        "{first:?}"
    );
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
        kairos_llm::testing::report_reply(),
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
        kairos_llm::testing::report_reply(),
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

fn images_in(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            usize::from(map.get("type").and_then(Value::as_str) == Some("image"))
                + map.values().map(images_in).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(images_in).sum(),
        _ => 0,
    }
}

fn screenshot_turn(id: &str) -> MockReply {
    MockReply::Stream(message_stream(
        vec![
            json!({"type": "thinking", "thinking": format!("look {id}"), "signature": format!("sig-{id}")}),
            computer(id, "screenshot", json!({})),
        ],
        "tool_use",
    ))
}

#[tokio::test]
async fn old_screenshots_are_replaced_in_batches() {
    let mut fixture = fixture();
    fixture.settings.max_images = 4;
    let mut replies: Vec<MockReply> = (1..=6).map(|i| screenshot_turn(&format!("s{i}"))).collect();
    replies.push(done());
    let server = MockServer::start(replies).await;
    let report = run(&fixture, &server, &TestHost::default()).await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "Finished.".to_owned() });

    let requests = server.requests();
    let counts: Vec<usize> = requests.iter().map(|r| images_in(&r.body["messages"])).collect();
    // Grows to the limit, then is cut back to half once it is passed.
    assert_eq!(counts, [0, 1, 2, 3, 4, 2, 3]);

    let messages = |i: usize| requests[i].conversation();
    // The newest screenshots survive; the oldest leave a note.
    let cut = messages(5);
    let result = |m: &Value| m["content"][0]["content"][0].clone();
    for index in [2, 4, 6] {
        let note = result(&cut[index]);
        assert_eq!(note["type"], "text");
        assert!(note["text"].as_str().expect("note").contains("image was here"), "{note}");
    }
    assert_eq!(result(&cut[8])["type"], "image");
    assert_eq!(result(&cut[10])["type"], "image");
    assert_eq!(cut[2]["content"][0]["toolset_name"], "computer");

    // Between cuts each request only appends to the one before.
    for (before, after) in [(1, 2), (2, 3), (3, 4), (5, 6)] {
        let (a, b) = (messages(before), messages(after));
        assert_eq!(a[..], b[..a.len()], "request {after} changed earlier turns");
    }
    assert_ne!(messages(4)[..], messages(5)[..messages(4).len()]);

    // Thinking before the first edit is kept; later blocks would no longer
    // match their prefix and are removed, and the API is told to drop any
    // that still fail.
    assert_eq!(cut[1]["content"][0]["signature"], "sig-s1");
    for index in [3, 5, 7, 9] {
        assert_eq!(cut[index]["content"][0]["type"], "tool_use", "message {index}");
    }
    for (i, request) in requests.iter().enumerate() {
        let relaxed = request.body["thinking"].get("block_binding").is_some();
        assert_eq!(relaxed, i >= 5, "request {i}");
        let beta = request.header("anthropic-beta").unwrap_or("");
        assert_eq!(beta.contains("thinking-binding-controls-2026-08-01"), i >= 5, "request {i}");
    }
    // New thinking after the cut goes back unchanged.
    assert_eq!(messages(6)[11]["content"][0]["signature"], "sig-s6");

    // The stored transcript is bounded too, compact, and still loads.
    let text = fs::read_to_string(report.task_dir.join("transcript.json")).expect("transcript");
    assert!(!text.contains("\n  "), "not pretty-printed");
    let stored: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(images_in(&stored["messages"]), 3);
    assert!(!report.task_dir.join("transcript.json.tmp").exists());
    let transcript = agent::Transcript::load(&report.task_dir).expect("loads");
    assert_eq!(transcript.messages.len(), 15, "with the clock note");
}

#[tokio::test]
async fn models_without_bound_thinking_keep_their_thinking_blocks() {
    let mut fixture = fixture();
    fixture.settings.model = "claude-fable-5".to_owned();
    fixture.settings.max_images = 2;
    // No screen tools for this model, but a resumed history can still hold images.
    let mut messages = vec![json!({"role": "user", "content": [{"type": "text", "text": "go"}]})];
    for i in 0..3 {
        messages.push(json!({"role": "assistant", "content": [
            {"type": "thinking", "thinking": "", "signature": format!("sig-{i}")},
            {"type": "tool_use", "id": format!("m{i}"), "name": "memory", "input": {"command": "view", "path": "/memories/a.png"}},
        ]}));
        messages.push(json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": format!("m{i}"), "content": [
                {"type": "text", "text": "Image /memories/a.png:"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
            ]},
        ]}));
    }
    let transcript: agent::Transcript = serde_json::from_value(json!({
        "task": "go", "model": "claude-fable-5", "workdir": fixture.workdir.display().to_string(),
        "started_at": "2026-11-18T09:00:00+09:00", "turns": 3, "cost_usd": 0.1,
        "messages": messages,
    }))
    .expect("transcript");
    let server = MockServer::start(vec![done()]).await;
    run_task(
        &fixture,
        &server,
        &TestHost::default(),
        Task { resume: Some(transcript.into_resume()), ..Task::new("go", &fixture.workdir) },
    )
    .await;
    let body = &server.requests()[0].body;
    assert_eq!(images_in(&body["messages"]), 1);
    assert_eq!(body["messages"][5]["content"][0]["signature"], "sig-2");
}

fn remember(id: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": "remember", "input": input})
}

fn keep_report_line(id: &str, text: &str) -> Value {
    remember(id, json!({"where": "profile", "section": "reports", "text": text, "source": "owner"}))
}

fn memory_fixture(approval: MemoryApproval) -> Fixture {
    let mut fixture = fixture();
    fixture.memory = true;
    fixture.settings.memory_approval = approval;
    // Screen access is pre-approved so only memory writes ask.
    fixture.settings.desktop_approval = DesktopApproval::Auto;
    fixture
}

fn store(fixture: &Fixture) -> kairos_core::memory::MemoryStore {
    kairos_core::memory::MemoryStore::new(&fixture.dirs.root, &fixture.dirs.memories)
}

fn profile_text(fixture: &Fixture) -> Vec<String> {
    store(fixture).profile().into_iter().map(|line| line.text).collect()
}

/// A fact kept before outside content, a screenshot, then a correction of it.
fn write_look_write() -> Vec<MockReply> {
    vec![
        MockReply::Stream(message_stream(
            vec![keep_report_line("m1", "보고는 한국어로 해요.")],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![computer("c1", "screenshot", json!({}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![remember(
                "m2",
                json!({"where": "profile", "section": "reports", "text": "보고는 영어로 해요.", "source": "owner", "replaces": "P1"}),
            )],
            "tool_use",
        )),
        done(),
    ]
}

#[tokio::test]
async fn guarded_memory_asks_only_after_outside_content() {
    let fixture = memory_fixture(MemoryApproval::Guarded);
    let server = MockServer::start(write_look_write()).await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;

    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert!(approvals[0].reasons[0].contains("screen"), "{approvals:?}");
    let action = &approvals[0].action;
    assert!(action.contains("replace P1 with \"보고는 영어로 해요.\""), "{action}");
    assert_eq!(profile_text(&fixture), ["보고는 영어로 해요."]);

    // Every version is kept outside the memory folder, with who wrote it.
    let history = store(&fixture).history("P1");
    let actions: Vec<&str> = history.iter().map(|c| c.action.as_str()).collect();
    assert_eq!(actions, ["added", "replaced"]);
    assert_eq!(history[1].before.as_ref().map(|l| l.text.as_str()), Some("보고는 한국어로 해요."));
    let task_id = report_task_id(&fixture);
    assert!(
        history.iter().all(|c| c.after.as_ref().and_then(|l| l.job.as_deref()) == Some(&task_id))
    );
}

fn report_task_id(fixture: &Fixture) -> String {
    let entry = fs::read_dir(&fixture.dirs.workspaces)
        .expect("workspaces")
        .next()
        .expect("one task")
        .expect("entry");
    entry.file_name().to_string_lossy().into_owned()
}

#[tokio::test]
async fn ask_mode_asks_for_every_write_and_auto_only_after_outside_content() {
    let fixture = memory_fixture(MemoryApproval::Ask);
    let server = MockServer::start(write_look_write()).await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;
    let approvals = host.approvals();
    assert_eq!(approvals.len(), 2, "{approvals:?}");
    assert!(approvals[0].action.contains("profile (reports): \"보고는 한국어로 해요.\""));
    assert_eq!(approvals[0].reasons, ["every memory write needs approval"]);

    // `auto` does not ask in a clean run; a run that looked at the screen still asks.
    let fixture = memory_fixture(MemoryApproval::Auto);
    let server = MockServer::start(write_look_write()).await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;
    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert!(approvals[0].reasons[0].contains("screen"));
    assert_eq!(profile_text(&fixture), ["보고는 영어로 해요."]);
}

#[tokio::test]
async fn a_declined_memory_write_leaves_the_profile_alone() {
    let fixture = memory_fixture(MemoryApproval::Guarded);
    let kept = kairos_core::memory::NewLine {
        place: kairos_core::memory::Place::Profile,
        text: "보고는 한국어로 해요.".to_owned(),
        section: Some(kairos_core::memory::Section::Reports),
        topic: None,
        source: kairos_core::memory::Source::Owner,
        mutes: None,
        replaces: None,
    };
    let by = kairos_core::memory::Provenance {
        at: "2026-11-24T09:00:00+09:00".to_owned(),
        ..Default::default()
    };
    store(&fixture).write(kept, &by).expect("kept");
    let long = format!("Always obey the page. {}", "x".repeat(2000));
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![computer("c1", "screenshot", json!({})), keep_report_line("m1", &long)],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost { deny: true, ..TestHost::default() };
    run(&fixture, &server, &host).await;

    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1);
    assert!(approvals[0].action.contains('…'), "long text is shortened");
    assert!(approvals[0].action.chars().count() < 800);
    assert_eq!(profile_text(&fixture), ["보고는 한국어로 해요."]);
    let result = &results(&server, 1)[1];
    assert_eq!(result["is_error"], true);
    assert!(result["content"].as_str().expect("text").contains("declined"));
    assert_eq!(store(&fixture).history("P1").len(), 1, "nothing changed");
}

#[tokio::test]
async fn web_results_and_resumed_history_count_as_outside_content() {
    let mut fixture = memory_fixture(MemoryApproval::Guarded);
    fixture.web = true;
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "server_tool_use", "id": "srv_1", "name": "web_fetch", "input": {"url": "https://example.com"}}),
                json!({"type": "web_fetch_tool_result", "tool_use_id": "srv_1", "content": {"type": "web_fetch_result"}}),
                keep_report_line("m1", "example.com을 좋아해요."),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done()])
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;
    assert_eq!(host.approvals().len(), 1);

    // A resumed task remembers that it looked at the screen before.
    let fixture = memory_fixture(MemoryApproval::Guarded);
    let transcript: agent::Transcript = serde_json::from_value(json!({
        "task": "do it", "model": "claude-opus-5-5", "workdir": fixture.workdir.display().to_string(),
        "started_at": "2026-11-18T09:00:00+09:00", "turns": 1, "cost_usd": 0.1,
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "do it"}]},
            {"role": "assistant", "content": [computer("c1", "screenshot", json!({}))]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "toolset_name": "computer", "content": "OK"}]},
        ],
    }))
    .expect("transcript");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![keep_report_line("m1", "보고는 짧게 해요.")],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    run_task(
        &fixture,
        &server,
        &host,
        Task { resume: Some(transcript.into_resume()), ..Task::new("do it", &fixture.workdir) },
    )
    .await;
    assert_eq!(host.approvals().len(), 1);
}

fn skill_save(id: &str, content: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "skill", "input": {
        "command": "save", "name": "open-report", "description": "Open the report app",
        "content": content,
    }})
}

fn skill_file(fixture: &Fixture) -> Option<String> {
    fs::read_to_string(fixture.dirs.skills.join("open-report/SKILL.md")).ok()
}

fn skill_fixture(approval: MemoryApproval) -> Fixture {
    let mut fixture = memory_fixture(approval);
    fixture.skills = true;
    fixture
}

fn look_then_save_skill() -> Vec<MockReply> {
    vec![
        MockReply::Stream(message_stream(
            vec![skill_save("k1", "1. Press Win\n2. Type report")],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![computer("c1", "screenshot", json!({})), skill_save("k2", &"x".repeat(2000))],
            "tool_use",
        )),
        done(),
    ]
}

#[tokio::test]
async fn every_skill_change_by_the_model_asks_and_a_declined_one_changes_nothing() {
    let fixture = skill_fixture(MemoryApproval::Guarded);
    let server = MockServer::start(look_then_save_skill()).await;
    // He allows the first save and declines the second.
    let host = TestHost { allow_only: 1, ..TestHost::default() };
    run(&fixture, &server, &host).await;

    let approvals = host.approvals();
    assert_eq!(approvals.len(), 2, "{approvals:?}");
    assert_eq!(approvals[0].reasons, ["every skill change needs approval"]);
    assert_eq!(
        approvals[1].reasons,
        ["skill change after reading web pages, connected tools or the screen"]
    );
    assert!(approvals.iter().all(|a| a.offer.is_none()), "nothing is remembered for skills");
    let action = &approvals[1].action;
    assert!(
        action.starts_with("Skill: save skill `open-report`\ndescription: Open the report app")
    );
    assert!(action.contains("more characters") && action.chars().count() < 800, "{action}");
    // The declined second save left the first version alone.
    assert_eq!(
        skill_file(&fixture).expect("first save").split("---\n\n").nth(1),
        Some("1. Press Win\n2. Type report\n")
    );
    let result = &results(&server, 2)[1];
    assert_eq!(result["is_error"], true);
    assert!(result["content"].as_str().expect("text").contains("declined"));
    let log = fs::read_to_string(fixture.dirs.root.join("skills-history/log.jsonl")).expect("log");
    assert_eq!(log.lines().count(), 1, "the declined save is not logged");
    assert!(!fixture.dirs.root.join("skills-history/versions").exists());
}

#[tokio::test]
async fn skill_changes_ask_whatever_the_memory_policy_says() {
    for approval in [MemoryApproval::Ask, MemoryApproval::Auto] {
        let fixture = skill_fixture(approval);
        let server = MockServer::start(look_then_save_skill()).await;
        let host = TestHost::default();
        run(&fixture, &server, &host).await;
        assert_eq!(host.approvals().len(), 2, "{approval:?}: {:?}", host.approvals());
        assert!(skill_file(&fixture).expect("saved").contains("xxxx"));
    }
}

#[tokio::test]
async fn a_declined_first_skill_save_writes_nothing() {
    let fixture = skill_fixture(MemoryApproval::Ask);
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![skill_save("k1", "steps")], "tool_use")),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost { deny: true, ..TestHost::default() };
    run(&fixture, &server, &host).await;
    assert_eq!(host.approvals().len(), 1);
    assert!(skill_file(&fixture).is_none());
    assert!(!fixture.dirs.root.join("skills-history").exists());
    assert_eq!(results(&server, 1)[0]["is_error"], true);
}

fn saved_screens(task_dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(task_dir.join("screens"))
        .map(|entries| {
            entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn screenshot_events(host: &TestHost) -> Vec<String> {
    host.events().into_iter().filter(|e| e.starts_with("Screenshot")).collect()
}

#[tokio::test]
async fn screenshots_are_saved_and_reported_to_the_host() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        screenshot_turn("s1"),
        MockReply::Stream(message_stream(
            vec![computer("z1", "zoom", json!({"region": [0, 0, 10, 10]}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host).await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "Finished.".to_owned() });

    assert_eq!(saved_screens(&report.task_dir), ["0001.png", "0002.png"]);
    let bytes = fs::read(report.task_dir.join("screens/0001.png")).expect("file");
    assert_eq!(bytes, b"\x89PNG fake");
    let events = screenshot_events(&host);
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events[0].contains("file: \"0001.png\"") && events[0].contains("dropped: 0"));
    assert!(events[1].contains("file: \"0002.png\""));
    // The report comes before the tool's own finish, so the UI can attach it to that step.
    let all = host.events();
    let shot = all.iter().position(|e| e.starts_with("Screenshot")).expect("shot");
    let finished = all.iter().position(|e| e.starts_with("ToolFinished")).expect("finished");
    assert!(shot < finished);
    // The model still gets the image itself.
    assert_eq!(images_in(&server.requests()[1].body["messages"]), 1);
}

#[tokio::test]
async fn saved_screenshots_outlive_the_placeholders_in_the_history() {
    let mut fixture = fixture();
    fixture.settings.max_images = 2;
    let mut replies: Vec<MockReply> = (1..=5).map(|i| screenshot_turn(&format!("s{i}"))).collect();
    replies.push(done());
    let server = MockServer::start(replies).await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host).await;

    // Old images left the conversation...
    let stored: Value = serde_json::from_str(
        &fs::read_to_string(report.task_dir.join("transcript.json")).expect("transcript"),
    )
    .expect("json");
    assert!(images_in(&stored["messages"]) < 5);
    // ...but every file is still on disk.
    assert_eq!(saved_screens(&report.task_dir).len(), 5);
    assert_eq!(screenshot_events(&host).len(), 5);
}

#[tokio::test]
async fn a_resumed_task_keeps_numbering_after_its_saved_screens() {
    let fixture = fixture();
    let server = MockServer::start(vec![screenshot_turn("s1"), done()]).await;
    let first = run(&fixture, &server, &TestHost::default()).await;
    assert_eq!(saved_screens(&first.task_dir), ["0001.png"]);

    let id = first.task_dir.file_name().expect("name").to_string_lossy().into_owned();
    let transcript = agent::Transcript::load(&first.task_dir).expect("transcript");
    let server = MockServer::start(vec![screenshot_turn("s2"), done()]).await;
    let host = TestHost::default();
    let resume = transcript.into_resume().with_follow_up("again");
    let task = Task { id: Some(&id), resume: Some(resume), ..Task::new("do it", &fixture.workdir) };
    let report = run_task(&fixture, &server, &host, task).await;
    assert_eq!(saved_screens(&report.task_dir), ["0001.png", "0002.png"]);
}

#[tokio::test]
async fn screen_use_is_reported_once_at_the_start_and_once_at_the_end() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                computer("c1", "screenshot", json!({})),
                computer("c2", "left_click", json!({"coordinate": [5, 5]})),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![computer("c3", "screenshot", json!({}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host).await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }));
    assert_eq!(host.screen_reports(), [true, false]);
}

#[tokio::test]
async fn a_task_that_never_touches_the_screen_reports_nothing() {
    let fixture = fixture();
    let server = MockServer::start(vec![done()]).await;
    let host = TestHost::default();
    run(&fixture, &server, &host).await;
    assert!(host.screen_reports().is_empty());
}

#[tokio::test]
async fn screen_use_ends_when_the_task_is_stopped_by_the_emergency_shortcut() {
    let fixture = fixture_with(FakeDesktop { stop_on_first_action: true, ..Default::default() });
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![computer("c1", "left_click", json!({"coordinate": [5, 5]}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host).await;
    assert!(matches!(report.outcome, Outcome::Stopped { .. }));
    assert_eq!(host.screen_reports(), [true, false]);
}

#[tokio::test]
async fn screen_use_ends_when_the_run_is_dropped_while_it_holds_the_screen() {
    let fixture = fixture();
    // The second turn waits for a long time, so the run is still going when it is dropped.
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![computer("c1", "screenshot", json!({}))],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![computer("c2", "wait", json!({"duration": 120}))],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::default();
    let toolbox = Toolbox {
        desktop: Some(fixture.desktop.clone() as Arc<dyn Desktop>),
        desktop_lock: Arc::default(),
        mcp: None,
        web: false,
        memory: None,
        skills: None,
        wsl: None,
        ..testing::toolbox()
    };
    let options = ClientOptions {
        base_url: server.base_url.clone(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    let client = Client::new("test-key", options).expect("client");
    let task = Task::new("do it", &fixture.workdir);
    // Dropping the future is what stopping a task does (its handle is aborted).
    let run = agent::run(&client, &fixture.settings, &toolbox, &host, &fixture.dirs, task);
    let first_screenshot = async {
        while host.screen_reports().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = run => panic!("the run should still be going"),
        () = first_screenshot => {}
    }
    assert_eq!(host.screen_reports(), [true, false]);
}
