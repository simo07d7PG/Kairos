//! The desktop-app side of the server over HTTP: the quit endpoint, app settings,
//! the `notify` tool, and the stream of events worth telling the user about.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use kairos_core::{
    Config, DataDirs,
    agent::Settings,
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{
    AppBridge, AppInfo, AppState, ClientFactory, Dictation, DictationError, Notable, TaskManager,
    router,
};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// Records what the server asked of the app.
#[derive(Default)]
struct FakeApp {
    quits: AtomicUsize,
    closes: AtomicUsize,
    holds: Mutex<Vec<bool>>,
    applied: Mutex<Vec<Config>>,
    notified: AtomicUsize,
}

impl AppBridge for FakeApp {
    fn info(&self) -> AppInfo {
        AppInfo {
            host: "desktop".to_owned(),
            tray: true,
            autostart: true,
            quick_entry: true,
            shortcut_error: Some("taken".to_owned()),
            native_notifications: true,
            notification_click: "conversation".to_owned(),
            quit: true,
            ..AppInfo::default()
        }
    }

    fn apply_config(&self, config: &Config) {
        self.applied.lock().unwrap_or_else(PoisonError::into_inner).push(config.clone());
    }

    fn quit(&self) {
        self.quits.fetch_add(1, Ordering::SeqCst);
    }

    fn quick_close(&self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }

    fn quick_hold(&self, hold: bool) {
        self.holds.lock().unwrap_or_else(PoisonError::into_inner).push(hold);
    }

    fn test_notification(&self) -> Result<(), String> {
        self.notified.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: PathBuf,
    app: Router,
    state: AppState,
}

impl Fixture {
    fn events(&self) -> broadcast::Receiver<Notable> {
        self.state.tasks().activity().subscribe()
    }

    fn config_file(&self) -> PathBuf {
        self._temp.path().join("cfg").join("config.toml")
    }
}

fn settings() -> Settings {
    Settings {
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
        sensitive_windows: Vec::new(),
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
    }
}

fn manager(root: &Path, factory: ClientFactory) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(settings(), Toolbox::default(), dirs, root.join("default"), factory, 5)
        .with_config(Config::default(), root.join("cfg").join("config.toml"))
}

fn fixture_with(server: &MockServer, bridge: Option<Arc<FakeApp>>) -> Fixture {
    let base_url = server.base_url.clone();
    let factory: ClientFactory = Arc::new(move || {
        let options = ClientOptions {
            base_url: base_url.clone(),
            max_retries: 0,
            initial_backoff: Duration::ZERO,
        };
        Client::new("test-key", options).map_err(|e| e.to_string())
    });
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let mut state = AppState::new(manager(temp.path(), factory), TOKEN.to_owned());
    if let Some(bridge) = bridge {
        state = state.with_app(bridge);
    }
    Fixture { _temp: temp, workdir, app: router(state.clone()), state }
}

