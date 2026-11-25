//! Steering a running task, redoing the last turn, titles, search, stars and
//! projects, over the HTTP API.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    routing::post,
};
use http_body_util::BodyExt;
use kairos_core::{
    DataDirs,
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
use kairos_server::{AppState, ClientFactory, TaskManager, router};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    temp: tempfile::TempDir,
    workdir: PathBuf,
    factory: ClientFactory,
    auto_title: bool,
    app: Router,
}

impl Fixture {
    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn restart(&self) -> Router {
        router(AppState::new(
            manager(self.temp.path(), self.factory.clone(), self.auto_title),
            TOKEN.to_owned(),
        ))
    }

    fn write_task(&self, id: &str, created: &str, task: Value, events: Value, extra: Value) {
        let dir = self.data().join("workspaces").join(id);
        fs::create_dir_all(&dir).expect("task dir");
        let mut summary = json!({
            "id": id,
            "prompt": "tidy up",
            "workdir": self.workdir.display().to_string(),
            "status": "completed",
            "created_at": created,
            "turns": 1,
            "cost_usd": 0.1,
            "ask_every_command": false,
        });
        summary.as_object_mut().expect("object").extend(task.as_object().expect("object").clone());
        let mut snapshot = json!({"task": summary, "events": events});
        snapshot.as_object_mut().expect("object").extend(extra.as_object().expect("o").clone());
        fs::write(dir.join("task.json"), snapshot.to_string()).expect("write");
    }
}

fn settings(auto_title: bool) -> Settings {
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
        memory_approval: MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn manager(root: &std::path::Path, factory: ClientFactory, auto_title: bool) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(
        settings(auto_title),
        Toolbox::default(),
        dirs,
        root.join("default"),
        factory,
        5,
    )
}

