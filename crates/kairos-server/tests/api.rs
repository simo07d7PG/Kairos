//! HTTP API tests against a scripted Messages API.

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use kairos_core::{
    DataDirs,
    agent::Settings,
    config::{ApprovalCategory, DesktopApproval, Effort, McpApproval, ShellApproval},
    secrets::KeySource,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, ClientFactory, KeyStore, TaskManager, load_or_create_token, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// An in-memory key store, so tests never touch the real credential store.
struct FakeKeys {
    supported: bool,
    stored: Mutex<Option<String>>,
    env: bool,
    fail: bool,
}

impl FakeKeys {
    fn new() -> Arc<Self> {
        Arc::new(Self { supported: true, stored: Mutex::new(None), env: false, fail: false })
    }

    fn with(supported: bool, env: bool, fail: bool) -> Arc<Self> {
        Arc::new(Self { supported, stored: Mutex::new(None), env, fail })
    }

    fn stored(&self) -> Option<String> {
        self.stored.lock().expect("lock").clone()
    }
}

impl KeyStore for FakeKeys {
    fn supported(&self) -> bool {
        self.supported
    }

    fn save(&self, key: &str) -> Result<(), String> {
        if self.fail {
            return Err(format!("store broke while saving {key}"));
        }
        *self.stored.lock().expect("lock") = Some(key.to_owned());
        Ok(())
    }

    fn delete(&self) -> Result<bool, String> {
        Ok(self.stored.lock().expect("lock").take().is_some())
    }

    fn active_source(&self) -> Option<KeySource> {
        if self.env {
            Some(KeySource::Environment)
        } else {
            self.stored().map(|_| KeySource::CredentialManager)
        }
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    workdir: PathBuf,
    app: Router,
    state: AppState,
    factory: ClientFactory,
    keys: Arc<FakeKeys>,
}

impl Fixture {
    /// A fresh server over the same data directory, as after a restart.
    fn restart(&self) -> (Router, AppState) {
        let state =
            AppState::new(manager(self.temp.path(), self.factory.clone(), 3), TOKEN.to_owned())
                .with_key_store(self.keys.clone());
        (router(state.clone()), state)
    }

    fn task_dir(&self, id: &str) -> PathBuf {
        self.temp.path().join("data").join("workspaces").join(id)
    }
}

fn manager(root: &std::path::Path, factory: ClientFactory, max_running: usize) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(
        settings(),
        Toolbox::default(),
        dirs,
        root.join("default"),
        factory,
        max_running,
    )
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
        require_approval: vec![ApprovalCategory::Delete, ApprovalCategory::Send],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        max_images: 20,
        memory_approval: kairos_core::config::MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn fixture_with(factory: ClientFactory) -> Fixture {
    fixture_limited(factory, 3)
}

fn fixture_limited(factory: ClientFactory, max_running: usize) -> Fixture {
    fixture_with_keys(factory, max_running, FakeKeys::new())
}

fn fixture_with_keys(factory: ClientFactory, max_running: usize, keys: Arc<FakeKeys>) -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let state = AppState::new(manager(temp.path(), factory.clone(), max_running), TOKEN.to_owned())
        .with_key_store(keys.clone());
    Fixture { temp, workdir, app: router(state.clone()), state, factory, keys }
}

fn fixture(server: &MockServer) -> Fixture {
    let base_url = server.base_url.clone();
    fixture_with(Arc::new(move || {
        let options = ClientOptions {
            base_url: base_url.clone(),
            max_retries: 0,
            initial_backoff: Duration::ZERO,
        };
        Client::new("test-key", options).map_err(|e| e.to_string())
    }))
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn api(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    send(app, method, path, body, Some(TOKEN)).await
}

/// Polls the task until `done` returns true for its snapshot.
async fn wait_for(app: &Router, id: &str, done: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..500 {
        let (_, snapshot) = api(app, "GET", &format!("/api/tasks/{id}"), None).await;
        if done(&snapshot) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("task {id} did not reach the expected state");
}

fn status_is(status: &'static str) -> impl Fn(&Value) -> bool {
    move |snapshot| snapshot["task"]["status"] == status
}

fn events_of(snapshot: &Value, kind: &str) -> Vec<Value> {
    snapshot["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == kind)
        .cloned()
        .collect()
}

async fn start(fixture: &Fixture, prompt: &str) -> String {
    let body = json!({"prompt": prompt, "workdir": fixture.workdir.display().to_string()});
    let (status, summary) = api(&fixture.app, "POST", "/api/tasks", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    summary["id"].as_str().expect("id").to_owned()
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn shell(command: &str) -> Value {
    json!({"type": "tool_use", "id": "toolu_1", "name": "shell", "input": {"command": command}})
}

#[tokio::test]
async fn api_requires_the_token() {
    let fixture = fixture_with(Arc::new(|| Err("no key".to_owned())));
    assert_eq!(
        send(&fixture.app, "GET", "/api/tasks", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&fixture.app, "GET", "/api/tasks", None, Some("wrong")).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));

    assert_eq!(send(&fixture.app, "GET", "/healthz", None, None).await.0, StatusCode::OK);
    let page = fixture
        .app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).expect("request"))
        .await
        .expect("page");
    assert_eq!(page.status(), StatusCode::OK);
    assert!(page.headers()[header::CONTENT_TYPE].to_str().expect("type").starts_with("text/html"));
    assert!(page.headers().contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(
        send(&fixture.app, "GET", "/api/nope", None, Some(TOKEN)).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn info_reports_settings_and_missing_key() {
    let fixture = fixture_with(Arc::new(|| Err("no API key".to_owned())));
    let (status, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["model"], "claude-opus-5-5");
    assert_eq!(info["api_key"], false);
    assert_eq!(info["desktop"], false);
    assert_eq!(info["mcp"], json!([]));
    assert_eq!(info["max_running_tasks"], 3);

    let (status, body) =
        api(&fixture.app, "POST", "/api/tasks", Some(json!({"prompt": "hi"}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "no API key");
}

/// A factory that works only while the fake store holds a key.
fn factory_for(keys: &Arc<FakeKeys>) -> ClientFactory {
    let keys = keys.clone();
    Arc::new(move || {
        let key = keys.stored().ok_or_else(|| "no API key".to_owned())?;
        Client::new(key, ClientOptions::default()).map_err(|e| e.to_string())
    })
}

const SECRET: &str = "sk-ant-api03-very-secret-key";

#[tokio::test]
async fn saving_and_deleting_the_key_updates_info() {
    let keys = FakeKeys::new();
    let fixture = fixture_with_keys(factory_for(&keys), 3, keys.clone());
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["api_key"], false);
    assert_eq!(info["key_source"], Value::Null);
    assert_eq!(info["can_save_key"], true);

    let (status, body) =
        api(&fixture.app, "PUT", "/api/key", Some(json!({"key": format!("  {SECRET}\n")}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(body, Value::Null);
    assert_eq!(keys.stored().as_deref(), Some(SECRET));

    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["api_key"], true);
    assert_eq!(info["key_source"], "store");
    assert!(!info.to_string().contains(SECRET));

    let (status, _) = api(&fixture.app, "DELETE", "/api/key", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(keys.stored(), None);
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["api_key"], false);
    // Deleting again is fine.
    let (status, _) = api(&fixture.app, "DELETE", "/api/key", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn invalid_keys_are_rejected_without_echoing_them() {
    let keys = FakeKeys::new();
    let fixture = fixture_with_keys(factory_for(&keys), 3, keys.clone());
    for bad in ["", "   ", "sk-ant with space"] {
        let (status, body) = api(&fixture.app, "PUT", "/api/key", Some(json!({"key": bad}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        assert!(body["error"].as_str().is_some_and(|m| !m.is_empty()));
        assert!(bad.is_empty() || bad.trim().is_empty() || !body.to_string().contains(bad));
    }
    assert_eq!(keys.stored(), None);
    let (status, _) = api(&fixture.app, "PUT", "/api/key", Some(json!({"nokey": 1}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn key_endpoints_need_the_token() {
    let fixture = fixture_with(Arc::new(|| Err("no API key".to_owned())));
    let body = Some(json!({"key": SECRET}));
    let (status, _) = send(&fixture.app, "PUT", "/api/key", body, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&fixture.app, "DELETE", "/api/key", None, Some("wrong")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(fixture.keys.stored(), None);
}

#[tokio::test]
async fn unsupported_store_points_to_the_environment_variable() {
    let keys = FakeKeys::with(false, false, false);
    let fixture = fixture_with_keys(factory_for(&keys), 3, keys.clone());
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["can_save_key"], false);
    for (method, body) in [("PUT", Some(json!({"key": SECRET}))), ("DELETE", None)] {
        let (status, body) = api(&fixture.app, method, "/api/key", body).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        let message = body["error"].as_str().expect("message");
        assert!(message.contains("ANTHROPIC_API_KEY"));
        assert!(!message.contains(SECRET));
    }
    assert_eq!(keys.stored(), None);
}

#[tokio::test]
async fn store_failures_never_leak_the_key() {
    let keys = FakeKeys::with(true, false, true);
    let fixture = fixture_with_keys(factory_for(&keys), 3, keys);
    let (status, body) = api(&fixture.app, "PUT", "/api/key", Some(json!({"key": SECRET}))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.to_string().contains(SECRET));
}

#[tokio::test]
async fn info_says_when_the_environment_variable_wins() {
    let keys = FakeKeys::with(true, true, false);
    let fixture = fixture_with_keys(factory_for(&keys), 3, keys);
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["key_source"], "env");
}

#[tokio::test]
async fn bad_requests_are_rejected() {
    let fixture = fixture_with(Arc::new(|| Err("unused".to_owned())));
    let (status, body) =
        api(&fixture.app, "POST", "/api/tasks", Some(json!({"prompt": "   "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = api(
        &fixture.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "x", "workdir": "/no/such/dir"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().expect("message").contains("폴더가 없습니다"));

    // A cross-site form post cannot send JSON, so it is refused.
    let request = Request::post("/api/tasks")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(r#"{"prompt":"x"}"#))
        .expect("request");
    let response = fixture.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(api(&fixture.app, "GET", "/api/tasks/missing", None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn approval_from_the_browser_controls_the_command() {
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![text("Deleting."), shell("rm keep.txt")],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("The file was kept.")], "end_turn")),
    ])
    .await;
    let fixture = fixture(&server);
    fs::write(fixture.workdir.join("keep.txt"), "x").expect("write");
    let id = start(&fixture, "delete keep.txt").await;

    let waiting = wait_for(&fixture.app, &id, status_is("waiting_approval")).await;
    let request = &events_of(&waiting, "approval_requested")[0];
    assert_eq!(request["reasons"], json!(["delete"]));
    assert!(request["action"].as_str().expect("action").ends_with("rm keep.txt"));
    let request_id = request["id"].as_u64().expect("request id");

    let path = format!("/api/tasks/{id}/approvals/{request_id}");
    assert_eq!(
        api(&fixture.app, "POST", &path, Some(json!({"approved": false}))).await.0,
        StatusCode::NO_CONTENT
    );
    let done = wait_for(&fixture.app, &id, status_is("completed")).await;
    assert_eq!(
        api(&fixture.app, "POST", &path, Some(json!({"approved": true}))).await.0,
        StatusCode::CONFLICT
    );

    assert!(fixture.workdir.join("keep.txt").exists());
    assert_eq!(events_of(&done, "approval_resolved")[0]["approved"], false);
    let finished = &events_of(&done, "finished")[0];
    assert_eq!(finished["answer"], "The file was kept.");
    assert!(finished["transcript"].as_str().expect("transcript").ends_with("transcript.json"));
    // Streaming text is stored merged, one entry per block.
    assert_eq!(events_of(&done, "text")[0]["text"], "Deleting.");

    let (_, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["id"], id.as_str());
    assert_eq!(list[0]["status"], "completed");
    assert_eq!(list[0]["turns"], 2);
}

#[tokio::test]
async fn questions_are_answered_from_the_browser() {
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![json!({"type": "tool_use", "id": "toolu_q", "name": "ask_user", "input": {"question": "Which year?"}})],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("Using 2026.")], "end_turn")),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start(&fixture, "make a report").await;

    let waiting = wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let question = &events_of(&waiting, "question_asked")[0];
    assert_eq!(question["question"], "Which year?");
    let path = format!("/api/tasks/{id}/answers/{}", question["id"]);
    assert_eq!(
        api(&fixture.app, "POST", &path, Some(json!({"answer": "2026"}))).await.0,
        StatusCode::NO_CONTENT
    );
    wait_for(&fixture.app, &id, status_is("completed")).await;

    let results = &server.requests()[1].body["messages"][2]["content"];
    assert_eq!(results[0]["content"], "2026");
}

#[tokio::test]
async fn stopping_kills_the_running_command() {
    let sleep = if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" };
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![shell(sleep)], "tool_use"))])
            .await;
    let fixture = fixture(&server);
    let id = start(&fixture, "wait a while").await;

    wait_for(&fixture.app, &id, |s| !events_of(s, "tool_started").is_empty()).await;
    let started = std::time::Instant::now();
    assert_eq!(
        api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await.0,
        StatusCode::NO_CONTENT
    );
    let stopped = wait_for(&fixture.app, &id, status_is("stopped")).await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(events_of(&stopped, "finished")[0]["status"], "stopped");
    assert_eq!(
        api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(server.requests().len(), 1, "nothing is sent to Claude after stopping");
}

#[tokio::test]
async fn event_stream_replays_then_follows() {
    let server = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("Hello from Kairos")],
        "end_turn",
    ))])
    .await;
    let fixture = fixture(&server);
    let id = start(&fixture, "say hello").await;

    let request = Request::get(format!("/api/tasks/{id}/events"))
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = fixture.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .expect("type")
            .starts_with("text/event-stream")
    );

    let mut body = response.into_body();
    let mut received = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !received.contains("\"type\":\"finished\"") {
        let frame = tokio::time::timeout_at(deadline, body.frame()).await.expect("stream stalled");
        let Some(Ok(frame)) = frame else { break };
        if let Some(data) = frame.data_ref() {
            received.push_str(&String::from_utf8_lossy(data));
        }
    }
    assert!(received.starts_with("event: snapshot\n"), "{received}");
    assert!(received.contains("Hello from Kairos"), "{received}");
    assert!(received.contains("\"type\":\"finished\""), "{received}");
    drop(fixture.state);
}

#[test]
fn token_is_created_once_and_reused() {
    let temp = tempfile::tempdir().expect("temp dir");
    let path = temp.path().join("server-token");
    let first = load_or_create_token(&path).expect("create");
    assert_eq!(first.len(), 48);
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(load_or_create_token(&path).expect("reuse"), first);
    fs::write(&path, "short").expect("write");
    assert_ne!(load_or_create_token(&path).expect("replace"), "short");
}

#[tokio::test]
async fn tasks_survive_a_restart_and_can_be_resumed() {
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![json!({"type": "tool_use", "id": "toolu_q", "name": "ask_user", "input": {"question": "Which year?"}})],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("Finished anyway.")], "end_turn")),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start(&fixture, "make a report").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;

    // Shutting down keeps the task as interrupted.
    fixture.state.tasks().stop_all();
    let stopped = wait_for(&fixture.app, &id, status_is("interrupted")).await;
    assert_eq!(events_of(&stopped, "finished").len(), 1);
    assert!(fixture.task_dir(&id).join("task.json").exists());

    let (app, _state) = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["id"], id.as_str());
    assert_eq!(list[0]["status"], "interrupted");
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(events_of(&loaded, "question_asked").len(), 1);
    assert_eq!(events_of(&loaded, "finished").len(), 1);

    let (status, summary) = api(&app, "POST", &format!("/api/tasks/{id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    let done = wait_for(&app, &id, status_is("completed")).await;
    assert_eq!(events_of(&done, "resumed").len(), 1);
    assert_eq!(done["task"]["turns"], 2);
    assert_eq!(
        events_of(&done, "finished").last().expect("finished")["answer"],
        "Finished anyway."
    );

    // The unanswered question is closed off before continuing.
    let messages = server.requests()[1].body["messages"].clone();
    assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_q");
    assert_eq!(messages[2]["content"][0]["is_error"], true);

    let (status, _) = api(&app, "POST", &format!("/api/tasks/{id}/resume"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = api(&app, "POST", "/api/tasks/nope/resume", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tasks_running_when_the_server_died_come_back_interrupted() {
    let fixture = fixture_with(Arc::new(|| Err("no key".to_owned())));
    let dir = fixture.task_dir("20261118-090000-0001");
    fs::create_dir_all(&dir).expect("task dir");
    let snapshot = json!({
        "task": {
            "id": "20261118-090000-0001",
            "prompt": "tidy up",
            "workdir": fixture.workdir.display().to_string(),
            "status": "running",
            "created_at": "2026-11-18T09:00:00+09:00",
            "turns": 2,
            "cost_usd": 0.25,
            "ask_every_command": false,
        },
        "events": [{"type": "turn_started", "turn": 2}],
    });
    fs::write(dir.join("task.json"), snapshot.to_string()).expect("write");
    fs::create_dir_all(fixture.task_dir("broken")).expect("dir");
    fs::write(fixture.task_dir("broken").join("task.json"), "{").expect("write");

    let (app, _state) = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list.as_array().expect("list").len(), 1);
    assert_eq!(list[0]["status"], "interrupted");
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("task.json")).expect("read"))
            .expect("json");
    assert_eq!(saved["task"]["status"], "interrupted");
    assert_eq!(events_of(&saved, "finished").len(), 1);

    // Resuming needs an API key.
    let (status, body) = api(&app, "POST", "/api/tasks/20261118-090000-0001/resume", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (_, after) = api(&app, "GET", "/api/tasks/20261118-090000-0001", None).await;
    assert_eq!(after["task"]["status"], "interrupted");
}

fn ask_user_reply() -> MockReply {
    MockReply::Stream(message_stream(
        vec![
            json!({"type": "tool_use", "id": "toolu_q", "name": "ask_user", "input": {"question": "Which year?"}}),
        ],
        "tool_use",
    ))
}

#[tokio::test]
async fn too_many_active_tasks_are_refused() {
    let server = MockServer::start(vec![ask_user_reply(), ask_user_reply()]).await;
    let base_url = server.base_url.clone();
    let fixture = fixture_limited(
        Arc::new(move || {
            let options = ClientOptions {
                base_url: base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            };
            Client::new("test-key", options).map_err(|e| e.to_string())
        }),
        1,
    );
    let first = start(&fixture, "first").await;
    wait_for(&fixture.app, &first, status_is("waiting_answer")).await;

    // A task waiting for an answer still counts as active.
    let body = json!({"prompt": "second", "workdir": fixture.workdir.display().to_string()});
    let (status, error) = api(&fixture.app, "POST", "/api/tasks", Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(error["error"].as_str().expect("message").contains("동시에"));
    let (_, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(list.as_array().expect("list").len(), 1);

    api(&fixture.app, "POST", &format!("/api/tasks/{first}/stop"), None).await;
    let second = start(&fixture, "second").await;
    wait_for(&fixture.app, &second, status_is("waiting_answer")).await;

    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{first}/resume"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, after) = api(&fixture.app, "GET", &format!("/api/tasks/{first}"), None).await;
    assert_eq!(after["task"]["status"], "stopped");
}

fn write_task(fixture: &Fixture, id: &str, status: &str) {
    let dir = fixture.task_dir(id);
    fs::create_dir_all(&dir).expect("task dir");
    let snapshot = json!({
        "task": {
            "id": id,
            "prompt": "tidy up",
            "workdir": fixture.workdir.display().to_string(),
            "status": status,
            "created_at": "2026-11-18T09:00:00+09:00",
            "turns": 1,
            "cost_usd": 0.1,
            "ask_every_command": false,
        },
        "events": [],
    });
    fs::write(dir.join("task.json"), snapshot.to_string()).expect("write");
}

#[tokio::test]
async fn resume_is_refused_while_another_run_holds_the_task() {
    let fixture = fixture_with(Arc::new(|| {
        Client::new("test-key", ClientOptions::default()).map_err(|e| e.to_string())
    }));
    let id = "20261118-090000-0001";
    write_task(&fixture, id, "stopped");
    let (app, _state) = fixture.restart();

    let lock = kairos_core::task_lock::TaskLock::try_acquire(&fixture.task_dir(id))
        .expect("io")
        .expect("free");
    let (status, body) = api(&app, "POST", &format!("/api/tasks/{id}/resume"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (_, after) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(after["task"]["status"], "stopped", "must not be left running");

    // Held by someone else, it cannot be deleted either.
    assert_eq!(
        api(&app, "DELETE", &format!("/api/tasks/{id}"), None).await.0,
        StatusCode::CONFLICT
    );
    drop(lock);
}

#[tokio::test]
async fn finished_tasks_can_be_deleted() {
    let server = MockServer::start(vec![ask_user_reply()]).await;
    let fixture = fixture(&server);
    let running = start(&fixture, "wait for me").await;
    wait_for(&fixture.app, &running, status_is("waiting_answer")).await;

    let path = format!("/api/tasks/{running}");
    let (status, body) = api(&fixture.app, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(fixture.task_dir(&running).exists());

    api(&fixture.app, "POST", &format!("{path}/stop"), None).await;
    wait_for(&fixture.app, &running, status_is("stopped")).await;
    let (status, _) = api(&fixture.app, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!fixture.task_dir(&running).exists());
    let (_, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(list, json!([]));
    assert_eq!(api(&fixture.app, "GET", &path, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api(&fixture.app, "DELETE", &path, None).await.0, StatusCode::NOT_FOUND);

    // Ids that are not in the list never reach the file system.
    fs::create_dir_all(fixture.temp.path().join("data").join("keep")).expect("dir");
    for id in ["keep", "..%2Fkeep", "..", "%2e%2e"] {
        let (status, _) = api(&fixture.app, "DELETE", &format!("/api/tasks/{id}"), None).await;
        assert_ne!(status, StatusCode::NO_CONTENT, "{id}");
    }
    assert!(fixture.temp.path().join("data").join("keep").exists());
}

#[tokio::test]
async fn skills_are_listed_newest_first() {
    let temp = tempfile::tempdir().expect("temp dir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("dirs");
    for (name, description) in [("older", "Older one"), ("newer", "Newer one")] {
        fs::create_dir_all(dirs.skills.join(name)).expect("skill dir");
        let file = dirs.skills.join(name).join("SKILL.md");
        fs::write(&file, format!("---\nname: {name}\ndescription: {description}\n---\n\nSteps\n"))
            .expect("skill file");
        let age = if name == "older" { 5_000 } else { 100 };
        fs::File::options()
            .write(true)
            .open(&file)
            .expect("open")
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
            .expect("mtime");
    }
    fs::create_dir_all(dirs.skills.join("Not A Skill")).expect("stray dir");
    let toolbox = Toolbox { skills: Some(dirs.skills.clone()), ..Toolbox::default() };
    let tasks = TaskManager::new(
        settings(),
        toolbox,
        dirs,
        temp.path().join("default"),
        Arc::new(|| Err("no key".to_owned())),
        3,
    );
    let app = router(AppState::new(tasks, TOKEN.to_owned()));

    assert_eq!(send(&app, "GET", "/api/skills", None, None).await.0, StatusCode::UNAUTHORIZED);
    let (status, list) = api(&app, "GET", "/api/skills", None).await;
    assert_eq!(status, StatusCode::OK);
    let items = list.as_array().expect("array");
    let names: Vec<&str> = items.iter().filter_map(|i| i["name"].as_str()).collect();
    assert_eq!(names, ["newer", "older"]);
    assert_eq!(items[0]["description"], "Newer one");
    assert!(items[0]["updated"].as_str().expect("time").contains('T'));
}

#[tokio::test]
async fn skills_list_is_empty_when_skills_are_off() {
    let fixture = fixture_with(Arc::new(|| Err("no key".to_owned())));
    let (status, list) = api(&fixture.app, "GET", "/api/skills", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn a_completed_task_continues_with_a_follow_up_message() {
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![text("First answer.")], "end_turn")),
        MockReply::Stream(message_stream(vec![text("Second answer.")], "end_turn")),
        MockReply::Stream(message_stream(vec![text("Third answer.")], "end_turn")),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start(&fixture, "write a note").await;
    wait_for(&fixture.app, &id, status_is("completed")).await;

    let path = format!("/api/tasks/{id}/messages");
    let (status, summary) =
        api(&fixture.app, "POST", &path, Some(json!({"text": "  make it longer  "}))).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["status"], "running");
    let done = wait_for(&fixture.app, &id, |s| {
        s["task"]["status"] == "completed" && events_of(s, "finished").len() == 2
    })
    .await;
    let messages = events_of(&done, "user_message");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["text"], "make it longer");
    assert_eq!(done["task"]["turns"], 2);
    assert_eq!(events_of(&done, "finished").last().expect("finished")["answer"], "Second answer.");

    let request = server.requests()[1].body["messages"].clone();
    assert_eq!(request.as_array().expect("messages").len(), 3);
    assert_eq!(request[2]["role"], "user");
    assert_eq!(request[2]["content"][0]["text"], "make it longer");
    assert_eq!(request[2]["content"].as_array().expect("content").len(), 1);

    // The conversation survives a restart and can be continued again.
    let (app, _state) = fixture.restart();
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(events_of(&loaded, "user_message").len(), 1);
    let (status, _) = api(&app, "POST", &path, Some(json!({"text": "and a title"}))).await;
    assert_eq!(status, StatusCode::OK);
    let again =
        wait_for(&app, &id, |s| events_of(s, "finished").len() == 3 && status_is("completed")(s))
            .await;
    assert_eq!(events_of(&again, "user_message").len(), 2);
    assert_eq!(server.requests()[2].body["messages"].as_array().expect("messages").len(), 5);
}

#[tokio::test]
async fn follow_ups_are_validated_and_queued_while_the_task_is_active() {
    let server = MockServer::start(vec![ask_user_reply()]).await;
    let fixture = fixture(&server);
    let id = start(&fixture, "make a report").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;

    // While the task is active a message waits in its queue instead of starting a run.
    let path = format!("/api/tasks/{id}/messages");
    let (status, _) = api(&fixture.app, "POST", &path, Some(json!({"text": "more"}))).await;
    assert_eq!(status, StatusCode::OK);
    let (_, after) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert!(events_of(&after, "user_message").is_empty());
    assert_eq!(after["queued"][0]["text"], "more");
    let queued_id = after["queued"][0]["id"].as_u64().expect("id");
    let (status, _) = api(&fixture.app, "DELETE", &format!("{path}/{queued_id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    for text in ["   ".to_owned(), "가".repeat(50_001)] {
        let (status, _) = api(&fixture.app, "POST", &path, Some(json!({ "text": text }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await;
    let (status, _) =
        api(&fixture.app, "POST", "/api/tasks/nope/messages", Some(json!({"text": "x"}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, after) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(after["task"]["status"], "stopped");
    assert_eq!(after["queued"], json!([]));
}

#[tokio::test]
async fn follow_ups_need_a_key_a_free_slot_and_a_free_task() {
    let fixture = fixture_with(Arc::new(|| Err("no key".to_owned())));
    let id = "20261118-090000-0001";
    write_task(&fixture, id, "completed");
    let (app, _state) = fixture.restart();
    let path = format!("/api/tasks/{id}/messages");
    let (status, _) = api(&app, "POST", &path, Some(json!({"text": "more"}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let fixture = fixture_with(Arc::new(|| {
        Client::new("test-key", ClientOptions::default()).map_err(|e| e.to_string())
    }));
    write_task(&fixture, id, "completed");
    let (app, _state) = fixture.restart();
    let lock = kairos_core::task_lock::TaskLock::try_acquire(&fixture.task_dir(id))
        .expect("io")
        .expect("free");
    let (status, _) = api(&app, "POST", &path, Some(json!({"text": "more"}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, after) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(after["task"]["status"], "completed", "must not be left running");
    drop(lock);

    // Without a transcript the first prompt and the message start the conversation.
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(vec![text("ok")], "end_turn"))])
            .await;
    let second = self::fixture(&server);
    write_task(&second, id, "failed");
    let (app, _state) = second.restart();
    let (status, _) = api(&app, "POST", &path, Some(json!({"text": "try again"}))).await;
    assert_eq!(status, StatusCode::OK);
    wait_for(&app, id, status_is("completed")).await;
    let sent = server.requests()[0].body["messages"].clone();
    assert_eq!(sent[0]["content"][0]["text"], "tidy up");
    assert_eq!(sent[0]["content"][1]["text"], "try again");
}

#[tokio::test]
async fn follow_ups_respect_the_running_task_limit() {
    let server = MockServer::start(vec![ask_user_reply()]).await;
    let fixture = {
        let base_url = server.base_url.clone();
        fixture_limited(
            Arc::new(move || {
                let options = ClientOptions {
                    base_url: base_url.clone(),
                    max_retries: 0,
                    initial_backoff: Duration::ZERO,
                };
                Client::new("test-key", options).map_err(|e| e.to_string())
            }),
            1,
        )
    };
    write_task(&fixture, "20261118-090000-0001", "completed");
    let state =
        AppState::new(manager(fixture.temp.path(), fixture.factory.clone(), 1), TOKEN.to_owned())
            .with_key_store(fixture.keys.clone());
    let app = router(state);
    let busy = {
        let body = json!({"prompt": "busy", "workdir": fixture.workdir.display().to_string()});
        let (_, summary) = api(&app, "POST", "/api/tasks", Some(body)).await;
        summary["id"].as_str().expect("id").to_owned()
    };
    wait_for(&app, &busy, status_is("waiting_answer")).await;
    let (status, error) = api(
        &app,
        "POST",
        "/api/tasks/20261118-090000-0001/messages",
        Some(json!({"text": "more"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(error["error"].as_str().expect("message").contains("동시에"));
}