async fn api(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response =
        app.clone().oneshot(request.body(body).expect("request")).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn wait_for(app: &Router, id: &str, done: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..500 {
        let (_, snapshot) = api(app, "GET", &format!("/api/tasks/{id}"), None).await;
        if done(&snapshot) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, snapshot) = api(app, "GET", &format!("/api/tasks/{id}"), None).await;
    panic!("task {id} did not reach the expected state: {snapshot}");
}

fn status_is(status: &'static str) -> impl Fn(&Value) -> bool {
    move |snapshot| snapshot["task"]["status"] == status
}

async fn start(fixture: &Fixture, prompt: &str) -> String {
    let body = json!({"prompt": prompt, "workdir": fixture.workdir.display().to_string()});
    let (status, summary) = api(&fixture.app, "POST", "/api/tasks", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    summary["id"].as_str().expect("id").to_owned()
}

fn text_reply(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

fn tool_reply(id: &str, name: &str, input: Value) -> MockReply {
    MockReply::Stream(message_stream(
        vec![json!({"type": "tool_use", "id": id, "name": name, "input": input})],
        "tool_use",
    ))
}

fn field<'a>(view: &'a Value, key: &str) -> &'a Value {
    view["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|f| f["key"] == key)
        .unwrap_or_else(|| panic!("no field {key}"))
}

fn drain(events: &mut broadcast::Receiver<Notable>) -> Vec<Notable> {
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        out.push(event);
    }
    out
}

// ---- the app endpoints ----

#[tokio::test]
async fn without_an_app_the_app_endpoints_say_they_are_not_supported() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    for (method, path, body) in [
        ("POST", "/api/app/quit", None),
        ("POST", "/api/app/quick/close", None),
        ("POST", "/api/app/quick/hold", Some(json!({"hold": true}))),
        ("POST", "/api/app/test-notification", None),
        ("POST", "/api/app/dictation", None),
    ] {
        let (status, body) = api(&fixture.app, method, path, body).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
        assert!(body["error"].as_str().expect("message").contains("지원하지 않습니다"), "{body}");
    }
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["app"]["host"], "browser");
    for key in
        ["tray", "autostart", "quick_entry", "native_notifications", "screen_indicator", "quit"]
    {
        assert_eq!(info["app"][key], false, "{key}");
    }
}

#[tokio::test]
async fn the_app_endpoints_need_the_token() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, Some(Arc::default()));
    let request = Request::builder()
        .method("POST")
        .uri("/api/app/quit")
        .body(Body::empty())
        .expect("request");
    let response = fixture.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_quit_endpoint_asks_the_app_to_exit() {
    let server = MockServer::start(vec![]).await;
    let bridge = Arc::new(FakeApp::default());
    let fixture = fixture_with(&server, Some(bridge.clone()));

    let (status, body) = api(&fixture.app, "POST", "/api/app/quit", None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["ok"], true);
    assert_eq!(bridge.quits.load(Ordering::SeqCst), 1);

    let (status, _) = api(&fixture.app, "POST", "/api/app/quick/close", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    api(&fixture.app, "POST", "/api/app/quick/hold", Some(json!({"hold": true}))).await;
    api(&fixture.app, "POST", "/api/app/quick/hold", Some(json!({"hold": false}))).await;
    let (status, _) = api(&fixture.app, "POST", "/api/app/test-notification", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(bridge.closes.load(Ordering::SeqCst), 1);
    assert_eq!(*bridge.holds.lock().unwrap_or_else(PoisonError::into_inner), [true, false]);
    assert_eq!(bridge.notified.load(Ordering::SeqCst), 1);

    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["app"]["host"], "desktop");
    assert_eq!(info["app"]["tray"], true);
    assert_eq!(info["app"]["shortcut_error"], "taken");
    assert_eq!(info["app"]["notification_click"], "conversation");
}

// ---- voice input ----

/// A stand-in for Windows voice typing.
struct FakeDictation {
    available: bool,
    result: Result<(), DictationError>,
    starts: AtomicUsize,
}

impl FakeDictation {
    fn new(available: bool, result: Result<(), DictationError>) -> Arc<Self> {
        Arc::new(Self { available, result, starts: AtomicUsize::new(0) })
    }
}

impl Dictation for FakeDictation {
    fn available(&self) -> bool {
        self.available
    }

    fn start(&self) -> Result<(), DictationError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.result.clone()
    }
}

fn with_dictation(fixture: &Fixture, dictation: &Arc<FakeDictation>) -> Router {
    router(fixture.state.clone().with_dictation(dictation.clone()))
}

