//! The desktop-app side of the server over HTTP: the quit endpoint, app settings,
//! and the stream of events worth telling the user about.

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
    testing,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{
    AppBridge, AppInfo, AppState, ClientFactory, Dictation, DictationError, Notable, TaskManager,
    UpdateRefusal, UpdateState, UpdateStatus, WindowAction, WindowState, router,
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
    window: Mutex<(Vec<WindowAction>, bool)>,
    /// What the app says about its update; unsupported unless a test says otherwise.
    update: Mutex<UpdateStatus>,
    checks: AtomicUsize,
    installs: AtomicUsize,
}

impl FakeApp {
    fn with_update(status: UpdateStatus) -> Arc<Self> {
        Arc::new(Self { update: Mutex::new(status), ..Self::default() })
    }

    fn set_update(&self, change: impl FnOnce(&mut UpdateStatus)) {
        change(&mut self.update.lock().unwrap_or_else(PoisonError::into_inner));
    }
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
            custom_frame: true,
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

    fn window(&self, action: Option<WindowAction>) -> Result<WindowState, String> {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(action) = action {
            window.0.push(action);
            if action == WindowAction::ToggleMaximize {
                window.1 = !window.1;
            }
        }
        Ok(WindowState { maximized: window.1 })
    }

    fn update_status(&self) -> UpdateStatus {
        self.update.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn check_update(&self) -> Result<(), UpdateRefusal> {
        let mut status = self.update.lock().unwrap_or_else(PoisonError::into_inner);
        if !status.supported {
            return Err(UpdateRefusal::Unsupported);
        }
        self.checks.fetch_add(1, Ordering::SeqCst);
        status.state = UpdateState::Checking;
        Ok(())
    }

    fn install_update(&self) -> Result<(), UpdateRefusal> {
        let mut status = self.update.lock().unwrap_or_else(PoisonError::into_inner);
        if !status.supported {
            return Err(UpdateRefusal::Unsupported);
        }
        if status.state != UpdateState::Available {
            return Err(UpdateRefusal::NothingToInstall);
        }
        self.installs.fetch_add(1, Ordering::SeqCst);
        status.state = UpdateState::Downloading;
        status.progress = Some(0);
        Ok(())
    }
}

/// A bridge that implements only what it must: the update methods keep their defaults.
struct MinimalApp;

impl AppBridge for MinimalApp {
    fn info(&self) -> AppInfo {
        AppInfo { host: "desktop".to_owned(), ..AppInfo::default() }
    }
    fn apply_config(&self, _config: &Config) {}
    fn quit(&self) {}
    fn quick_close(&self) {}
    fn quick_hold(&self, _hold: bool) {}
    fn test_notification(&self) -> Result<(), String> {
        Ok(())
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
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
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        won_per_usd: 1400.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: Vec::new(),
        submit_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        conversation_context: Default::default(),
        max_images: 20,
        memory_approval: MemoryApproval::Guarded,
        security: Default::default(),
    }
}

fn manager(root: &Path, factory: ClientFactory) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(settings(), testing::toolbox(), dirs, root.join("work"), factory)
        .with_config(Config::default(), root.join("cfg").join("config.toml"))
}

fn fixture_with(server: &MockServer, bridge: Option<Arc<FakeApp>>) -> Fixture {
    fixture_with_bridge(server, bridge.map(|bridge| bridge as Arc<dyn AppBridge>))
}

