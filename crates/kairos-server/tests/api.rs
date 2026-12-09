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
    testing,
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
            AppState::new(manager(self.temp.path(), self.factory.clone()), TOKEN.to_owned())
                .with_key_store(self.keys.clone());
        (router(state.clone()), state)
    }

    fn task_dir(&self, id: &str) -> PathBuf {
        self.temp.path().join("data").join("workspaces").join(id)
    }
}

fn manager(root: &std::path::Path, factory: ClientFactory) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(settings(), testing::toolbox(), dirs, root.join("work"), factory)
}

fn settings() -> Settings {
    Settings {
        model: "claude-opus-5-5".to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete, ApprovalCategory::Send],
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
        memory_approval: kairos_core::config::MemoryApproval::Guarded,
        security: Default::default(),
    }
}

fn fixture_with(factory: ClientFactory) -> Fixture {
    fixture_with_keys(factory, FakeKeys::new())
}

fn fixture_with_keys(factory: ClientFactory, keys: Arc<FakeKeys>) -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let state = AppState::new(manager(temp.path(), factory.clone()), TOKEN.to_owned())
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

/// Opens a job the way the desk does, and returns its id.
async fn start(fixture: &Fixture, goal: &str) -> String {
    fixture.state.tasks().start_job(goal, "").expect("job").id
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
    assert!(info.get("max_running_tasks").is_none(), "one job runs at a time");
    assert_eq!(info["won_per_usd"], 1400.0);

    let (status, body) =
        api(&fixture.app, "POST", "/api/thread/messages", Some(json!({"text": "hi"}))).await;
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
    let fixture = fixture_with_keys(factory_for(&keys), keys.clone());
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
    let fixture = fixture_with_keys(factory_for(&keys), keys.clone());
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
    let fixture = fixture_with_keys(factory_for(&keys), keys.clone());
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
    let fixture = fixture_with_keys(factory_for(&keys), keys);
    let (status, body) = api(&fixture.app, "PUT", "/api/key", Some(json!({"key": SECRET}))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.to_string().contains(SECRET));
}

#[tokio::test]
async fn info_says_when_the_environment_variable_wins() {
    let keys = FakeKeys::with(true, true, false);
    let fixture = fixture_with_keys(factory_for(&keys), keys);
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["key_source"], "env");
}

#[tokio::test]
async fn bad_requests_are_rejected() {
    let fixture = fixture_with(Arc::new(|| Err("no key".to_owned())));
    let (status, body) =
        api(&fixture.app, "POST", "/api/thread/messages", Some(json!({"text": "   "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // Without a key the message is refused, not stored for nobody to answer.
    let (status, body) =
        api(&fixture.app, "POST", "/api/thread/messages", Some(json!({"text": "안녕"}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(api(&fixture.app, "GET", "/api/thread", None).await.1["entries"], json!([]));
    assert_eq!(
        api(&fixture.app, "POST", "/api/decisions/99/answer", Some(json!({"answer": "x"}))).await.0,
        StatusCode::NOT_FOUND
    );

    // A cross-site form post cannot send JSON, so it is refused.
    let request = Request::post("/api/thread/messages")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(r#"{"text":"x"}"#))
        .expect("request");
    let response = fixture.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(api(&fixture.app, "GET", "/api/tasks/missing", None).await.0, StatusCode::NOT_FOUND);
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

/// A job as a run of this version leaves it on disk.
fn write_job(fixture: &Fixture, id: &str, status: &str) {
    let dir = fixture.task_dir(id);
    fs::create_dir_all(&dir).expect("job dir");
    let job = json!({
        "task": {
            "id": id,
            "kind": "job",
            "prompt": "tidy up",
            "workdir": fixture.workdir.display().to_string(),
            "status": status,
            "created_at": "2026-11-18T09:00:00+09:00",
            "turns": 1,
            "cost_usd": 0.1,
        },
        "job": {"fresh": true},
    });
    fs::write(dir.join("job.json"), job.to_string()).expect("write");
}

#[tokio::test]
async fn resume_is_refused_while_another_run_holds_the_task() {
    let fixture = fixture_with(Arc::new(|| {
        Client::new("test-key", ClientOptions::default()).map_err(|e| e.to_string())
    }));
    let id = "20261118-090000-0001";
    write_job(&fixture, id, "stopped");
    let (app, _state) = fixture.restart();

    let lock = kairos_core::task_lock::TaskLock::try_acquire(&fixture.task_dir(id))
        .expect("io")
        .expect("free");
    let (status, body) = api(&app, "POST", &format!("/api/tasks/{id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = wait_for(&app, id, |s| {
        !s["task"]["status"].as_str().is_some_and(|st| st == "queued" || st == "running")
    })
    .await;
    assert_eq!(after["task"]["status"], "failed", "must not be left running");
    assert!(
        events_of(&after, "finished")[0]["message"].as_str().expect("message").contains("다른 곳")
    );
    drop(lock);

    // A job running when the server died comes back interrupted, and can be resumed.
    write_job(&fixture, "20261118-090000-0002", "running");
    let (app, _state) = fixture.restart();
    let (_, snapshot) = api(&app, "GET", "/api/tasks/20261118-090000-0002", None).await;
    assert_eq!(snapshot["task"]["status"], "interrupted");
    let (_, window) = api(&app, "GET", "/api/thread", None).await;
    assert!(
        window["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .any(|e| e["event"]["status"] == "interrupted")
    );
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
    let toolbox = Toolbox { skills: Some(dirs.skills.clone()), ..testing::toolbox() };
    let tasks = TaskManager::new(
        settings(),
        toolbox,
        dirs,
        temp.path().join("default"),
        Arc::new(|| Err("no key".to_owned())),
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