#[tokio::test]
async fn dictation_opens_voice_typing_and_info_reports_the_route() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, Some(Arc::default()));
    let fake = FakeDictation::new(true, Ok(()));
    let app = with_dictation(&fixture, &fake);

    let (_, info) = api(&app, "GET", "/api/info", None).await;
    assert_eq!(info["voice"], json!({"enabled": true, "language": "auto", "windows": true}));
    let (status, body) = api(&app, "POST", "/api/app/dictation", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn dictation_is_refused_where_it_cannot_work() {
    let server = MockServer::start(vec![]).await;

    // Unsupported platform: the app exists but the PC cannot open voice typing.
    let fixture = fixture_with(&server, Some(Arc::default()));
    let fake = FakeDictation::new(false, Ok(()));
    let app = with_dictation(&fixture, &fake);
    let (_, info) = api(&app, "GET", "/api/info", None).await;
    assert_eq!(info["voice"]["windows"], false);
    let (status, body) = api(&app, "POST", "/api/app/dictation", None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);

    // A browser tab never offers the Windows route, even on a PC that has it.
    let browser = fixture_with(&server, None);
    let fake = FakeDictation::new(true, Ok(()));
    let app = with_dictation(&browser, &fake);
    let (_, info) = api(&app, "GET", "/api/info", None).await;
    assert_eq!(info["voice"]["windows"], false);

    // The Kairos window is not in front.
    let fixture = fixture_with(&server, Some(Arc::default()));
    let fake = FakeDictation::new(true, Err(DictationError::NotFocused));
    let (status, body) =
        api(&with_dictation(&fixture, &fake), "POST", "/api/app/dictation", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().expect("message").contains("맨 앞"), "{body}");

    // The key chord could not be sent.
    let fake = FakeDictation::new(true, Err(DictationError::Failed("boom".to_owned())));
    let (status, body) =
        api(&with_dictation(&fixture, &fake), "POST", "/api/app/dictation", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body["error"].as_str().expect("message").contains("boom"), "{body}");
}

#[tokio::test]
async fn dictation_waits_while_a_task_controls_the_screen() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, Some(Arc::default()));
    let fake = FakeDictation::new(true, Ok(()));
    let app = with_dictation(&fixture, &fake);

    let held = fixture.state.tasks().toolbox().desktop_lock.clone().try_lock_owned();
    let screen = held.expect("the screen is free");
    let (status, body) = api(&app, "POST", "/api/app/dictation", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().expect("message").contains("화면을 조작"), "{body}");
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);

    drop(screen);
    let (status, _) = api(&app, "POST", "/api/app/dictation", None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn voice_settings_have_defaults_validate_and_switch_the_endpoint_off() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, Some(Arc::default()));
    let fake = FakeDictation::new(true, Ok(()));
    let app = with_dictation(&fixture, &fake);

    let (_, view) = api(&app, "GET", "/api/config", None).await;
    assert_eq!(field(&view, "voice.enabled")["default"], true);
    assert_eq!(field(&view, "voice.enabled")["group"], "voice");
    assert_eq!(field(&view, "voice.language")["default"], "auto");
    assert_eq!(field(&view, "voice.language")["options"], json!(["auto", "ko-KR", "en-US"]));

    let (status, body) =
        api(&app, "PUT", "/api/config", Some(json!({"values": {"voice.language": "fr-FR"}}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["fields"]["voice.language"].is_string(), "{body}");

    let values = json!({"values": {"voice.language": "ko-KR", "voice.enabled": false}});
    let (status, body) = api(&app, "PUT", "/api/config", Some(values)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, info) = api(&app, "GET", "/api/info", None).await;
    assert_eq!(info["voice"], json!({"enabled": false, "language": "ko-KR", "windows": true}));
    let (status, body) = api(&app, "POST", "/api/app/dictation", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
}

// ---- settings ----

#[tokio::test]
async fn app_and_notification_settings_have_defaults_and_kinds() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    let (status, view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(field(&view, "app.close_to_tray")["default"], true);
    assert_eq!(field(&view, "app.autostart")["default"], false);
    assert_eq!(field(&view, "app.quick_shortcut")["default"], "Ctrl+Alt+Space");
    assert_eq!(field(&view, "app.quick_shortcut")["kind"], "shortcut");
    assert_eq!(field(&view, "app.quick_shortcut")["group"], "app");
    assert_eq!(field(&view, "notifications.quiet_hours")["kind"], "hours");
    assert_eq!(field(&view, "notifications.quiet_hours")["default"], "");
    assert_eq!(field(&view, "notifications.enabled")["group"], "notifications");
    for key in
        ["app.close_to_tray", "app.autostart", "app.quick_shortcut", "notifications.quiet_hours"]
    {
        assert_eq!(field(&view, key)["restart"], false, "{key} applies at once");
    }
}

#[tokio::test]
async fn old_config_files_without_the_new_sections_still_load_and_save() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    fs::create_dir_all(fixture.config_file().parent().expect("dir")).expect("cfg dir");
    fs::write(fixture.config_file(), "# mine\n[llm]\nmodel = \"claude-opus-5-5\"\n")
        .expect("write");
    let (status, view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(field(&view, "app.autostart")["value"], false);
    let (status, view) =
        api(&fixture.app, "PUT", "/api/config", Some(json!({"values": {"app.autostart": true}})))
            .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let text = fs::read_to_string(fixture.config_file()).expect("file");
    assert!(text.contains("# mine") && text.contains("autostart = true"), "{text}");
    let loaded = Config::from_toml_str(&text).expect("valid");
    assert!(loaded.app.autostart && loaded.app.close_to_tray);
}

#[tokio::test]
async fn saving_app_settings_validates_normalizes_and_tells_the_app() {
    let server = MockServer::start(vec![]).await;
    let bridge = Arc::new(FakeApp::default());
    let fixture = fixture_with(&server, Some(bridge.clone()));

    let (status, view) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {
            "app.quick_shortcut": "alt + ctrl + k",
            "app.close_to_tray": false,
            "notifications.quiet_hours": "22:00 - 08:00",
            "notifications.finished": false,
        }})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(field(&view, "app.quick_shortcut")["value"], "Ctrl+Alt+K");
    assert_eq!(field(&view, "notifications.quiet_hours")["value"], "22:00-08:00");
    assert_eq!(field(&view, "app.quick_shortcut")["pending"], false);
    {
        let applied = bridge.applied.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(applied.len(), 1);
        assert_eq!(applied[0].app.quick_shortcut, "Ctrl+Alt+K");
        assert!(!applied[0].app.close_to_tray);
        assert!(!applied[0].notifications.finished);
    }

    // An empty shortcut turns it off and is kept as empty; empty hours go back to the default.
    let (status, view) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"app.quick_shortcut": "", "notifications.quiet_hours": ""}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(field(&view, "app.quick_shortcut")["value"], "");
    let text = fs::read_to_string(fixture.config_file()).expect("file");
    assert!(text.contains("quick_shortcut = \"\""), "{text}");
    assert!(!text.contains("quiet_hours"), "{text}");
    assert_eq!(bridge.applied.lock().unwrap_or_else(PoisonError::into_inner).len(), 2);
}