fn fixture_with_bridge(server: &MockServer, bridge: Option<Arc<dyn AppBridge>>) -> Fixture {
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
    // The default folder of jobs.
    fs::create_dir_all(temp.path().join("work")).expect("workdir");
    let mut state = AppState::new(manager(temp.path(), factory), TOKEN.to_owned());
    if let Some(bridge) = bridge {
        state = state.with_app(bridge);
    }
    Fixture { _temp: temp, app: router(state.clone()), state }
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

/// Opens a job the way the desk does, and returns its id.
async fn start(fixture: &Fixture, goal: &str) -> String {
    fixture.state.tasks().start_job(goal, "").expect("job").id
}

/// The number of the card the owner answers next.
async fn card(fixture: &Fixture) -> u64 {
    let (_, state) = api(&fixture.app, "GET", "/api/thread/state", None).await;
    state["pending"][0]["id"].as_u64().expect("a card")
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
        ("GET", "/api/app/window", None),
        ("POST", "/api/app/window", Some(json!({"action": "minimize"}))),
        ("POST", "/api/app/update/check", None),
        ("POST", "/api/app/update/install", None),
    ] {
        let (status, body) = api(&fixture.app, method, path, body).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
        assert!(
            body["error"].as_str().expect("message").contains("Kairos 앱에서 진행 필요"),
            "{body}"
        );
    }
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["app"]["host"], "browser");
    for key in [
        "tray",
        "autostart",
        "quick_entry",
        "native_notifications",
        "screen_indicator",
        "quit",
        "custom_frame",
    ] {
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

#[tokio::test]
async fn the_page_title_bar_moves_the_window_through_the_app() {
    let server = MockServer::start(vec![]).await;
    let bridge = Arc::new(FakeApp::default());
    let fixture = fixture_with(&server, Some(bridge.clone()));

    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["app"]["custom_frame"], true);
    let (status, state) = api(&fixture.app, "GET", "/api/app/window", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["maximized"], false);
    for action in ["minimize", "toggle_maximize", "drag", "close"] {
        let (status, _) =
            api(&fixture.app, "POST", "/api/app/window", Some(json!({"action": action}))).await;
        assert_eq!(status, StatusCode::OK, "{action}");
    }
    let (_, state) = api(&fixture.app, "GET", "/api/app/window", None).await;
    assert_eq!(state["maximized"], true);
    let (status, _) =
        api(&fixture.app, "POST", "/api/app/window", Some(json!({"action": "fullscreen"}))).await;
    assert!(status.is_client_error(), "{status}");
    assert_eq!(
        bridge.window.lock().unwrap_or_else(PoisonError::into_inner).0,
        [
            WindowAction::Minimize,
            WindowAction::ToggleMaximize,
            WindowAction::Drag,
            WindowAction::Close
        ]
    );
}

// ---- updates of the app ----

fn update_available(version: &str) -> UpdateStatus {
    UpdateStatus {
        supported: true,
        state: UpdateState::Available,
        latest: Some(version.to_owned()),
        notes: Some("고친 점".to_owned()),
        checked_at: Some("2026-12-09T05:00:00+00:00".to_owned()),
        ..UpdateStatus::default()
    }
}

#[tokio::test]
async fn a_browser_tab_and_a_build_without_the_key_cannot_update() {
    let server = MockServer::start(vec![]).await;

    // A browser tab: the status reads as unsupported rather than failing.
    let browser = fixture_with(&server, None);
    let (status, update) = api(&browser.app, "GET", "/api/app/update", None).await;
    assert_eq!(status, StatusCode::OK, "{update}");
    assert_eq!(update["supported"], false);
    assert_eq!(update["state"], "idle");
    assert_eq!(update["current"], kairos_core::VERSION);
    assert_eq!(update["auto_check"], true);
    let (_, info) = api(&browser.app, "GET", "/api/info", None).await;
    assert_eq!(info["update"]["supported"], false);

    // The app built without the update key, through the trait's defaults.
    let app = fixture_with_bridge(&server, Some(Arc::new(MinimalApp)));
    let (_, update) = api(&app.app, "GET", "/api/app/update", None).await;
    assert_eq!(update["supported"], false);
    for path in ["/api/app/update/check", "/api/app/update/install"] {
        let (status, body) = api(&app.app, "POST", path, None).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
        assert!(body["error"].as_str().expect("message").contains("GitHub 릴리스"), "{body}");
    }
}

