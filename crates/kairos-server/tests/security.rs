//! The security section's data, the guard on requests that change something,
//! and what a change made behind Kairos's back looks like in a conversation.

use std::{fs, path::Path, sync::Arc, time::Duration};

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
        ApprovalCategory, DesktopApproval, Effort, IsolationMode, McpApproval, MemoryApproval,
        NotificationsConfig, ShellApproval,
    },
    security, testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, ClientFactory, TaskManager, TokenMode, router};
use kairos_tools::{testing::RecordingIsolation, trust};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const GUARD: &str = "fedcba9876543210fedcba9876543210";

/// Tests that start runs take turns: "a task is running" is one flag for the whole process.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn settings() -> Settings {
    Settings {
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
        desktop_approval: DesktopApproval::AskOnce,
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
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    app: Router,
    state: AppState,
}

impl Fixture {
    fn data(&self) -> std::path::PathBuf {
        self.temp.path().join("data")
    }
}

fn build(
    server: Option<&MockServer>,
    settings: Settings,
    toolbox: Toolbox,
    configure: impl FnOnce(AppState) -> AppState,
) -> Fixture {
    build_with_config(server, settings, toolbox, Config::default(), configure)
}

fn build_with_config(
    server: Option<&MockServer>,
    settings: Settings,
    toolbox: Toolbox,
    config: Config,
    configure: impl FnOnce(AppState) -> AppState,
) -> Fixture {
    let base_url = server.map(|s| s.base_url.clone()).unwrap_or_default();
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
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("dirs");
    let manager = TaskManager::new(settings, toolbox, dirs, temp.path().join("work"), factory, 5)
        .with_desktop_support(None)
        .with_config(config, temp.path().join("cfg").join("config.toml"));
    let state = configure(AppState::new(manager, TOKEN.to_owned()));
    Fixture { app: router(state.clone()), state, temp }
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
    guard: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    if let Some(guard) = guard {
        request = request.header("X-Kairos-Guard", guard);
    }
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

// ---- the guard ----

#[tokio::test]
async fn requests_that_change_something_need_the_guard_secret_when_there_is_one() {
    let fixture = build(None, settings(), testing::toolbox(), |state| {
        state.with_guard(GUARD.to_owned()).with_token_mode(TokenMode::File)
    });
    let app = &fixture.app;
    // Reading needs only the token.
    assert_eq!(call(app, "GET", "/api/info", None, None).await.0, StatusCode::OK);
    assert_eq!(call(app, "GET", "/api/security", None, None).await.0, StatusCode::OK);
    // Approving, changing settings, deleting a rule, starting a task: refused without the guard,
    // let through (to a 404 or other answer of their own) with it.
    for (method, path, body) in [
        ("POST", "/api/tasks/nope/approvals/1", Some(json!({"approved": true}))),
        ("PUT", "/api/config", Some(json!({"values": {}}))),
        ("DELETE", "/api/rules/nope", None),
        ("POST", "/api/tasks", Some(json!({"prompt": "hi"}))),
        ("PUT", "/api/key", Some(json!({"key": "x"}))),
        ("POST", "/api/security/changes/987654/resolve", Some(json!({"action": "keep"}))),
    ] {
        let (status, _) = call(app, method, path, body.clone(), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        let (status, _) = call(app, method, path, body.clone(), Some("wrong")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} with a wrong secret");
        let (status, _) = call(app, method, path, body, Some(GUARD)).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{method} {path} with the secret");
    }
    // What the page must always be able to do needs no second secret.
    let (status, _) =
        call(app, "PUT", "/api/presence", Some(json!({"task": null, "focused": true})), None).await;
    assert_ne!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(app, "POST", "/api/tasks/nope/stop", None, None).await;
    assert_ne!(status, StatusCode::FORBIDDEN);
    // A wrong token is still refused first.
    let request = Request::builder().uri("/api/info").body(Body::empty()).expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn without_a_guard_the_token_alone_works_as_before() {
    let fixture = build(None, settings(), testing::toolbox(), |state| state);
    let (status, _) = call(
        &fixture.app,
        "POST",
        "/api/tasks/nope/approvals/1",
        Some(json!({"approved": true})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---- what is reported ----

#[tokio::test]
async fn info_reports_token_handling_and_protections() {
    let memory = build(None, settings(), testing::toolbox(), |state| state);
    let (_, info) = call(&memory.app, "GET", "/api/info", None, None).await;
    let security = &info["security"];
    assert_eq!(security["token"], json!({"mode": "memory", "guard": false, "env_override": false}));
    assert_eq!(security["classifier"], "extended");
    assert_eq!(security["protect_state"], true);
    assert_eq!(security["tamper_check"], true);
    assert_eq!(security["open_changes"], 0);

    let file = build(None, settings(), testing::toolbox(), |state| {
        state.with_guard(GUARD.to_owned()).with_token_mode(TokenMode::File)
    });
    let (_, info) = call(&file.app, "GET", "/api/info", None, None).await;
    assert_eq!(info["security"]["token"]["mode"], "file");
    assert_eq!(info["security"]["token"]["guard"], true);
    let (_, view) = call(&file.app, "GET", "/api/security", None, None).await;
    let labels: Vec<&str> = view["locations"]
        .as_array()
        .expect("locations")
        .iter()
        .map(|l| l["label"].as_str().unwrap_or(""))
        .collect();
    assert!(
        labels.contains(&"접근 토큰 파일") && labels.contains(&"Kairos 데이터 폴더"),
        "{labels:?}"
    );
    let (_, view) = call(&memory.app, "GET", "/api/security", None, None).await;
    let token_line = view["locations"]
        .as_array()
        .expect("locations")
        .iter()
        .find(|l| l["label"] == "접근 토큰")
        .expect("token location");
    assert!(token_line["path"].as_str().expect("path").contains("메모리"));
}

#[tokio::test]
async fn info_reports_isolation_in_each_state() {
    // Not available: the default toolbox has none.
    let none = build(None, settings(), testing::toolbox(), |state| state);
    let (_, info) = call(&none.app, "GET", "/api/info", None, None).await;
    let isolation = &info["security"]["isolation"];
    assert_eq!(isolation["status"], "unavailable");
    assert_eq!(isolation["active"], false);
    assert_eq!(isolation["mode"], "auto");
    assert!(isolation["detail"].as_str().expect("detail").contains("격리 없이"));

    // Available through an injected backend.
    let toolbox = Toolbox { isolation: RecordingIsolation::available(), ..testing::toolbox() };
    let on = build(None, settings(), toolbox.clone(), |state| state);
    let (_, info) = call(&on.app, "GET", "/api/info", None, None).await;
    let isolation = &info["security"]["isolation"];
    assert_eq!(isolation["status"], "available");
    assert_eq!(isolation["active"], true);
    assert_eq!(isolation["network"], "allow");
    assert!(isolation["detail"].as_str().expect("detail").contains("격리 밖에서 실행"));

    // Turned off in the settings although the PC supports it.
    let mut off_settings = settings();
    off_settings.security.isolation = IsolationMode::Off;
    let off = build(None, off_settings, toolbox, |state| state);
    let (_, info) = call(&off.app, "GET", "/api/info", None, None).await;
    let isolation = &info["security"]["isolation"];
    assert_eq!(isolation["status"], "off");
    assert_eq!(isolation["active"], false);
    assert_eq!(isolation["mode"], "off");
}

#[tokio::test]
async fn the_security_settings_can_be_read_and_changed() {
    let fixture = build(None, settings(), testing::toolbox(), |state| state);
    let (status, view) = call(&fixture.app, "GET", "/api/config", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let field = |key: &str| {
        view["fields"]
            .as_array()
            .expect("fields")
            .iter()
            .find(|f| f["key"] == key)
            .cloned()
            .unwrap_or_else(|| panic!("{key}"))
    };
    assert_eq!(field("policy.classifier")["options"], json!(["extended", "basic"]));
    assert_eq!(field("policy.isolation_network")["default"], "allow");
    assert_eq!(field("policy.isolation")["restart"], true);
    let (status, saved) = call(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"policy.classifier": "basic", "policy.tamper_check": false, "policy.isolation_network": "deny"}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, info) = call(&fixture.app, "GET", "/api/info", None, None).await;
    assert_eq!(info["security"]["classifier"], "basic");
    assert_eq!(info["security"]["tamper_check"], false);
    assert_eq!(info["security"]["isolation"]["network"], "deny");
    let (status, error) = call(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"policy.isolation_hosts": ["bad host!"]}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
}

#[tokio::test]
async fn turning_isolation_on_needs_a_restart_but_turning_it_off_does_not() {
    let config = Config::from_toml_str("[policy]\nisolation = \"off\"\n").expect("config");
    let mut running = settings();
    running.security.isolation = IsolationMode::Off;
    let toolbox = Toolbox { isolation: RecordingIsolation::available(), ..testing::toolbox() };
    let fixture = build_with_config(None, running, toolbox, config, |state| state);
    let (status, view) = call(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"policy.isolation": "auto"}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["pending_restart"], json!(["policy.isolation"]));
    let (_, info) = call(&fixture.app, "GET", "/api/info", None, None).await;
    assert_eq!(info["security"]["isolation"]["mode"], "off", "not in effect until the restart");

    // The other way round takes effect at once.
    let fixture = build(
        None,
        settings(),
        Toolbox { isolation: RecordingIsolation::available(), ..testing::toolbox() },
        |state| state,
    );
    let (_, info) = call(&fixture.app, "GET", "/api/info", None, None).await;
    assert_eq!(info["security"]["isolation"]["active"], true);
    let (status, _) = call(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"policy.isolation": "off"}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, info) = call(&fixture.app, "GET", "/api/info", None, None).await;
    assert_eq!(info["security"]["isolation"]["active"], false);
}

// ---- changes nobody announced ----

fn rules_path(fixture: &Fixture) -> std::path::PathBuf {
    fixture.data().join("approval-rules.json")
}

#[tokio::test]
async fn an_untrusted_change_can_be_viewed_restored_or_kept_through_the_api() {
    let _turn = SERIAL.lock().await;
    let fixture = build(None, settings(), testing::toolbox(), |state| state);
    let path = rules_path(&fixture);
    fs::write(&path, "{\"rules\":[]}").expect("rules");
    let paths = security::register(fixture.state.tasks().dirs(), None);
    trust::watch(trust::Kind::Rules, &path);
    // Re-record what the file holds now: the manager recorded it before it existed.
    trust::note_write(&path);
    let (_task, _) = trust::task_started();
    fs::write(&path, "{\"rules\":[{\"kind\":\"screen\"}]}").expect("tamper");
    let reports = trust::scan(&paths);
    let [trust::Report::Tampered(change)] = reports.as_slice() else { panic!("{reports:?}") };

    let (_, info) = call(&fixture.app, "GET", "/api/info", None, None).await;
    assert_eq!(info["security"]["open_changes"], 1);
    let (_, view) = call(&fixture.app, "GET", "/api/security", None, None).await;
    assert_eq!(view["open"][0]["id"], change.id);
    assert_eq!(view["open"][0]["kind"], "rules");
    assert_eq!(view["open"][0]["kind_label"], "승인 규칙");
    assert_eq!(view["open"][0]["can_restore"], true);

    let (status, diff) =
        call(&fixture.app, "GET", &format!("/api/security/changes/{}", change.id), None, None)
            .await;
    assert_eq!(status, StatusCode::OK);
    assert!(diff["text"].as_str().expect("text").contains("screen"));

    let (status, _) = call(
        &fixture.app,
        "POST",
        &format!("/api/security/changes/{}/resolve", change.id),
        Some(json!({"action": "restore"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(fs::read_to_string(&path).expect("rules"), "{\"rules\":[]}");
    let (_, view) = call(&fixture.app, "GET", "/api/security", None, None).await;
    assert_eq!(view["open"], json!([]));
    // The decision is in the log.
    assert!(
        view["events"]
            .as_array()
            .expect("events")
            .iter()
            .any(|e| e["event"] == "restored" && e["kind"] == "rules")
    );

    // A second try (or an unknown change) says so.
    let (status, error) = call(
        &fixture.app,
        "POST",
        &format!("/api/security/changes/{}/resolve", change.id),
        Some(json!({"action": "keep"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    let (status, _) = call(&fixture.app, "GET", "/api/security/changes/987654", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &fixture.app,
        "POST",
        "/api/security/changes/987654/resolve",
        Some(json!({"action": "explode"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // And keeping one adopts it.
    fs::write(&path, "{\"rules\":[1]}").expect("tamper again");
    let reports = trust::scan(&paths);
    let [trust::Report::Tampered(second)] = reports.as_slice() else { panic!("{reports:?}") };
    let (status, _) = call(
        &fixture.app,
        "POST",
        &format!("/api/security/changes/{}/resolve", second.id),
        Some(json!({"action": "keep"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(fs::read_to_string(&path).expect("rules"), "{\"rules\":[1]}");
    assert!(!trust::is_untrusted(&path));
}

fn edit_command(relative: &str, content: &str) -> String {
    let (dir, file) = relative.rsplit_once('/').unwrap_or((".", relative));
    if cfg!(windows) {
        format!("$d='{dir}'; $f='{file}'; Set-Content -Path \"$d/$f\" -Value '{content}'")
    } else {
        format!("d='{dir}'; f='{file}'; printf '%s' '{content}' > \"$d/$f\"")
    }
}

async fn wait_for(app: &Router, id: &str, done: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..500 {
        let (_, snapshot) = call(app, "GET", &format!("/api/tasks/{id}"), None, None).await;
        if done(&snapshot) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("task {id} did not reach the expected state");
}

#[tokio::test]
async fn a_tamper_shows_in_the_timeline_notifies_even_in_quiet_hours_and_can_be_resolved() {
    let _turn = SERIAL.lock().await;
    let command = edit_command("../data/schedules.json", "[]");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![json!({"type": "tool_use", "id": "toolu_1", "name": "shell", "input": {"command": command}})],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "done"})], "end_turn"))])
    .await;
    let fixture = build(Some(&server), settings(), testing::toolbox(), |state| state);
    // Every notification is switched off, and it is the middle of the quiet hours.
    fixture.state.tasks().activity().set_settings(NotificationsConfig {
        enabled: false,
        quiet_hours: "00:00-23:59".to_owned(),
        ..NotificationsConfig::default()
    });
    let mut notable = fixture.state.tasks().activity().subscribe();
    let workdir = fixture.temp.path().join("work");
    let (status, summary) = call(
        &fixture.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "go", "workdir": workdir.display().to_string()})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    let id = summary["id"].as_str().expect("id").to_owned();
    let snapshot = wait_for(&fixture.app, &id, |s| {
        s["events"].as_array().into_iter().flatten().any(|e| e["type"] == "tamper")
            || s["task"]["status"] == "waiting_approval"
    })
    .await;
    // The edit target is outside the working folder, so it asks first; approve it.
    let snapshot = if snapshot["task"]["status"] == "waiting_approval" {
        let request = snapshot["events"]
            .as_array()
            .expect("events")
            .iter()
            .find(|e| e["type"] == "approval_requested")
            .expect("approval")
            .clone();
        let (status, _) = call(
            &fixture.app,
            "POST",
            &format!("/api/tasks/{id}/approvals/{}", request["id"]),
            Some(json!({"approved": true})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        wait_for(&fixture.app, &id, |s| s["task"]["status"] == "completed").await
    } else {
        snapshot
    };
    let tamper = snapshot["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "tamper")
        .cloned()
        .expect("a tamper event");
    assert_eq!(tamper["kind"], "schedules");
    assert_eq!(tamper["can_restore"], true);

    // The notification was announced although everything is off and it is quiet.
    let mut found = None;
    while let Ok(event) = notable.try_recv() {
        if event.kind == "security" {
            found = Some(event);
        }
    }
    let event = found.expect("a security notification");
    assert!(event.show, "never held back: {event:?}");
    assert!(event.text.contains("예약"), "{}", event.text);

    // The user decides; the conversation's log records it.
    let change_id = tamper["id"].as_u64().expect("id");
    let (status, error) = call(
        &fixture.app,
        "POST",
        &format!("/api/security/changes/{change_id}/resolve"),
        Some(json!({"action": "restore"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{error} {tamper}");
    let (_, snapshot) = call(&fixture.app, "GET", &format!("/api/tasks/{id}"), None, None).await;
    let resolved = snapshot["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "tamper_resolved")
        .cloned()
        .expect("resolved event");
    assert_eq!(resolved["outcome"], "restored");
    assert!(
        !Path::new(&fixture.data().join("schedules.json")).exists(),
        "the earlier state was no file"
    );
}