#[tokio::test]
async fn bad_shortcuts_and_hours_are_refused_per_field_and_the_app_is_not_told() {
    let server = MockServer::start(vec![]).await;
    let bridge = Arc::new(FakeApp::default());
    let fixture = fixture_with(&server, Some(bridge.clone()));
    for (key, value) in [
        ("app.quick_shortcut", json!("Space")),
        ("app.quick_shortcut", json!("Ctrl+Alt+Esc")),
        ("app.quick_shortcut", json!("Ctrl+Nope")),
        ("app.quick_shortcut", json!(5)),
        ("notifications.quiet_hours", json!("late")),
        ("notifications.quiet_hours", json!("08:00-08:00")),
        ("notifications.quiet_hours", json!("25:00-26:00")),
        ("app.autostart", json!("yes")),
    ] {
        let (status, body) =
            api(&fixture.app, "PUT", "/api/config", Some(json!({"values": {key: value.clone()}})))
                .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}={value}");
        assert!(body["fields"][key].as_str().is_some_and(|m| !m.is_empty()), "{body}");
    }
    assert!(!fixture.config_file().exists(), "nothing was written");
    assert!(bridge.applied.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
}

// ---- the notify tool and the event stream ----

#[tokio::test]
async fn the_notify_tool_shows_in_the_timeline_and_reaches_the_event_stream() {
    let server = MockServer::start(vec![
        tool_reply(
            "n1",
            "notify",
            json!({"title": "Halfway\nthere", "body": "Built 3 of 6 files"}),
        ),
        // Too soon after the first note: refused, and nothing reaches the user.
        tool_reply("n2", "notify", json!({"title": "Again"})),
        text_reply("All done."),
    ])
    .await;
    let fixture = fixture_with(&server, None);
    let mut events = fixture.events();

    let id = start(&fixture, "Build everything").await;
    let snapshot = wait_for(&fixture.app, &id, status_is("completed")).await;

    let notices: Vec<&Value> = snapshot["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|e| e["type"] == "notice")
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["title"], "Halfway there");
    assert_eq!(notices[0]["body"], "Built 3 of 6 files");

    let results = &server.requests()[1].conversation()[2]["content"][0];
    assert_eq!(results["content"], "The user was notified.");
    let refused = &server.requests()[2].conversation()[4]["content"][0];
    assert_eq!(refused["is_error"], true);

    let seen = drain(&mut events);
    let kinds: Vec<&str> = seen.iter().map(|n| n.kind.as_str()).collect();
    assert_eq!(kinds, ["notice", "finished"], "{seen:?}");
    assert_eq!(seen[0].task_id, id);
    assert_eq!(seen[0].text, "Halfway there: Built 3 of 6 files");
    assert!(seen[0].show && seen[1].show);
    assert_eq!(seen[1].text, "All done.");
}