#[tokio::test]
async fn checking_and_installing_go_through_the_app() {
    let server = MockServer::start(vec![]).await;
    let bridge = FakeApp::with_update(UpdateStatus {
        supported: true,
        state: UpdateState::UpToDate,
        ..UpdateStatus::default()
    });
    let fixture = fixture_with(&server, Some(bridge.clone()));

    let (status, update) = api(&fixture.app, "POST", "/api/app/update/check", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{update}");
    assert_eq!(update["state"], "checking");
    assert_eq!(update["current"], kairos_core::VERSION, "the server fills in the version");
    assert_eq!(bridge.checks.load(Ordering::SeqCst), 1);

    // Nothing newer is known yet.
    bridge.set_update(|status| status.state = UpdateState::UpToDate);
    let (status, body) = api(&fixture.app, "POST", "/api/app/update/install", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().expect("message").contains("먼저 업데이트 확인"), "{body}");
    assert_eq!(bridge.installs.load(Ordering::SeqCst), 0);

    bridge.set_update(|status| *status = update_available("0.2.0"));
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["update"]["state"], "available");
    assert_eq!(info["update"]["latest"], "0.2.0");
    assert_eq!(info["update"]["notes"], "고친 점");
    let (status, update) = api(&fixture.app, "POST", "/api/app/update/install", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{update}");
    assert_eq!(update["state"], "downloading");
    assert_eq!(update["progress"], 0);
    assert_eq!(bridge.installs.load(Ordering::SeqCst), 1);
    assert_eq!(bridge.quits.load(Ordering::SeqCst), 0, "quitting is the app's part");
}

#[tokio::test]
async fn installing_waits_for_running_work_but_not_for_a_question() {
    let server = MockServer::start(vec![
        tool_reply("q1", "ask_user", json!({"question": "Which year?"})),
        text_reply("Waiting."),
        MockReply::Delayed(Duration::from_secs(30), Box::new(text_reply("Done."))),
    ])
    .await;
    let bridge = FakeApp::with_update(update_available("0.2.0"));
    let fixture = fixture_with(&server, Some(bridge.clone()));

    // A job parked on a question waits just as well across the restart; it does not block.
    let asking = start(&fixture, "Ask me").await;
    wait_for(&fixture.app, &asking, status_is("waiting_answer")).await;
    let (status, body) = api(&fixture.app, "POST", "/api/app/update/install", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(bridge.installs.load(Ordering::SeqCst), 1);

    // A job at work would be cut off.
    bridge.set_update(|status| *status = update_available("0.2.0"));
    let busy = start(&fixture, "Take your time").await;
    wait_for(&fixture.app, &busy, status_is("running")).await;
    let (status, body) = api(&fixture.app, "POST", "/api/app/update/install", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().expect("message").contains("하고 있는 일"), "{body}");
    assert_eq!(bridge.installs.load(Ordering::SeqCst), 1);
    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{busy}/stop"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for(&fixture.app, &busy, status_is("stopped")).await;
}

#[tokio::test]
async fn the_automatic_check_is_a_setting_that_reaches_the_app() {
    let server = MockServer::start(vec![]).await;
    let bridge = FakeApp::with_update(UpdateStatus { supported: true, ..UpdateStatus::default() });
    let fixture = fixture_with(&server, Some(bridge.clone()));

    let (_, view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(field(&view, "app.update_check")["default"], true);
    assert_eq!(field(&view, "app.update_check")["kind"], "bool");
    assert_eq!(field(&view, "app.update_check")["group"], "app");
    assert_eq!(field(&view, "app.update_check")["restart"], false);

    let values = json!({"values": {"app.update_check": false}});
    let (status, view) = api(&fixture.app, "PUT", "/api/config", Some(values)).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(!bridge.applied.lock().unwrap_or_else(PoisonError::into_inner)[0].app.update_check);
    let (_, update) = api(&fixture.app, "GET", "/api/app/update", None).await;
    assert_eq!(update["auto_check"], false);
    let text = fs::read_to_string(fixture.config_file()).expect("file");
    assert!(text.contains("update_check = false"), "{text}");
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
    assert!(body["error"].as_str().expect("message").contains("화면 사용 중"), "{body}");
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
    assert_eq!(field(&view, "app.autostart")["default"], true, "on by default");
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
    assert_eq!(field(&view, "app.autostart")["value"], true, "on by default");
    let (status, view) =
        api(&fixture.app, "PUT", "/api/config", Some(json!({"values": {"app.autostart": false}})))
            .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let text = fs::read_to_string(fixture.config_file()).expect("file");
    assert!(text.contains("# mine") && text.contains("autostart = false"), "{text}");
    let loaded = Config::from_toml_str(&text).expect("valid");
    assert!(!loaded.app.autostart && loaded.app.close_to_tray, "the off switch holds");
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

#[tokio::test]
async fn the_model_picker_gets_a_description_of_every_offered_model() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    let (status, view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let options = view["model_options"].as_array().expect("model options");
    let ids: Vec<&Value> = options.iter().map(|option| &option["id"]).collect();
    assert_eq!(ids, view["models"].as_array().expect("models").iter().collect::<Vec<_>>());
    let opus = options.iter().find(|o| o["id"] == "claude-opus-5-5").expect("the default model");
    assert_eq!(opus["name"], "Claude Opus 5.5");
    assert_eq!(opus["recommended"], true);
    assert_eq!(opus["cost_ratio"], 1.0);
    assert_eq!(opus["efforts"], json!(["low", "medium", "high", "xhigh", "max"]));
    for key in [
        "llm.model",
        "llm.effort",
        "llm.max_tokens",
        "llm.compact_at_tokens",
        "llm.refusal_fallback",
        "budget.daily_usd",
        "budget.per_task_usd",
        "budget.won_per_usd",
    ] {
        assert_eq!(field(&view, key)["restart"], false, "{key} applies at once");
    }
}

#[tokio::test]
async fn model_and_budget_changes_are_checked_per_field_and_apply_at_once() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    let put =
        |values: Value| api(&fixture.app, "PUT", "/api/config", Some(json!({"values": values})));

    // The per-task limit may not pass the day's, whichever of the two changes.
    let (status, body) = put(json!({"budget.daily_usd": 4.0})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["fields"]["budget.per_task_usd"], "한 일 한도는 하루 한도보다 클 수 없음.");
    let (status, body) =
        put(json!({"budget.daily_usd": 0, "budget.per_task_usd": -1, "llm.effort": "huge"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    for key in ["budget.daily_usd", "budget.per_task_usd", "llm.effort"] {
        assert!(body["fields"][key].as_str().is_some_and(|m| !m.is_empty()), "{key}: {body}");
    }
    let (status, body) = put(json!({"llm.model": "claude-haiku-4-5"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a model Kairos cannot serve: {body}");
    assert!(body["fields"]["llm.model"].is_string(), "{body}");
    assert!(!fixture.config_file().exists(), "nothing was written");

    let (status, view) = put(json!({
        "llm.model": "claude-sonnet-5-5",
        "llm.effort": "medium",
        "budget.daily_usd": 10.0,
        "budget.per_task_usd": 2.5,
        "budget.won_per_usd": 1500.0,
    }))
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(field(&view, "budget.daily_usd")["value"], 10.0);
    assert_eq!(field(&view, "budget.daily_usd")["pending"], false);
    let text = fs::read_to_string(fixture.config_file()).expect("file");
    let saved = Config::from_toml_str(&text).expect("valid");
    assert_eq!(saved.llm.model, "claude-sonnet-5-5");
    assert_eq!(saved.llm.effort, Effort::Medium);

    // The running settings follow without a restart: the spending page reads them.
    let (_, usage) = api(&fixture.app, "GET", "/api/usage?days=1", None).await;
    assert_eq!(usage["daily_limit_usd"], 10.0);
    assert_eq!(usage["per_task_usd"], 2.5);
    assert_eq!(usage["won_per_usd"], 1500.0);
    let settings = fixture.state.tasks().settings();
    assert_eq!(settings.model, "claude-sonnet-5-5");
    assert_eq!(settings.effort, Effort::Medium);
}

// ---- the event stream ----

#[tokio::test]
async fn approvals_questions_and_the_end_of_a_task_reach_the_event_stream() {
    let server = MockServer::start(vec![
        tool_reply("q1", "ask_user", json!({"question": "Which year?"})),
        text_reply("Waiting for the answer."),
        // Code on the command line that cannot be checked always asks.
        tool_reply("s1", "shell", json!({"command": "python -c \"import mylib; mylib.run()\""})),
        tool_reply(
            "r1",
            "report",
            json!({"status": "blocked", "did": "Asked to run it.", "evidence": [], "not_verified": [], "pending": ["D-2"], "files": []}),
        ),
        text_reply("Waiting for the approval."),
        // Declined: the resumed run leaves it.
        text_reply("Cleaned."),
    ])
    .await;
    let fixture = fixture_with(&server, None);
    let mut events = fixture.events();
    let id = start(&fixture, "Clean up").await;

    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let request = card(&fixture).await;
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{request}/answer"),
        Some(json!({"answer": "2026"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for(&fixture.app, &id, status_is("waiting_approval")).await;
    let request = card(&fixture).await;
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{request}/approve"),
        Some(json!({"approved": false})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for(&fixture.app, &id, status_is("completed")).await;

    let seen = drain(&mut events);
    let kinds: Vec<&str> = seen.iter().map(|n| n.kind.as_str()).collect();
    assert_eq!(kinds, ["question", "approval", "finished"], "{seen:?}");
    assert!(seen.iter().all(|n| n.show && n.task_id == id));
    assert_eq!(seen[0].text, "Which year?");
    assert!(seen[1].text.contains("mylib.run()"));
}

#[tokio::test]
async fn a_failed_task_is_announced_and_a_stopped_one_is_not() {
    let server = MockServer::start(vec![
        MockReply::status(400, "invalid_request_error", "bad request"),
        tool_reply("q1", "ask_user", json!({"question": "Which year?"})),
        text_reply("Waiting."),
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
        Some(json!({"values": {"notifications.finished": false}})),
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
    let server = MockServer::start(vec![
        tool_reply("q1", "ask_user", json!({"question": "Ok?"})),
        text_reply("Waiting."),
    ])
    .await;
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
    let server = MockServer::start(vec![
        tool_reply("q1", "ask_user", json!({"question": "Ok?"})),
        text_reply("Waiting."),
    ])
    .await;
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

// ---- build information ----

#[tokio::test]
async fn info_carries_the_version_commit_and_build_date() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture_with(&server, None);
    let (status, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["version"], kairos_core::VERSION);
    assert_eq!(info["commit"], kairos_core::GIT_COMMIT);
    assert_eq!(info["build_date"], kairos_core::BUILD_DATE);
    assert!(info.get("update_available").is_none(), "the update notice is gone");
}
