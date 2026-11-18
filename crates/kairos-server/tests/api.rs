//! HTTP API tests against a scripted Messages API.

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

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
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, ClientFactory, TaskManager, load_or_create_token, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    temp: tempfile::TempDir,
    workdir: PathBuf,
    app: Router,
    state: AppState,
    factory: ClientFactory,
}

impl Fixture {
    /// A fresh server over the same data directory, as after a restart.
    fn restart(&self) -> (Router, AppState) {
        let state =
            AppState::new(manager(self.temp.path(), self.factory.clone()), TOKEN.to_owned());
        (router(state.clone()), state)
    }

    fn task_dir(&self, id: &str) -> PathBuf {
        self.temp.path().join("data").join("workspaces").join(id)
    }
}

fn manager(root: &std::path::Path, factory: ClientFactory) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(settings(), Toolbox::default(), dirs, root.join("default"), factory)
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
    }
}

fn fixture_with(factory: ClientFactory) -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let state = AppState::new(manager(temp.path(), factory.clone()), TOKEN.to_owned());
    Fixture { temp, workdir, app: router(state.clone()), state, factory }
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

    let (status, body) =
        api(&fixture.app, "POST", "/api/tasks", Some(json!({"prompt": "hi"}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "no API key");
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