#[tokio::test]
async fn approvals_questions_and_the_end_of_a_task_reach_the_event_stream() {
    let server = MockServer::start(vec![
        tool_reply("q1", "ask_user", json!({"question": "Which year?"})),
        tool_reply("s1", "shell", json!({"command": "rm -rf build"})),
        kairos_llm::testing::report_reply(),
        text_reply("Cleaned."),
    ])
    .await;
    let fixture = fixture_with(&server, None);
    let mut events = fixture.events();
    let id = start(&fixture, "Clean up").await;

    let waiting = wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let request = waiting["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "question_asked")
        .expect("question")["id"]
        .as_u64()
        .expect("id");
    api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/answers/{request}"),
        Some(json!({"answer": "2026"})),
    )
    .await;
    let waiting = wait_for(&fixture.app, &id, status_is("waiting_approval")).await;
    let request = waiting["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "approval_requested")
        .expect("approval")["id"]
        .as_u64()
        .expect("id");
    api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/approvals/{request}"),
        Some(json!({"approved": false})),
    )
    .await;
    wait_for(&fixture.app, &id, status_is("completed")).await;

    let seen = drain(&mut events);
    let kinds: Vec<&str> = seen.iter().map(|n| n.kind.as_str()).collect();
    assert_eq!(kinds, ["question", "approval", "finished"], "{seen:?}");
    assert!(seen.iter().all(|n| n.show && n.task_id == id));
    assert_eq!(seen[0].text, "Which year?");
    assert!(seen[1].text.contains("rm -rf build"));
}

#[tokio::test]
async fn a_failed_task_is_announced_and_a_stopped_one_is_not() {
    let server = MockServer::start(vec![
        MockReply::status(400, "invalid_request_error", "bad request"),
        tool_reply("q1", "ask_user", json!({"question": "Which year?"})),
    ])
    .await;
    let fixture = fixture_with(&server, None);
    let mut events = fixture.events();
    let failing = start(&fixture, "This fails").await;
    wait_for(&fixture.app, &failing, status_is("failed")).await;
    let seen = drain(&mut events);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].kind, "failed");
    assert!(seen[0].show);

    let stopped = start(&fixture, "Wait for me").await;
    wait_for(&fixture.app, &stopped, status_is("waiting_answer")).await;
    drain(&mut events);
    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{stopped}/stop"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for(&fixture.app, &stopped, status_is("stopped")).await;
    assert!(drain(&mut events).is_empty(), "stopping is the user's own act");
}