fn client_for(base_url: &str) -> Result<Client, String> {
    let options = ClientOptions {
        base_url: base_url.to_owned(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    Client::new("test-key", options).map_err(|e| e.to_string())
}

fn fixture_with_factory(factory: ClientFactory, auto_title: bool) -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let app =
        router(AppState::new(manager(temp.path(), factory.clone(), auto_title), TOKEN.to_owned()));
    Fixture { temp, workdir, factory, auto_title, app }
}

fn fixture(server: &MockServer) -> Fixture {
    let base_url = server.base_url.clone();
    fixture_with_factory(Arc::new(move || client_for(&base_url)), false)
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

async fn upload(app: &Router, name: &str, bytes: &[u8]) -> String {
    let request = Request::post(format!("/api/uploads?name={name}"))
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::from(bytes.to_vec()))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let body = response.into_body().collect().await.expect("body").to_bytes();
    let upload: Value = serde_json::from_slice(&body).expect("json");
    upload["id"].as_str().expect("id").to_owned()
}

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

fn types_of(snapshot: &Value) -> Vec<String> {
    snapshot["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| e["type"].as_str().unwrap_or("").to_owned())
        .collect()
}

fn answer_text(snapshot: &Value) -> String {
    events_of(snapshot, "text")
        .iter()
        .filter_map(|e| e["text"].as_str())
        .collect::<Vec<_>>()
        .join("|")
}

async fn start(fixture: &Fixture, body: Value) -> String {
    let mut body = body;
    body["workdir"] = json!(fixture.workdir.display().to_string());
    let (status, summary) = api(&fixture.app, "POST", "/api/tasks", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    summary["id"].as_str().expect("id").to_owned()
}

async fn start_prompt(fixture: &Fixture, prompt: &str) -> String {
    start(fixture, json!({"prompt": prompt})).await
}

fn text_reply(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

fn ask_user_reply() -> MockReply {
    MockReply::Stream(message_stream(
        vec![
            json!({"type": "tool_use", "id": "toolu_q", "name": "ask_user", "input": {"question": "Which year?"}}),
        ],
        "tool_use",
    ))
}

async fn answer_question(app: &Router, id: &str) {
    let snapshot = wait_for(app, id, status_is("waiting_answer")).await;
    let asked = events_of(&snapshot, "question_asked");
    let request = asked.last().expect("question")["id"].as_u64().expect("id");
    let (status, _) = api(
        app,
        "POST",
        &format!("/api/tasks/{id}/answers/{request}"),
        Some(json!({"answer": "2026"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

fn user_messages(server: &MockServer, request: usize) -> Vec<Value> {
    server.requests()[request].conversation()
}

// ---- steering ----

#[tokio::test]
async fn a_message_sent_while_the_task_runs_is_delivered_with_the_tool_results() {
    let server = MockServer::start(vec![ask_user_reply(), text_reply("Done.")]).await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "make a report").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;

    let file = upload(&fixture.app, "notes.txt", b"some notes").await;
    let path = format!("/api/tasks/{id}/messages");
    let (status, summary) = api(
        &fixture.app,
        "POST",
        &path,
        Some(json!({"text": "also add totals", "uploads": [file]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["status"], "waiting_answer", "the run is not interrupted");
    let (_, queued) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(queued["queued"][0]["text"], "also add totals");
    assert_eq!(queued["queued"][0]["attachments"][0]["name"], "notes.txt");
    assert!(events_of(&queued, "user_message").is_empty(), "not delivered yet");

    answer_question(&fixture.app, &id).await;
    let done = wait_for(&fixture.app, &id, status_is("completed")).await;
    assert_eq!(done["queued"], json!([]));

    // The message appears in the log when it is delivered: after the answer,
    // before the next request to Claude.
    let types = types_of(&done);
    let answered = types.iter().position(|t| t == "question_answered").expect("answered");
    let delivered = types.iter().position(|t| t == "user_message").expect("delivered");
    let second_turn = types.iter().rposition(|t| t == "turn_started").expect("turn");
    assert!(answered < delivered && delivered < second_turn, "{types:?}");
    let message = &events_of(&done, "user_message")[0];
    assert_eq!(message["text"], "also add totals");
    assert_eq!(message["steered"], true);
    assert_eq!(message["attachments"][0]["name"], "notes.txt");

    let messages = user_messages(&server, 1);
    assert_eq!(messages.len(), 3, "joined the tool results, no extra message");
    let content = messages[2]["content"].as_array().expect("content");
    assert_eq!(content[0]["type"], "tool_result");
    assert_eq!(content[1]["text"], "also add totals");
    assert!(content[2]["text"].as_str().expect("note").contains("notes.txt"));
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_queued_message_can_be_cancelled_until_it_is_delivered() {
    let server = MockServer::start(vec![ask_user_reply(), text_reply("Done.")]).await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "make a report").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let path = format!("/api/tasks/{id}/messages");
    api(&fixture.app, "POST", &path, Some(json!({"text": "first"}))).await;
    api(&fixture.app, "POST", &path, Some(json!({"text": "second"}))).await;
    let (_, snapshot) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    let ids: Vec<u64> = snapshot["queued"]
        .as_array()
        .expect("queue")
        .iter()
        .map(|m| m["id"].as_u64().expect("id"))
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);

    let (status, _) = api(&fixture.app, "DELETE", &format!("{path}/{}", ids[0]), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api(&fixture.app, "DELETE", &format!("{path}/{}", ids[0]), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "already gone");

    answer_question(&fixture.app, &id).await;
    let done = wait_for(&fixture.app, &id, status_is("completed")).await;
    let delivered: Vec<String> = events_of(&done, "user_message")
        .iter()
        .filter_map(|e| e["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(delivered, ["second"]);
    let (status, _) = api(&fixture.app, "DELETE", &format!("{path}/{}", ids[1]), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "already delivered");
}

#[tokio::test]
async fn a_message_queued_when_the_user_stops_the_task_waits_for_the_next_run() {
    let server = MockServer::start(vec![ask_user_reply(), text_reply("Handled it.")]).await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "make a report").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let path = format!("/api/tasks/{id}/messages");
    api(&fixture.app, "POST", &path, Some(json!({"text": "do this instead"}))).await;
    api(&fixture.app, "POST", &path, Some(json!({"text": "and this"}))).await;
    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Nothing starts by itself.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (_, stopped) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(stopped["task"]["status"], "stopped");
    assert_eq!(server.requests().len(), 1, "no new run was started");
    assert!(events_of(&stopped, "user_message").is_empty());
    let queued = stopped["queued"].as_array().expect("queue").clone();
    assert_eq!(queued.len(), 2, "still pending");

    // A pending message can still be cancelled.
    let first = queued[0]["id"].as_u64().expect("id");
    let (status, _) = api(&fixture.app, "DELETE", &format!("{path}/{first}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Resuming sends what is left.
    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK);
    let done = wait_for(&fixture.app, &id, |s| {
        status_is("completed")(s) && !events_of(s, "user_message").is_empty()
    })
    .await;
    assert_eq!(done["queued"], json!([]));
    let message = &events_of(&done, "user_message")[0];
    assert_eq!(message["text"], "and this");
    assert_eq!(message["steered"], false, "it started its own run");
    let messages = user_messages(&server, 1);
    let content = messages.last().expect("last")["content"].as_array().expect("content").clone();
    assert_eq!(content.last().expect("text")["text"], "and this");
}

#[tokio::test]
async fn a_new_message_after_a_stop_is_sent_together_with_the_pending_ones() {
    let server = MockServer::start(vec![ask_user_reply(), text_reply("Both.")]).await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "make a report").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let path = format!("/api/tasks/{id}/messages");
    api(&fixture.app, "POST", &path, Some(json!({"text": "earlier thought"}))).await;
    api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await;
    wait_for(&fixture.app, &id, status_is("stopped")).await;

    let (status, _) = api(&fixture.app, "POST", &path, Some(json!({"text": "now this"}))).await;
    assert_eq!(status, StatusCode::OK);
    let done = wait_for(&fixture.app, &id, status_is("completed")).await;
    assert_eq!(done["queued"], json!([]));
    let sent = &events_of(&done, "user_message")[0];
    assert_eq!(sent["text"], "earlier thought\n\nnow this");
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn shutdown_keeps_queued_messages_queued() {
    let server = MockServer::start(vec![ask_user_reply()]).await;
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let base_url = server.base_url.clone();
    let factory: ClientFactory = Arc::new(move || client_for(&base_url));
    let state = AppState::new(manager(temp.path(), factory, false), TOKEN.to_owned());
    let app = router(state.clone());
    let (_, created) = api(
        &app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "make a report", "workdir": workdir.display().to_string()})),
    )
    .await;
    let id = created["id"].as_str().expect("id").to_owned();
    wait_for(&app, &id, status_is("waiting_answer")).await;
    api(&app, "POST", &format!("/api/tasks/{id}/messages"), Some(json!({"text": "keep me"}))).await;

    state.tasks().stop_all();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, after) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(after["task"]["status"], "interrupted");
    assert_eq!(after["queued"][0]["text"], "keep me", "still pending");
    assert_eq!(server.requests().len(), 1, "no new run was started");
}

#[tokio::test]
async fn queued_messages_survive_a_restart_and_go_out_with_the_resume() {
    let server = MockServer::start(vec![text_reply("Got both.")]).await;
    let fixture = fixture(&server);
    let id = "20261118-090000-0001";
    fixture.write_task(
        id,
        "2026-11-18T09:00:00+09:00",
        json!({"status": "running"}),
        json!([]),
        json!({"queued": [{"id": 4, "text": "left over", "attachments": []}]}),
    );
    let app = fixture.restart();
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(loaded["task"]["status"], "interrupted");
    assert_eq!(loaded["queued"][0]["text"], "left over");

    let (status, body) = api(&app, "POST", &format!("/api/tasks/{id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_for(&app, id, status_is("completed")).await;
    assert_eq!(done["queued"], json!([]));
    assert_eq!(events_of(&done, "user_message")[0]["text"], "left over");
    let messages = user_messages(&server, 0);
    let text = serde_json::to_string(&messages).expect("json");
    assert!(text.contains("tidy up") && text.contains("left over"), "{text}");
}

// ---- edit and regenerate ----

#[tokio::test]
async fn regenerate_and_edit_redo_only_the_last_turn() {
    let server = MockServer::start(vec![
        text_reply("First."),
        text_reply("Second."),
        text_reply("Redone."),
        text_reply("Edited answer."),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "write a poem").await;
    wait_for(&fixture.app, &id, status_is("completed")).await;
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/messages"),
        Some(json!({"text": "make it shorter"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let before = wait_for(&fixture.app, &id, |s| answer_text(s) == "First.|Second.").await;
    wait_for(&fixture.app, &id, status_is("completed")).await;
    let cost_before = before["task"]["cost_usd"].as_f64().expect("cost");

    // Regenerate: the answer is replaced, the earlier turn stays.
    let (status, summary) =
        api(&fixture.app, "POST", &format!("/api/tasks/{id}/regenerate"), None).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    let done = wait_for(&fixture.app, &id, |s| {
        status_is("completed")(s) && answer_text(s) == "First.|Redone."
    })
    .await;
    let messages = user_messages(&server, 2);
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["content"][0]["text"], "write a poem");
    assert_eq!(messages[1]["content"][0]["text"], "First.");
    assert_eq!(messages[2]["content"][0]["text"], "make it shorter");
    assert!(!serde_json::to_string(&messages).expect("json").contains("Second."));
    let shown: Vec<_> = events_of(&done, "user_message");
    assert_eq!(shown.len(), 1, "the superseded turn is gone from the log");
    assert_eq!(shown[0]["text"], "make it shorter");
    assert!(done["task"]["cost_usd"].as_f64().expect("cost") > cost_before, "cost keeps adding");
    assert_eq!(done["task"]["turns"], 3);

    // Edit: the last message is replaced.
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/edit"),
        Some(json!({"text": "  make it rhyme  "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let edited = wait_for(&fixture.app, &id, |s| {
        status_is("completed")(s) && answer_text(s) == "First.|Edited answer."
    })
    .await;
    let messages = user_messages(&server, 3);
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["content"][0]["text"], "First.", "earlier turns untouched");
    assert_eq!(messages[2]["content"][0]["text"], "make it rhyme");
    assert_eq!(events_of(&edited, "user_message")[0]["text"], "make it rhyme");
    assert_eq!(edited["task"]["prompt"], "write a poem", "the first prompt is unchanged");

    // The visible log and the conversation survive a restart.
    let app = fixture.restart();
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(answer_text(&loaded), "First.|Edited answer.");
    assert_eq!(events_of(&loaded, "user_message").len(), 1);
}

#[tokio::test]
async fn editing_the_first_prompt_updates_the_prompt_and_default_title() {
    let server = MockServer::start(vec![text_reply("Old."), text_reply("New.")]).await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "summarize the notes").await;
    wait_for(&fixture.app, &id, status_is("completed")).await;

    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/edit"),
        Some(json!({"text": "list the todos"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let done =
        wait_for(&fixture.app, &id, |s| status_is("completed")(s) && answer_text(s) == "New.")
            .await;
    assert_eq!(done["task"]["prompt"], "list the todos");
    assert_eq!(done["task"]["title"], "list the todos");
    let messages = user_messages(&server, 1);
    assert_eq!(messages.len(), 1, "the old turn is gone");
    assert_eq!(messages[0]["content"][0]["text"], "list the todos");
    let (_, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["prompt"], "list the todos");
}

#[tokio::test]
async fn regenerate_and_edit_are_refused_while_the_task_is_active_and_edits_are_checked() {
    let server = MockServer::start(vec![ask_user_reply()]).await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "make a report").await;
    wait_for(&fixture.app, &id, status_is("waiting_answer")).await;
    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{id}/regenerate"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/tasks/{id}/edit"), Some(json!({"text": "other"})))
            .await;
    assert_eq!(status, StatusCode::CONFLICT);
    api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await;

    for text in ["   ".to_owned(), "가".repeat(50_001)] {
        let (status, _) = api(
            &fixture.app,
            "POST",
            &format!("/api/tasks/{id}/edit"),
            Some(json!({ "text": text })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, _) = api(&fixture.app, "POST", "/api/tasks/nope/regenerate", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Nothing was started by the refusals.
    assert_eq!(server.requests().len(), 1);
}

// ---- titles ----

/// A stand-in Messages API that answers only after the test lets it.
struct GatedServer {
    base_url: String,
    gate: Arc<Semaphore>,
    requests: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for GatedServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl GatedServer {
    async fn start(reply: &str) -> Self {
        #[derive(Clone)]
        struct Shared {
            gate: Arc<Semaphore>,
            requests: Arc<Mutex<Vec<Value>>>,
            reply: String,
        }
        async fn handle(State(shared): State<Shared>, body: String) -> axum::response::Response {
            let body = serde_json::from_str(&body).unwrap_or(Value::Null);
            shared.requests.lock().expect("lock").push(body);
            shared.gate.acquire().await.expect("gate").forget();
            let stream =
                message_stream(vec![json!({"type": "text", "text": shared.reply})], "end_turn");
            axum::response::Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(stream))
                .expect("response")
        }
        let shared = Shared {
            gate: Arc::new(Semaphore::new(0)),
            requests: Arc::default(),
            reply: reply.to_owned(),
        };
        let app = Router::new().route("/v1/messages", post(handle)).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            gate: shared.gate,
            requests: shared.requests,
            task,
        }
    }

    fn open(&self) {
        self.gate.add_permits(1);
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().expect("lock").clone()
    }

    async fn wait_for_request(&self) {
        for _ in 0..500 {
            if !self.requests().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no request arrived");
    }
}

/// The first client the factory builds is for the run, the second for the title request.
fn two_servers(main: &MockServer, title: &GatedServer, calls: Arc<AtomicUsize>) -> ClientFactory {
    let main = main.base_url.clone();
    let title = title.base_url.clone();
    Arc::new(move || {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        client_for(if call == 1 { &title } else { &main })
    })
}

#[tokio::test]
async fn a_task_is_titled_by_its_first_line_and_then_by_the_small_model() {
    let main = MockServer::start(vec![text_reply("Done.")]).await;
    let title = GatedServer::start("월별 지출 정리").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with_factory(two_servers(&main, &title, calls.clone()), true);
    let id =
        start_prompt(&fixture, "영수증을 읽고 월별 지출을 정리해줘\n자세한 내용은 아래와 같아")
            .await;
    let (_, snapshot) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(snapshot["task"]["title"], "영수증을 읽고 월별 지출을 정리해줘");
    assert_eq!(snapshot["task"]["title_manual"], false);

    title.open();
    let titled = wait_for(&fixture.app, &id, |s| s["task"]["title"] == "월별 지출 정리").await;
    assert_eq!(titled["task"]["title_manual"], false);
    let request = &title.requests()[0];
    assert_eq!(request["model"], "claude-haiku-5-5");
    assert!(request.get("tools").is_none_or(|t| t.as_array().is_some_and(Vec::is_empty)));
    let (_, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["title"], "월별 지출 정리");
    assert_eq!(list[0]["prompt"], "영수증을 읽고 월별 지출을 정리해줘\n자세한 내용은 아래와 같아");

    // It survives a restart.
    let app = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["title"], "월별 지출 정리");
}

#[tokio::test]
async fn a_title_the_user_chose_is_never_replaced() {
    let main = MockServer::start(vec![text_reply("Done.")]).await;
    let title = GatedServer::start("Generated").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with_factory(two_servers(&main, &title, calls), true);
    let id = start_prompt(&fixture, "do the thing").await;
    title.wait_for_request().await;

    let (status, summary) = api(
        &fixture.app,
        "PATCH",
        &format!("/api/tasks/{id}"),
        Some(json!({"title": "  My   own title "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["title"], "My own title");
    assert_eq!(summary["title_manual"], true);

    title.open();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, snapshot) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(snapshot["task"]["title"], "My own title");
    let app = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["title"], "My own title");
    assert_eq!(list[0]["title_manual"], true);

    // An empty title goes back to the default, and the limits are enforced.
    let (_, reset) =
        api(&app, "PATCH", &format!("/api/tasks/{id}"), Some(json!({"title": " "}))).await;
    assert_eq!(reset["title"], "do the thing");
    assert_eq!(reset["title_manual"], false);
    let (status, _) =
        api(&app, "PATCH", &format!("/api/tasks/{id}"), Some(json!({"title": "가".repeat(101)})))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api(&app, "PATCH", "/api/tasks/nope", Some(json!({"title": "x"}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn no_title_request_is_made_when_off_or_when_the_budget_is_spent() {
    // Off: the factory is asked once, for the run only.
    let main = MockServer::start(vec![text_reply("Done.")]).await;
    let title = GatedServer::start("Unused").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with_factory(two_servers(&main, &title, calls.clone()), false);
    let id = start_prompt(&fixture, "plain task").await;
    wait_for(&fixture.app, &id, status_is("completed")).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(title.requests().is_empty());

    // Budget spent: asked for a client, but no request is sent.
    let main = MockServer::start(vec![]).await;
    let title = GatedServer::start("Unused").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with_factory(two_servers(&main, &title, calls), true);
    let usage = fixture.data().join("usage");
    fs::create_dir_all(&usage).expect("usage dir");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    fs::write(usage.join(format!("{today}.json")), r#"{"cost_usd": 25.0}"#).expect("ledger");
    let id = start_prompt(&fixture, "no budget task").await;
    title.open();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(title.requests().is_empty());
    assert!(main.requests().is_empty());
    let (_, snapshot) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(snapshot["task"]["title"], "no budget task");
}

#[tokio::test]
async fn a_failing_title_request_keeps_the_default_title() {
    let main = MockServer::start(vec![text_reply("Done.")]).await;
    // The title server is down: nothing listens there.
    let dead = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        format!("http://{}", listener.local_addr().expect("addr"))
    };
    let main_url = main.base_url.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let factory: ClientFactory = Arc::new(move || {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        client_for(if call == 1 { &dead } else { &main_url })
    });
    let fixture = fixture_with_factory(factory, true);
    let id = start_prompt(&fixture, "keep this title").await;
    wait_for(&fixture.app, &id, status_is("completed")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, snapshot) = api(&fixture.app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(snapshot["task"]["title"], "keep this title");
    assert_eq!(snapshot["task"]["status"], "completed");
}

#[tokio::test]
async fn old_task_files_load_with_a_title_from_the_prompt() {
    let fixture = fixture_with_factory(Arc::new(|| Err("no key".to_owned())), false);
    fixture.write_task(
        "20261118-090000-0001",
        "2026-11-18T09:00:00+09:00",
        json!({"prompt": "정리해줘\n두번째 줄"}),
        json!([]),
        json!({}),
    );
    let app = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["title"], "정리해줘");
    assert_eq!(list[0]["starred"], false);
    assert_eq!(list[0]["project_id"], Value::Null);
    assert_eq!(list[0]["title_manual"], false);
    let (_, snapshot) = api(&app, "GET", "/api/tasks/20261118-090000-0001", None).await;
    assert_eq!(snapshot["queued"], json!([]));
}

// ---- search ----

fn search_fixture() -> Fixture {
    let fixture = fixture_with_factory(Arc::new(|| Err("no key".to_owned())), false);
    fixture.write_task(
        "20261101-090000-0001",
        "2026-11-01T09:00:00+09:00",
        json!({"prompt": "unrelated prompt", "title": "Budget review"}),
        json!([]),
        json!({}),
    );
    fixture.write_task(
        "20261102-090000-0001",
        "2026-11-02T09:00:00+09:00",
        json!({"prompt": "정리 요청\n월별 지출을 정리한 summary.csv를 만들어줘"}),
        json!([]),
        json!({}),
    );
    fixture.write_task(
        "20261103-090000-0001",
        "2026-11-03T09:00:00+09:00",
        json!({"prompt": "plain"}),
        json!([
            {"type": "user_message", "text": "Please check the QUARTERLY numbers", "attachments": []},
            {"type": "text", "text": "The 분기 report is ready and saved."},
        ]),
        json!({}),
    );
    fixture.write_task(
        "20261104-090000-0001",
        "2026-11-04T09:00:00+09:00",
        json!({"prompt": "other"}),
        json!([{"type": "text", "text": "Totals computed: 분기 합계는 100입니다."}]),
        json!({}),
    );
    let app = fixture.restart();
    Fixture { app, ..fixture }
}

async fn search(app: &Router, query: &str) -> Vec<Value> {
    let encoded: String =
        query
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
    let (status, hits) = api(app, "GET", &format!("/api/search?q={encoded}"), None).await;
    assert_eq!(status, StatusCode::OK);
    hits.as_array().expect("hits").clone()
}

#[tokio::test]
async fn search_finds_titles_prompts_user_messages_and_answers() {
    let fixture = search_fixture();
    let by_title = search(&fixture.app, "BUDGET").await;
    assert_eq!(by_title.len(), 1);
    assert_eq!(by_title[0]["field"], "title");
    assert_eq!(by_title[0]["task_id"], "20261101-090000-0001");
    assert_eq!(by_title[0]["title"], "Budget review");

    let by_prompt = search(&fixture.app, "지출").await;
    assert_eq!(by_prompt.len(), 1);
    assert_eq!(by_prompt[0]["field"], "prompt");
    assert!(by_prompt[0]["snippet"].as_str().expect("snippet").contains("월별 지출"));
    assert_eq!(by_prompt[0]["title"], "정리 요청");

    let by_user = search(&fixture.app, "quarterly").await;
    assert_eq!(by_user.len(), 1);
    assert_eq!(by_user[0]["field"], "user");
    assert!(by_user[0]["snippet"].as_str().expect("snippet").contains("QUARTERLY"));

    // Korean in answers; newest first.
    let by_answer = search(&fixture.app, "분기").await;
    let ids: Vec<&str> = by_answer.iter().map(|h| h["task_id"].as_str().expect("id")).collect();
    assert_eq!(ids, ["20261104-090000-0001", "20261103-090000-0001"]);
    assert_eq!(by_answer[0]["field"], "assistant");
    assert!(by_answer[0]["snippet"].as_str().expect("snippet").contains("분기 합계"));

    assert!(search(&fixture.app, "no such text").await.is_empty());
    assert!(search(&fixture.app, "   ").await.is_empty());
    assert!(search(&fixture.app, "").await.is_empty());
}

#[tokio::test]
async fn search_snippets_and_results_are_bounded() {
    let fixture = fixture_with_factory(Arc::new(|| Err("no key".to_owned())), false);
    let long = format!("{} needle {}", "앞".repeat(300), "뒤".repeat(300));
    for n in 1..=40 {
        fixture.write_task(
            &format!("202611{n:02}-090000-0001"),
            &format!("2026-11-{n:02}T09:00:00+09:00"),
            json!({"prompt": long}),
            json!([]),
            json!({}),
        );
    }
    let app = fixture.restart();
    let hits = search(&app, "needle").await;
    assert_eq!(hits.len(), 30, "results are capped");
    assert_eq!(hits[0]["task_id"], "20261140-090000-0001", "newest first");
    for hit in &hits {
        let snippet = hit["snippet"].as_str().expect("snippet");
        assert!(snippet.chars().count() <= 24 + "needle".len() + 56 + 2 + 2, "{snippet}");
        assert!(snippet.contains("needle"));
    }
    // A very long query is cut, not rejected.
    assert!(search(&app, &"x".repeat(5000)).await.is_empty());
}

// ---- stars and projects ----

#[tokio::test]
async fn stars_persist() {
    let server = MockServer::start(vec![text_reply("Done.")]).await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "starred task").await;
    wait_for(&fixture.app, &id, status_is("completed")).await;
    let (status, summary) =
        api(&fixture.app, "PATCH", &format!("/api/tasks/{id}"), Some(json!({"starred": true})))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["starred"], true);
    let app = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["starred"], true);
    let (_, summary) =
        api(&app, "PATCH", &format!("/api/tasks/{id}"), Some(json!({"starred": false}))).await;
    assert_eq!(summary["starred"], false);
    assert_eq!(summary["title"], "starred task", "other fields stay");
}

#[tokio::test]
async fn projects_can_be_created_changed_and_deleted_and_survive_a_restart() {
    let fixture = fixture_with_factory(Arc::new(|| Err("no key".to_owned())), false);
    let (status, project) = api(
        &fixture.app,
        "POST",
        "/api/projects",
        Some(json!({"name": "  Taxes  2026 ", "workdir": " /tmp/taxes ", "instructions": " Be brief. "})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    assert_eq!(project["name"], "Taxes 2026");
    assert_eq!(project["workdir"], "/tmp/taxes");
    assert_eq!(project["instructions"], "Be brief.");
    let id = project["id"].as_str().expect("id").to_owned();

    let (status, other) =
        api(&fixture.app, "POST", "/api/projects", Some(json!({"name": "Home"}))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(other["workdir"], Value::Null);
    assert_ne!(other["id"], project["id"]);

    // Invalid input.
    for body in [
        json!({"name": "  "}),
        json!({}),
        json!({"name": "x".repeat(61)}),
        json!({"name": "ok", "instructions": "가".repeat(4001)}),
    ] {
        let (status, _) = api(&fixture.app, "POST", "/api/projects", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // Partial changes; an empty folder clears it.
    let (status, changed) = api(
        &fixture.app,
        "PATCH",
        &format!("/api/projects/{id}"),
        Some(json!({"name": "Taxes", "workdir": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changed["name"], "Taxes");
    assert_eq!(changed["workdir"], Value::Null);
    assert_eq!(changed["instructions"], "Be brief.");
    let (status, _) =
        api(&fixture.app, "PATCH", "/api/projects/nope", Some(json!({"name": "x"}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let app = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/projects", None).await;
    assert_eq!(list.as_array().expect("list").len(), 2);
    assert_eq!(list[0]["name"], "Taxes");
    assert!(fixture.data().join("projects.json").exists());

    let (status, _) = api(&app, "DELETE", &format!("/api/projects/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api(&app, "DELETE", &format!("/api/projects/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, list) = api(&app, "GET", "/api/projects", None).await;
    assert_eq!(list.as_array().expect("list").len(), 1);
}

#[tokio::test]
async fn project_instructions_reach_the_system_prompt_of_new_tasks_only() {
    let server =
        MockServer::start(vec![text_reply("One."), text_reply("Two."), text_reply("Three.")]).await;
    let fixture = fixture(&server);
    let (_, project) = api(
        &fixture.app,
        "POST",
        "/api/projects",
        Some(json!({"name": "Docs", "instructions": "Always answer in formal Korean."})),
    )
    .await;
    let project_id = project["id"].as_str().expect("id").to_owned();
    let first = start(&fixture, json!({"prompt": "in project", "project_id": project_id})).await;
    wait_for(&fixture.app, &first, status_is("completed")).await;
    let system = |request: usize| {
        server.requests()[request].body["system"][0]["text"].as_str().expect("system").to_owned()
    };
    assert!(system(0).contains("# Project instructions"));
    assert!(system(0).contains("Always answer in formal Korean."));
    let (_, summary) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(summary[0]["project_id"], project_id.as_str());

    // Changing the instructions affects new tasks; the running task keeps its prompt.
    api(
        &fixture.app,
        "PATCH",
        &format!("/api/projects/{project_id}"),
        Some(json!({"instructions": "Use English."})),
    )
    .await;
    api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{first}/messages"),
        Some(json!({"text": "again"})),
    )
    .await;
    wait_for(&fixture.app, &first, |s| {
        status_is("completed")(s) && events_of(s, "user_message").len() == 1
    })
    .await;
    assert!(system(1).contains("Always answer in formal Korean."));
    assert!(!system(1).contains("Use English."));

    let second = start(&fixture, json!({"prompt": "new one", "project_id": project_id})).await;
    wait_for(&fixture.app, &second, status_is("completed")).await;
    assert!(system(2).contains("Use English."));

    // A task outside any project has no such section.
    let (status, body) = api(
        &fixture.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "x", "project_id": "missing", "workdir": fixture.workdir.display().to_string()})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_project_folder_is_the_default_and_conversations_can_move_between_projects() {
    let server = MockServer::start(vec![text_reply("Done.")]).await;
    let fixture = fixture(&server);
    let folder = fixture.temp.path().join("project-folder");
    fs::create_dir_all(&folder).expect("folder");
    let (_, project) = api(
        &fixture.app,
        "POST",
        "/api/projects",
        Some(json!({"name": "Files", "workdir": folder.display().to_string()})),
    )
    .await;
    let project_id = project["id"].as_str().expect("id").to_owned();
    let (_, other) =
        api(&fixture.app, "POST", "/api/projects", Some(json!({"name": "Other"}))).await;
    let other_id = other["id"].as_str().expect("id").to_owned();

    // No folder in the request: the project's folder is used.
    let (status, summary) = api(
        &fixture.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "use the folder", "project_id": project_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    let id = summary["id"].as_str().expect("id").to_owned();
    let used = PathBuf::from(summary["workdir"].as_str().expect("workdir"));
    assert_eq!(used.canonicalize().expect("path"), folder.canonicalize().expect("path"));
    wait_for(&fixture.app, &id, status_is("completed")).await;

    // Move to another project, then out of any project.
    let path = format!("/api/tasks/{id}");
    let (_, moved) = api(&fixture.app, "PATCH", &path, Some(json!({"project_id": other_id}))).await;
    assert_eq!(moved["project_id"], other_id.as_str());
    let (status, _) =
        api(&fixture.app, "PATCH", &path, Some(json!({"project_id": "missing"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, back) = api(&fixture.app, "PATCH", &path, Some(json!({"project_id": ""}))).await;
    assert_eq!(back["project_id"], Value::Null);
    api(&fixture.app, "PATCH", &path, Some(json!({"project_id": project_id}))).await;

    // Deleting the project keeps its conversations, unassigned, also after a restart.
    let (status, _) =
        api(&fixture.app, "DELETE", &format!("/api/projects/{project_id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(list.as_array().expect("list").len(), 1);
    assert_eq!(list[0]["project_id"], Value::Null);
    let app = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["project_id"], Value::Null);
    assert_eq!(list[0]["prompt"], "use the folder");
}

// ---- honest completion ----

fn shell_call(id: &str) -> MockReply {
    MockReply::Stream(message_stream(
        vec![
            json!({"type": "tool_use", "id": id, "name": "shell", "input": {"command": "echo hi"}}),
        ],
        "tool_use",
    ))
}

fn report_call(status: &str, extra: Value) -> MockReply {
    let mut input = json!({
        "status": status, "did": "두 건을 처리했어요.", "evidence": ["출력을 확인했어요"],
        "not_verified": ["납기"], "pending": [], "files": [],
    });
    input.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
    MockReply::Stream(message_stream(
        vec![json!({"type": "tool_use", "id": "toolu_report", "name": "report", "input": input})],
        "tool_use",
    ))
}

#[tokio::test]
async fn a_partial_report_shows_as_partial_with_the_report_and_survives_a_restart() {
    let server = MockServer::start(vec![
        shell_call("t1"),
        report_call("partial", json!({"pending": ["세 번째 건"]})),
        text_reply("두 건만 했어요."),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "세 건을 처리해줘").await;
    let done = wait_for(&fixture.app, &id, status_is("partial")).await;
    let finished = &events_of(&done, "finished")[0];
    assert_eq!(finished["status"], "partial");
    assert_eq!(finished["answer"], "두 건만 했어요.");
    assert_eq!(finished["reason"], Value::Null);
    let report = &finished["report"];
    assert_eq!(report["status"], "partial");
    assert_eq!(report["did"], "두 건을 처리했어요.");
    assert_eq!(report["not_verified"], json!(["납기"]));
    assert_eq!(report["pending"], json!(["세 번째 건"]));

    // A partial conversation can be continued.
    let app = fixture.restart();
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(loaded["task"]["status"], "partial");
    assert_eq!(events_of(&loaded, "finished")[0]["report"]["pending"], json!(["세 번째 건"]));
}

#[tokio::test]
async fn work_without_a_report_and_a_question_are_needs_confirmation_never_completed() {
    let server = MockServer::start(vec![
        shell_call("t1"),
        text_reply("끝났어요."),
        text_reply("정말 끝났어요."),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "정리해줘").await;
    let done = wait_for(&fixture.app, &id, status_is("needs_confirmation")).await;
    let finished = &events_of(&done, "finished")[0];
    assert_eq!(finished["reason"], "no_report");
    assert!(finished["report"].is_null());
    assert!(finished["message"].as_str().expect("message").contains("확인이 필요합니다"));

    let server = MockServer::start(vec![text_reply("지워도 될까요?")]).await;
    let fixture = self::fixture(&server);
    let id = start_prompt(&fixture, "파일 지워줘").await;
    let done = wait_for(&fixture.app, &id, status_is("needs_confirmation")).await;
    assert_eq!(events_of(&done, "finished")[0]["reason"], "question");
}

#[tokio::test]
async fn a_blocked_report_is_blocked() {
    let server = MockServer::start(vec![
        shell_call("t1"),
        report_call("blocked", json!({"pending": ["파일이 없어요"]})),
        text_reply("진행하지 못했어요."),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start_prompt(&fixture, "정리해줘").await;
    let done = wait_for(&fixture.app, &id, status_is("blocked")).await;
    assert_eq!(events_of(&done, "finished")[0]["report"]["status"], "blocked");
}

#[tokio::test]
async fn finished_events_stored_before_reports_existed_still_load() {
    let fixture = fixture_with_factory(Arc::new(|| Err("no key".to_owned())), false);
    fixture.write_task(
        "20261118-090000-0001",
        "2026-11-18T09:00:00+09:00",
        json!({"prompt": "옛 업무"}),
        json!([{"type": "finished", "status": "completed", "message": "업무를 마쳤습니다.",
                "answer": "다 했어요", "transcript": null}]),
        json!({}),
    );
    let app = fixture.restart();
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["status"], "completed");
    let (_, snapshot) = api(&app, "GET", "/api/tasks/20261118-090000-0001", None).await;
    let finished = &events_of(&snapshot, "finished")[0];
    assert_eq!(finished["answer"], "다 했어요");
    assert!(finished["report"].is_null() && finished["reason"].is_null());
}