#[tokio::test]
async fn settings_and_presence_decide_whether_an_event_is_shown() {
    let server = MockServer::start(vec![
        text_reply("One."),
        text_reply("Two."),
        text_reply("Three."),
        text_reply("Four."),
    ])
    .await;
    let fixture = fixture_with(&server, None);
    let mut events = fixture.events();

    // The user is looking at the conversation: still reported, but not to be shown.
    let first = start(&fixture, "one").await;
    let (status, _) =
        api(&fixture.app, "PUT", "/api/presence", Some(json!({"task": first, "focused": true})))
            .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for(&fixture.app, &first, status_is("completed")).await;
    let seen = drain(&mut events);
    // The task may have ended before the presence arrived; either way the stream has one event.
    assert_eq!(seen.len(), 1);

    // A page that lost the focus no longer suppresses.
    let second = start(&fixture, "two").await;
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"task": second, "focused": false})))
        .await;
    wait_for(&fixture.app, &second, status_is("completed")).await;
    let seen = drain(&mut events);
    assert!(seen[0].show);

    // Turning "finished" off keeps the event in the stream but marks it as not to show.
    let (status, _) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        // Saving settings brings back the default of title generation, which needs a reply.
        Some(json!({"values": {"notifications.finished": false, "llm.auto_title": false}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let third = start(&fixture, "three").await;
    wait_for(&fixture.app, &third, status_is("completed")).await;
    assert!(!drain(&mut events)[0].show);

    // And the master switch.
    let (status, body) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"notifications.finished": true, "notifications.enabled": false}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fourth = start(&fixture, "four").await;
    wait_for(&fixture.app, &fourth, status_is("completed")).await;
    assert!(!drain(&mut events)[0].show);
}

#[tokio::test]
async fn presence_that_names_the_open_conversation_suppresses_its_toast() {
    let server =
        MockServer::start(vec![tool_reply("q1", "ask_user", json!({"question": "Ok?"}))]).await;
    let fixture = fixture_with(&server, None);
    let mut events = fixture.events();
    let id = start(&fixture, "ask me").await;
    // Report before the question arrives: the task is waiting for the answer anyway.
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"task": id, "focused": true}))).await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let seen = drain(&mut events);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].kind, "question");
    assert!(!seen[0].show, "the user is looking at it");
}

#[tokio::test]
async fn the_event_stream_is_served_with_the_token_only() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    let request = Request::builder().uri("/api/notable").body(Body::empty()).expect("request");
    let response = fixture.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let request = Request::builder()
        .uri("/api/notable")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = fixture.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
}

#[tokio::test]
async fn tasks_report_counts_for_the_tray() {
    let server =
        MockServer::start(vec![tool_reply("q1", "ask_user", json!({"question": "Ok?"}))]).await;
    let fixture = fixture_with(&server, None);
    let counts = fixture.state.tasks().activity().counts();
    let id = start(&fixture, "ask me").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    assert_eq!(counts.borrow().waiting, 1);
    assert_eq!(counts.borrow().running, 0);
    api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await;
    wait_for(&fixture.app, &id, status_is("stopped")).await;
    assert_eq!(*counts.borrow(), kairos_server::Counts::default());
}

// ---- the optional new-version notice ----

/// Serves a fixed manifest and counts the requests.
struct FakeManifest {
    body: String,
    calls: Arc<AtomicUsize>,
}

impl kairos_server::ManifestFetcher for FakeManifest {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, String>> + Send + 'a>>
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body = self.body.clone().into_bytes();
        Box::pin(async move { Ok(body) })
    }
}

#[derive(Default)]
struct FakeBrowser(Mutex<Vec<String>>);

impl kairos_tools::mcp::oauth::BrowserOpener for FakeBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(url.to_owned());
        Ok(())
    }
}

const NEWER: &str =
    r#"{"version":"99.0.0","notes":"<b>Big</b> news","download_url":"https://example.com/get"}"#;

/// A fixture whose manifest fetch is a fake; the counter counts its requests.
async fn update_fixture(body: &str) -> (Fixture, Arc<FakeBrowser>, Arc<AtomicUsize>) {
    let server = MockServer::start(vec![]).await;
    let base = fixture_with(&server, None);
    let calls = Arc::new(AtomicUsize::new(0));
    let service = kairos_server::UpdateService::new(
        None,
        Box::new(FakeManifest { body: body.to_owned(), calls: calls.clone() }),
        kairos_core::VERSION,
    );
    let browser = Arc::new(FakeBrowser::default());
    let state = base.state.clone().with_update_service(service).with_browser(browser.clone());
    let fixture = Fixture { app: router(state.clone()), state, ..base };
    (fixture, browser, calls)
}

#[tokio::test]
async fn info_carries_the_version_commit_and_build_date() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    let (status, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["version"], kairos_core::VERSION);
    assert_eq!(info["commit"], kairos_core::GIT_COMMIT);
    assert_eq!(info["build_date"], kairos_core::BUILD_DATE);
    assert!(info["update_available"].is_null());
}

#[tokio::test]
async fn the_update_check_is_off_and_silent_by_default() {
    let (fixture, _browser, calls) = update_fixture(NEWER).await;
    let (_, view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(field(&view, "app.update_url")["default"], "");
    assert_eq!(field(&view, "app.update_url")["kind"], "url");
    assert_eq!(field(&view, "app.update_url")["restart"], false);
    let (status, update) = api(&fixture.app, "GET", "/api/update", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(update["state"], "off");
    assert_eq!(update["configured"], false);
    assert_eq!(update["current"], kairos_core::VERSION);
    // Even the button makes no request without an address.
    let (_, update) = api(&fixture.app, "POST", "/api/update/check", None).await;
    assert_eq!(update["state"], "off");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (status, _) = api(&fixture.app, "POST", "/api/update/open", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_saved_address_enables_the_check_and_a_newer_version_can_be_opened() {
    let (fixture, browser, calls) = update_fixture(NEWER).await;
    let put = |value: Value| {
        api(&fixture.app, "PUT", "/api/config", Some(json!({"values": {"app.update_url": value}})))
    };
    let (status, view) = put(json!("https://example.com/latest.json")).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(field(&view, "app.update_url")["value"], "https://example.com/latest.json");
    let (_, update) = api(&fixture.app, "GET", "/api/update", None).await;
    assert_eq!(update["state"], "unchecked");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "saving the setting asks nothing");

    let (_, update) = api(&fixture.app, "POST", "/api/update/check", None).await;
    assert_eq!(update["state"], "available", "{update}");
    assert_eq!(update["latest"]["version"], "99.0.0");
    assert_eq!(update["latest"]["notes"], "<b>Big</b> news");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["update_available"], "99.0.0");

    // The page cannot choose the address: the body is ignored.
    let (status, _) = api(
        &fixture.app,
        "POST",
        "/api/update/open",
        Some(json!({"url": "https://evil.example/"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        browser.0.lock().unwrap_or_else(PoisonError::into_inner).as_slice(),
        ["https://example.com/get"]
    );

    // Clearing the address turns it all off again.
    let (status, _) = put(Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let (_, update) = api(&fixture.app, "GET", "/api/update", None).await;
    assert_eq!(update["state"], "off");
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert!(info["update_available"].is_null());
}

#[tokio::test]
async fn update_addresses_that_are_not_https_are_refused() {
    let (fixture, _browser, calls) = update_fixture(NEWER).await;
    for bad in [
        json!("http://example.com/latest.json"),
        json!("ftp://example.com/x"),
        json!("example.com/latest.json"),
        json!("https://user:pw@example.com/x"),
        json!("https://exa mple.com/x"),
        json!(5),
    ] {
        let (status, body) = api(
            &fixture.app,
            "PUT",
            "/api/config",
            Some(json!({"values": {"app.update_url": bad.clone()}})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(body["fields"]["app.update_url"].as_str().is_some_and(|m| !m.is_empty()));
    }
    assert!(!fixture.config_file().exists());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
