//! Settings, per-conversation options, memory and skill management, usage and
//! "always allow" rules, over the HTTP API.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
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
use kairos_desktop::{Desktop, Support};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, ClientFactory, TaskManager, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    temp: tempfile::TempDir,
    workdir: PathBuf,
    factory: ClientFactory,
    app: Router,
}

impl Fixture {
    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn config_file(&self) -> PathBuf {
        self.temp.path().join("cfg").join("config.toml")
    }

    /// A new server over the same data directory and config file.
    fn restart(&self) -> (Router, AppState) {
        let state = AppState::new(
            manager(self.temp.path(), self.factory.clone(), Some(Config::default())),
            TOKEN.to_owned(),
        );
        (router(state.clone()), state)
    }

    fn write_task(&self, id: &str, created: &str, cost: f64, title: &str, events: Value) {
        let dir = self.data().join("workspaces").join(id);
        fs::create_dir_all(&dir).expect("task dir");
        let snapshot = json!({
            "task": {
                "id": id,
                "prompt": title,
                "title": title,
                "workdir": self.workdir.display().to_string(),
                "status": "completed",
                "created_at": created,
                "turns": 2,
                "cost_usd": cost,
                "ask_every_command": false,
            },
            "events": events,
        });
        fs::write(dir.join("task.json"), snapshot.to_string()).expect("write");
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
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn manager(root: &Path, factory: ClientFactory, config: Option<Config>) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    // Screen control is unsupported here whatever the host is.
    let manager =
        TaskManager::new(settings(), Toolbox::default(), dirs, root.join("default"), factory, 5)
            .with_desktop_support(None);
    match config {
        Some(config) => manager.with_config(config, root.join("cfg").join("config.toml")),
        None => manager,
    }
}

fn client_for(base_url: &str) -> Result<Client, String> {
    let options = ClientOptions {
        base_url: base_url.to_owned(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    Client::new("test-key", options).map_err(|e| e.to_string())
}

fn fixture(server: &MockServer) -> Fixture {
    let base_url = server.base_url.clone();
    let factory: ClientFactory = Arc::new(move || client_for(&base_url));
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let state = AppState::new(
        manager(temp.path(), factory.clone(), Some(Config::default())),
        TOKEN.to_owned(),
    );
    Fixture { temp, workdir, factory, app: router(state) }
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

async fn start(fixture: &Fixture, body: Value) -> String {
    let mut body = body;
    body["workdir"] = json!(fixture.workdir.display().to_string());
    let (status, summary) = api(&fixture.app, "POST", "/api/tasks", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    summary["id"].as_str().expect("id").to_owned()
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

fn shell_reply(id: &str, command: &str) -> MockReply {
    MockReply::Stream(message_stream(
        vec![json!({"type": "tool_use", "id": id, "name": "shell", "input": {"command": command}})],
        "tool_use",
    ))
}

fn tool_names(server: &MockServer, request: usize) -> Vec<String> {
    server.requests()[request].body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| {
            tool["name"].as_str().or_else(|| tool["type"].as_str()).unwrap_or("").to_owned()
        })
        .collect()
}

// ---- settings ----

fn field<'a>(view: &'a Value, key: &str) -> &'a Value {
    view["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|f| f["key"] == key)
        .unwrap_or_else(|| panic!("no field {key}"))
}

#[tokio::test]
async fn settings_list_values_defaults_and_restart_flags() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let (status, view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["exists"], false, "no file yet");
    assert!(view["path"].as_str().expect("path").ends_with("config.toml"));
    assert_eq!(view["pending_restart"], json!([]));
    assert!(view["models"].as_array().expect("models").iter().any(|m| m == "claude-opus-5-5"));

    let model = field(&view, "llm.model");
    assert_eq!(model["value"], "claude-opus-5-5");
    assert_eq!(model["default"], "claude-opus-5-5");
    assert_eq!(model["restart"], false);
    assert_eq!(model["kind"], "model");
    assert_eq!(field(&view, "budget.daily_usd")["default"], 20.0);
    assert_eq!(
        field(&view, "llm.effort")["options"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(field(&view, "llm.max_turns")["min"], 1.0);
    assert_eq!(field(&view, "server.bind")["restart"], true);
    // Connected services follow the config without a restart.
    assert_eq!(field(&view, "mcp.windows_registry")["restart"], false);
    assert_eq!(field(&view, "tools.wsl")["options"], json!(["auto", "off"]));
    assert_eq!(field(&view, "tools.mcp_search_after")["value"], 40);
    assert_eq!(field(&view, "paths.data_dir")["restart"], true);
    assert_eq!(field(&view, "paths.data_dir")["value"], Value::Null);
    assert_eq!(field(&view, "tools.web")["restart"], false);
    assert_eq!(field(&view, "policy.require_approval")["kind"], "multi");
}

#[tokio::test]
async fn settings_are_validated_per_field_and_nothing_is_written_on_error() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let put =
        |values: Value| api(&fixture.app, "PUT", "/api/config", Some(json!({"values": values})));

    let (status, body) = put(json!({"budget.per_task_usd": 50.0, "budget.daily_usd": 10.0})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["fields"]["budget.per_task_usd"].as_str().expect("message").contains("하루 한도"));

    let (status, body) = put(json!({
        "llm.max_turns": 0,
        "llm.effort": "extreme",
        "llm.max_tokens": "many",
        "tools.web": "yes",
        "nope.key": 1,
        "policy.require_approval": ["everything"],
        "llm.compact_at_tokens": 1000,
        "tools.shell_timeout_secs": 99999,
        "llm.model": "has space",
    }))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for key in [
        "llm.max_turns",
        "llm.effort",
        "llm.max_tokens",
        "tools.web",
        "nope.key",
        "policy.require_approval",
        "tools.shell_timeout_secs",
        "llm.model",
    ] {
        assert!(body["fields"][key].is_string(), "{key}: {body}");
    }
    // A value the type check accepts but the config validation rejects.
    let (status, body) = put(json!({"llm.compact_at_tokens": 1000})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["fields"]["llm.compact_at_tokens"].as_str().expect("m").contains("50000"));

    assert!(!fixture.config_file().exists(), "an invalid request writes nothing");
    let (_, view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(field(&view, "llm.max_turns")["value"], 60);
}

#[tokio::test]
async fn a_model_kairos_cannot_build_a_request_for_is_neither_offered_nor_accepted() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let (_, view) = api(&fixture.app, "GET", "/api/config", None).await;
    let offered: Vec<&str> =
        view["models"].as_array().expect("models").iter().filter_map(Value::as_str).collect();
    assert!(offered.contains(&"claude-opus-5-5") && offered.contains(&"claude-sonnet-5-5"));
    assert!(!offered.contains(&"claude-haiku-4-5"), "Haiku 4.5 takes only manual thinking budgets");
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert!(!info["models"].as_array().expect("models").iter().any(|m| m == "claude-haiku-4-5"));

    for key in ["llm.model", "agents.model"] {
        let (status, body) = api(
            &fixture.app,
            "PUT",
            "/api/config",
            Some(json!({"values": {key: "claude-haiku-4-5"}})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}");
        assert!(body["fields"][key].as_str().expect("message").contains("지원하지 않습니다"));
    }
    assert!(!fixture.config_file().exists());
    // A model nobody described is allowed (a new release), as is a small model of any kind.
    let (status, _) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"llm.model": "claude-future-9", "llm.small_model": "claude-haiku-4-5"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn settings_create_the_file_keep_comments_and_other_keys_and_reset_to_defaults() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let path = fixture.config_file();

    let (status, view) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"llm.effort": "low", "budget.daily_usd": 30, "tools.web": false}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["exists"], true);
    assert_eq!(field(&view, "llm.effort")["value"], "low");
    assert_eq!(field(&view, "budget.daily_usd")["value"], 30.0);
    let text = fs::read_to_string(&path).expect("file created");
    let loaded = Config::from_toml_str(&text).expect("valid file");
    assert_eq!(loaded.budget.daily_usd, 30.0);
    assert!(!loaded.tools.web);
    assert!(!path.with_file_name("config.toml.tmp").exists(), "written through a rename");

    // Hand edits, comments and sections the screen does not manage survive.
    fs::write(
        &path,
        "# my notes\n[llm]\n# pick wisely\nmodel = \"claude-sonnet-5-5\" # sonnet\n\n[mcp]\nwindows_registry = false\n",
    )
    .expect("write");
    let (status, _) =
        api(&fixture.app, "PUT", "/api/config", Some(json!({"values": {"llm.max_turns": 12}})))
            .await;
    assert_eq!(status, StatusCode::OK);
    let text = fs::read_to_string(&path).expect("file");
    assert!(text.contains("# my notes") && text.contains("# pick wisely"), "{text}");
    assert!(text.contains("model = \"claude-sonnet-5-5\" # sonnet"), "{text}");
    assert!(text.contains("windows_registry = false"), "{text}");
    assert!(text.contains("max_turns = 12"), "{text}");

    // null puts the default back (the key leaves the file).
    let (_, view) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"llm.max_turns": null, "llm.model": null}})),
    )
    .await;
    assert_eq!(field(&view, "llm.max_turns")["value"], 60);
    assert_eq!(field(&view, "llm.model")["value"], "claude-opus-5-5");
    let text = fs::read_to_string(&path).expect("file");
    assert!(!text.contains("max_turns") && !text.contains("claude-sonnet-5-5"), "{text}");
    assert!(text.contains("# my notes"));

    // A broken file is reported, not overwritten.
    fs::write(&path, "[llm\nmodel =").expect("write");
    let (status, body) =
        api(&fixture.app, "PUT", "/api/config", Some(json!({"values": {"llm.max_turns": 3}})))
            .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body["error"].as_str().expect("message").contains("설정 파일"));
    assert_eq!(fs::read_to_string(&path).expect("file"), "[llm\nmodel =");
}

#[tokio::test]
async fn live_settings_apply_to_new_tasks_only_and_restart_ones_wait() {
    let server = MockServer::start(vec![
        ask_user_reply(),
        text_reply("A done."),
        text_reply("B done."),
        text_reply("C done."),
    ])
    .await;
    let fixture = fixture(&server);
    // Task A is running with the settings of its start.
    let first = start(&fixture, json!({"prompt": "task a"})).await;
    wait_for(&fixture.app, &first, status_is("waiting_answer")).await;
    assert_eq!(server.requests()[0].body["model"], "claude-opus-5-5");

    let (status, view) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {
            "llm.model": "claude-sonnet-5-5",
            "llm.effort": "low",
            "server.max_running_tasks": 1,
            "server.bind": "127.0.0.1:9999",
            "paths.data_dir": "elsewhere",
            "policy.require_approval": ["payment"],
        }})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let pending: Vec<&str> = view["pending_restart"]
        .as_array()
        .expect("pending")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(pending, ["server.bind", "paths.data_dir"]);
    assert_eq!(field(&view, "server.bind")["pending"], true);
    assert_eq!(field(&view, "server.bind")["value"], "127.0.0.1:9999", "saved");
    assert_eq!(field(&view, "llm.model")["pending"], false, "applied");
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["model"], "claude-sonnet-5-5");
    assert_eq!(info["effort"], "low");
    assert_eq!(info["max_running_tasks"], 1);
    assert_ne!(
        info["data_dir"].as_str().expect("dir"),
        "elsewhere",
        "the data folder did not move"
    );

    // The new concurrency limit holds while A runs.
    let body = json!({"prompt": "task b", "workdir": fixture.workdir.display().to_string()});
    let (status, _) = api(&fixture.app, "POST", "/api/tasks", Some(body.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A keeps what it started with.
    let (_, waiting) = api(&fixture.app, "GET", &format!("/api/tasks/{first}"), None).await;
    let asked = events_of(&waiting, "question_asked");
    let request = asked[0]["id"].as_u64().expect("id");
    api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{first}/answers/{request}"),
        Some(json!({"answer": "2026"})),
    )
    .await;
    wait_for(&fixture.app, &first, status_is("completed")).await;
    assert_eq!(server.requests()[1].body["model"], "claude-opus-5-5", "the running task");
    assert_eq!(server.requests()[1].body["output_config"]["effort"], "high");

    // A task started afterwards uses the new settings.
    let second = start(&fixture, json!({"prompt": "task b"})).await;
    wait_for(&fixture.app, &second, status_is("completed")).await;
    assert_eq!(server.requests()[2].body["model"], "claude-sonnet-5-5");
    assert_eq!(server.requests()[2].body["output_config"]["effort"], "low");

    // Policy values are live too: sending no longer needs approval.
    let (_, restarted_view) = api(&fixture.app, "GET", "/api/config", None).await;
    assert_eq!(field(&restarted_view, "policy.require_approval")["value"], json!(["payment"]));

    // After a restart the file wins: a manager loaded from it runs on it.
    let text = fs::read_to_string(fixture.config_file()).expect("file");
    let loaded = Config::from_toml_str(&text).expect("valid");
    assert_eq!(loaded.llm.model, "claude-sonnet-5-5");
    assert_eq!(loaded.server.bind.port(), 9999);
}

// ---- per-conversation options ----

#[tokio::test]
async fn conversation_options_reach_the_request_persist_and_apply_to_follow_ups() {
    let server =
        MockServer::start(vec![text_reply("first"), text_reply("second"), text_reply("third")])
            .await;
    let fixture = fixture(&server);
    let id = start(
        &fixture,
        json!({"prompt": "hello", "options": {
            "model": "claude-sonnet-5-5", "effort": "max", "web": true, "memory": true, "skills": true,
        }}),
    )
    .await;
    let done = wait_for(&fixture.app, &id, status_is("completed")).await;
    let body = &server.requests()[0].body;
    assert_eq!(body["model"], "claude-sonnet-5-5");
    assert_eq!(body["output_config"]["effort"], "max");
    let names = tool_names(&server, 0);
    for expected in ["web_search", "web_fetch", "memory", "skill"] {
        assert!(names.contains(&expected.to_owned()), "{expected} in {names:?}");
    }
    assert_eq!(done["task"]["options"]["model"], "claude-sonnet-5-5");
    assert_eq!(done["task"]["options"]["desktop"], Value::Null);

    // The choices are stored on the task and survive a restart.
    let (app, _) = fixture.restart();
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{id}"), None).await;
    assert_eq!(loaded["task"]["options"]["effort"], "max");
    assert_eq!(loaded["task"]["options"]["web"], true);

    // Follow-ups use them.
    let (status, _) =
        api(&app, "POST", &format!("/api/tasks/{id}/messages"), Some(json!({"text": "more"})))
            .await;
    assert_eq!(status, StatusCode::OK);
    wait_for(&app, &id, |s| {
        s["task"]["status"] == "completed" && s["events"].to_string().contains("second")
    })
    .await;
    assert_eq!(server.requests()[1].body["model"], "claude-sonnet-5-5");

    // Changing options for the next run: another model, tools off. The model
    // change on a resumed conversation relaxes the thinking-block binding.
    let (status, summary) = api(
        &app,
        "PATCH",
        &format!("/api/tasks/{id}"),
        Some(json!({"options": {"model": "claude-haiku-5-5", "effort": "low", "web": false}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["options"]["model"], "claude-haiku-5-5");
    assert_eq!(summary["options"]["memory"], Value::Null, "the patch replaces the options");
    let (status, _) =
        api(&app, "POST", &format!("/api/tasks/{id}/messages"), Some(json!({"text": "again"})))
            .await;
    assert_eq!(status, StatusCode::OK);
    wait_for(&app, &id, |s| {
        s["task"]["status"] == "completed" && s["events"].to_string().contains("third")
    })
    .await;
    let third = &server.requests()[2];
    assert_eq!(third.body["model"], "claude-haiku-5-5");
    assert_eq!(third.body["output_config"]["effort"], "low");
    let names = tool_names(&server, 2);
    assert!(!names.contains(&"web_search".to_owned()), "{names:?}");
    assert!(!names.contains(&"memory".to_owned()), "{names:?}");
    assert_eq!(
        third.body["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block",
        "{}",
        third.body["thinking"]
    );
}

#[tokio::test]
async fn invalid_conversation_options_are_refused() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let workdir = fixture.workdir.display().to_string();
    for options in [
        json!({"model": "bad model!"}),
        json!({"model": "x".repeat(101)}),
        json!({"effort": "extreme"}),
        // Screen control is not supported in this fixture.
        json!({"desktop": true}),
    ] {
        let (status, body) = api(
            &fixture.app,
            "POST",
            "/api/tasks",
            Some(json!({"prompt": "hi", "workdir": workdir, "options": options})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{options}: {body}");
        assert!(body["error"].is_string());
    }
    // Blank values count as not set.
    let (status, summary) = api(
        &fixture.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "hi", "workdir": workdir, "options": {"model": "  ", "effort": ""}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    assert_eq!(summary["options"]["model"], Value::Null);
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["desktop_supported"], false);
}

/// A desktop that claims to work, so the test does not depend on the host.
struct SupportedDesktop;

impl Desktop for SupportedDesktop {
    fn platform(&self) -> &'static str {
        "Test"
    }

    fn support(&self) -> Support {
        Support::Ready
    }
}

#[tokio::test]
async fn screen_control_option_follows_what_the_pc_supports() {
    let server = MockServer::start(vec![text_reply("ok")]).await;
    let fixture = fixture(&server);
    let workdir = fixture.workdir.display().to_string();
    let body = json!({"prompt": "hi", "workdir": workdir, "options": {"desktop": true}});
    // Unsupported: refused with the Korean message.
    let (status, error) = api(&fixture.app, "POST", "/api/tasks", Some(body.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().expect("message").contains("화면 조작"), "{error}");

    // Supported: accepted, and the info says so.
    let factory = fixture.factory.clone();
    let tasks = manager(fixture.temp.path(), factory, None)
        .with_desktop_support(Some(Arc::new(SupportedDesktop)));
    let app = router(AppState::new(tasks, TOKEN.to_owned()));
    let (status, summary) = api(&app, "POST", "/api/tasks", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    assert_eq!(summary["options"]["desktop"], true);
    let (_, info) = api(&app, "GET", "/api/info", None).await;
    assert_eq!(info["desktop_supported"], true);
}

#[tokio::test]
async fn old_task_files_without_options_still_load() {
    let server = MockServer::start(vec![text_reply("ok")]).await;
    let fixture = fixture(&server);
    fixture.write_task(
        "20261101-090000-0001",
        "2026-11-01T09:00:00+09:00",
        0.5,
        "an old chat",
        json!([
            {"type": "approval_requested", "id": 1, "action": "Run in bash: rm x", "reasons": ["delete"]},
            {"type": "approval_resolved", "id": 1, "approved": true},
        ]),
    );
    let (app, _) = fixture.restart();
    let (status, loaded) = api(&app, "GET", "/api/tasks/20261101-090000-0001", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(loaded["task"]["options"]["model"], Value::Null);
    assert_eq!(loaded["events"][0]["offer"], Value::Null);
    assert_eq!(loaded["events"][1]["remember"], Value::Null);
}

// ---- memory ----

#[tokio::test]
async fn memory_files_can_be_created_edited_renamed_deleted_and_restored() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let app = &fixture.app;
    let (status, list) = api(app, "GET", "/api/memory", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["files"], json!([]));

    let (status, _) = api(
        app,
        "PUT",
        "/api/memory/file",
        Some(json!({"path": "notes/likes.md", "text": "tea", "create": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        fs::read_to_string(fixture.data().join("memories/notes/likes.md")).expect("file"),
        "tea"
    );
    let (status, _) = api(
        app,
        "PUT",
        "/api/memory/file",
        Some(json!({"path": "notes/likes.md", "text": "x", "create": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "creating over an existing file");

    let (status, _) = api(
        app,
        "PUT",
        "/api/memory/file",
        Some(json!({"path": "notes/likes.md", "text": "coffee"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, read) = api(app, "GET", "/api/memory/file?path=notes/likes.md", None).await;
    assert_eq!(read["text"], "coffee");
    let (_, list) = api(app, "GET", "/api/memory", None).await;
    assert_eq!(list["files"][0]["path"], "notes/likes.md");
    assert_eq!(list["files"][0]["size"], 6);

    // History: the create and the edit, both by the user, newest first.
    let (_, history) = api(app, "GET", "/api/memory/history?path=notes/likes.md", None).await;
    let history = history.as_array().expect("history").clone();
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|h| h["origin"] == "user"), "{history:?}");
    assert_eq!(history[0]["restorable"], true, "the edit kept the old text");
    assert_eq!(history[1]["restorable"], false, "nothing came before the create");
    let version = history[0]["version"].as_str().expect("version").to_owned();
    let (_, preview) = api(
        app,
        "GET",
        &format!("/api/memory/version?path=notes/likes.md&version={version}"),
        None,
    )
    .await;
    assert_eq!(preview["text"], "tea");

    let (status, _) = api(
        app,
        "POST",
        "/api/memory/restore",
        Some(json!({"path": "notes/likes.md", "version": version})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, read) = api(app, "GET", "/api/memory/file?path=notes/likes.md", None).await;
    assert_eq!(read["text"], "tea");
    let (_, history) = api(app, "GET", "/api/memory/history?path=notes/likes.md", None).await;
    assert_eq!(history.as_array().expect("history").len(), 3, "the restore is logged too");
    let (status, _) = api(
        app,
        "POST",
        "/api/memory/restore",
        Some(json!({"path": "notes/likes.md", "version": "versions/0000000000000-000-nope"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "only versions of this file can be restored");

    // The log marks who wrote what.
    let log = fs::read_to_string(fixture.data().join("memory-history/log.jsonl")).expect("log");
    assert!(log.lines().all(|line| line.contains("\"origin\":\"user\"")), "{log}");

    // Rename, then delete and bring it back.
    let (status, _) = api(
        app,
        "POST",
        "/api/memory/rename",
        Some(json!({"from": "notes/likes.md", "to": "likes.md"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(fixture.data().join("memories/likes.md").is_file());
    let (status, _) =
        api(app, "POST", "/api/memory/rename", Some(json!({"from": "likes.md", "to": "likes.md"})))
            .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = api(app, "DELETE", "/api/memory/file?path=likes.md", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = api(app, "GET", "/api/memory", None).await;
    assert_eq!(list["files"], json!([]));
    assert_eq!(list["deleted"][0]["path"], "likes.md");
    assert_eq!(list["deleted"][0]["origin"], "user");
    let (_, history) = api(app, "GET", "/api/memory/history?path=likes.md", None).await;
    let deleted = history.as_array().expect("history")[0].clone();
    assert_eq!(deleted["command"], "delete");
    assert_eq!(deleted["restorable"], true);
    let (status, _) = api(
        app,
        "POST",
        "/api/memory/restore",
        Some(json!({"path": "likes.md", "version": deleted["version"]})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = api(app, "GET", "/api/memory", None).await;
    assert_eq!(list["files"][0]["path"], "likes.md");
    assert_eq!(list["deleted"], json!([]));
    let (status, _) = api(app, "DELETE", "/api/memory/file?path=missing.md", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn memory_paths_cannot_leave_the_memory_folder_and_sizes_are_limited() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let app = &fixture.app;
    fs::write(fixture.data().join("secret.txt"), "top secret").expect("secret");
    fs::write(fixture.temp.path().join("outside.txt"), "outside").expect("outside");
    for path in [
        "../secret.txt",
        "../../outside.txt",
        "a/../../secret.txt",
        "..",
        "C:/Windows/win.ini",
        "a/%2e%2e/secret.txt",
        "a\\..\\..\\secret.txt",
        "",
        "folder/",
    ] {
        let write =
            api(app, "PUT", "/api/memory/file", Some(json!({"path": path, "text": "pwned"}))).await;
        let read =
            api(app, "GET", &format!("/api/memory/file?path={}", urlencode(path)), None).await;
        let delete =
            api(app, "DELETE", &format!("/api/memory/file?path={}", urlencode(path)), None).await;
        let rename =
            api(app, "POST", "/api/memory/rename", Some(json!({"from": path, "to": "x.md"}))).await;
        for (status, body) in [write, read, delete, rename] {
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
                "{path:?}: {status} {body}"
            );
            assert!(!body.to_string().contains("top secret"));
        }
    }
    let (status, _) = api(
        app,
        "POST",
        "/api/memory/rename",
        Some(json!({"from": "x.md", "to": "../escaped.md"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        fs::read_to_string(fixture.data().join("secret.txt")).expect("secret"),
        "top secret"
    );
    assert_eq!(fs::read_to_string(fixture.temp.path().join("outside.txt")).expect("o"), "outside");
    assert!(!fixture.data().join("escaped.md").exists());
    assert!(!fixture.temp.path().join("escaped.md").exists());
    // Version ids cannot point at other files either.
    let (status, _) =
        api(app, "GET", "/api/memory/version?path=a.md&version=versions/../../secret.txt", None)
            .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A leading slash is only the start of a path inside the memory folder.
    let (status, _) =
        api(app, "PUT", "/api/memory/file", Some(json!({"path": "/etc/passwd", "text": "inside"})))
            .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(fixture.data().join("memories/etc/passwd").is_file());

    let big = "x".repeat(256 * 1024 + 1);
    let (status, body) =
        api(app, "PUT", "/api/memory/file", Some(json!({"path": "big.md", "text": big}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().expect("message").contains("256KB"));
    assert!(!fixture.data().join("memories/big.md").exists());
}

fn urlencode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn memory_history_shows_claudes_changes_and_the_users_apart() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    // A change Claude made through the tool, as an older log would have it
    // (no origin field).
    let root = fixture.data().join("memories");
    let history_dir = fixture.data().join("memory-history");
    let claude =
        kairos_tools::memory::Memory::new(root).with_history(kairos_tools::memory::History {
            dir: history_dir.clone(),
            time: "2026-11-20T09:00:00+09:00".to_owned(),
            task: Some("task-1".to_owned()),
            origin: None,
        });
    claude
        .execute(&json!({"command": "create", "path": "/memories/p.md", "file_text": "v1"}))
        .expect("create");
    claude
        .execute(&json!({"command": "create", "path": "/memories/p.md", "file_text": "v2"}))
        .expect("overwrite");
    let (status, _) = api(
        &fixture.app,
        "PUT",
        "/api/memory/file",
        Some(json!({"path": "p.md", "text": "v3 by me"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, history) = api(&fixture.app, "GET", "/api/memory/history?path=p.md", None).await;
    let origins: Vec<&str> =
        history.as_array().expect("h").iter().filter_map(|h| h["origin"].as_str()).collect();
    assert_eq!(origins, ["user", "claude", "claude"]);
    assert_eq!(history[1]["task"], "task-1");
    assert_eq!(history[0]["task"], Value::Null);
}

// ---- skills ----

#[tokio::test]
async fn skills_can_be_created_edited_renamed_deleted_and_restored() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let app = &fixture.app;
    let (status, _) = api(
        app,
        "PUT",
        "/api/skills/export-pdf",
        Some(json!({"description": "Export a doc to PDF.", "content": "1. Open\n2. Export", "create": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api(
        app,
        "PUT",
        "/api/skills/export-pdf",
        Some(json!({"description": "x", "content": "y", "create": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, detail) = api(app, "GET", "/api/skills/export-pdf", None).await;
    assert_eq!(detail["description"], "Export a doc to PDF.");
    assert_eq!(detail["content"], "1. Open\n2. Export");
    let (_, list) = api(app, "GET", "/api/skills", None).await;
    assert_eq!(list[0]["name"], "export-pdf");

    let (status, _) = api(
        app,
        "PUT",
        "/api/skills/export-pdf",
        Some(json!({"description": "Better.", "content": "new steps"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, history) = api(app, "GET", "/api/skills/export-pdf/history", None).await;
    let history = history.as_array().expect("history").clone();
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|h| h["origin"] == "user"));
    let version = history[0]["version"].as_str().expect("version").to_owned();
    let (_, preview) =
        api(app, "GET", &format!("/api/skills/export-pdf/version?version={version}"), None).await;
    assert!(preview["text"].as_str().expect("text").contains("1. Open"));
    let (status, _) =
        api(app, "POST", "/api/skills/export-pdf/restore", Some(json!({"version": version}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, detail) = api(app, "GET", "/api/skills/export-pdf", None).await;
    assert_eq!(detail["description"], "Export a doc to PDF.");
    let log = fs::read_to_string(fixture.data().join("skills-history/log.jsonl")).expect("log");
    assert!(log.lines().all(|line| line.contains("\"origin\":\"user\"")), "{log}");

    let (status, _) =
        api(app, "POST", "/api/skills/export-pdf/rename", Some(json!({"to": "make-pdf"}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(fixture.data().join("skills/make-pdf/SKILL.md").is_file());
    assert!(!fixture.data().join("skills/export-pdf").exists());
    let (status, _) = api(app, "GET", "/api/skills/export-pdf", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) =
        api(app, "POST", "/api/skills/make-pdf/rename", Some(json!({"to": "make-pdf"}))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = api(app, "DELETE", "/api/skills/make-pdf", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, deleted) = api(app, "GET", "/api/deleted-skills", None).await;
    let names: Vec<&str> = deleted["deleted"]
        .as_array()
        .expect("deleted")
        .iter()
        .filter_map(|d| d["path"].as_str())
        .collect();
    assert!(names.contains(&"make-pdf") && names.contains(&"export-pdf"), "{names:?}");
    let (_, history) = api(app, "GET", "/api/skills/make-pdf/history", None).await;
    let version = history[0]["version"].clone();
    let (status, _) =
        api(app, "POST", "/api/skills/make-pdf/restore", Some(json!({"version": version}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = api(app, "GET", "/api/skills", None).await;
    assert_eq!(list[0]["name"], "make-pdf");
    let (status, _) = api(app, "DELETE", "/api/skills/nothing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn skill_names_and_sizes_are_checked_and_traversal_is_refused() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let app = &fixture.app;
    fs::write(fixture.data().join("secret.txt"), "top secret").expect("secret");
    for name in
        ["Upper", "has%20space", "..%2Fx", "a%2Fb", "-lead", "under_score", "한글", "%2E%2E"]
    {
        let (status, body) = api(
            app,
            "PUT",
            &format!("/api/skills/{name}"),
            Some(json!({"description": "d", "content": "c"})),
        )
        .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
            "{name}: {status} {body}"
        );
        let (status, _) = api(app, "GET", &format!("/api/skills/{name}"), None).await;
        assert_ne!(status, StatusCode::OK, "{name}");
        let (status, _) = api(app, "DELETE", &format!("/api/skills/{name}"), None).await;
        assert_ne!(status, StatusCode::NO_CONTENT, "{name}");
    }
    let (status, _) =
        api(app, "POST", "/api/skills/a/rename", Some(json!({"to": "../escaped"}))).await;
    assert!(status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND);
    assert!(!fixture.data().join("escaped").exists());
    assert!(fixture.data().join("secret.txt").exists());

    let long = "d".repeat(301);
    for (description, content, needle) in [
        (long.as_str(), "c", "300자"),
        ("", "c", "설명"),
        ("two\nlines", "c", "한 줄"),
        ("d", "", "내용"),
        ("d", &"x".repeat(32 * 1024 + 1), "32KB"),
    ] {
        let (status, body) = api(
            app,
            "PUT",
            "/api/skills/ok-name",
            Some(json!({"description": description, "content": content})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{needle}");
        assert!(body["error"].as_str().expect("message").contains(needle), "{body}");
    }
    assert!(!fixture.data().join("skills/ok-name").exists());
}

// ---- usage ----

#[tokio::test]
async fn usage_reports_days_models_and_the_costliest_conversations() {
    let server = MockServer::start(vec![]).await;
    let fixture = fixture(&server);
    let app = &fixture.app;

    // Nothing recorded yet.
    let (status, empty) = api(app, "GET", "/api/usage?days=7", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["days"].as_array().expect("days").len(), 7);
    assert_eq!(empty["total_usd"], 0.0);
    assert_eq!(empty["today_usd"], 0.0);
    assert_eq!(empty["top_tasks"], json!([]));
    assert_eq!(empty["daily_limit_usd"], 20.0);

    let usage = fixture.data().join("usage");
    fs::create_dir_all(&usage).expect("usage dir");
    let today = chrono::Local::now().date_naive();
    let day = |back: u64| {
        today
            .checked_sub_days(chrono::Days::new(back))
            .expect("date")
            .format("%Y-%m-%d")
            .to_string()
    };
    // An old file (no models), a new one, a corrupt one, and one outside the range.
    fs::write(
        usage.join(format!("{}.json", day(0))),
        r#"{"cost_usd":4.5,"models":{"claude-opus-5-5":4.0,"claude-haiku-5-5":0.25}}"#,
    )
    .expect("today");
    fs::write(usage.join(format!("{}.json", day(2))), r#"{"cost_usd":1.25}"#).expect("old format");
    fs::write(usage.join(format!("{}.json", day(3))), "garbage").expect("corrupt");
    fs::write(usage.join(format!("{}.json", day(40))), r#"{"cost_usd":99}"#).expect("old");
    fs::write(usage.join("notes.txt"), "ignore me").expect("stray");

    let (_, report) = api(app, "GET", "/api/usage?days=5", None).await;
    let days = report["days"].as_array().expect("days");
    assert_eq!(days.len(), 5);
    assert_eq!(days[4]["date"], day(0));
    assert_eq!(days[4]["cost_usd"], 4.5);
    assert_eq!(days[4]["models"][0]["model"], "claude-haiku-5-5");
    assert_eq!(days[2]["cost_usd"], 1.25);
    assert_eq!(days[2]["models"], json!([]));
    assert_eq!(days[1]["cost_usd"], 0.0, "a corrupt file counts as nothing");
    assert_eq!(report["today_usd"], 4.5);
    assert_eq!(report["total_usd"], 5.75);
    let (_, thirty) = api(app, "GET", "/api/usage", None).await;
    assert_eq!(thirty["days"].as_array().expect("days").len(), 30, "30 days by default");
    assert_eq!(thirty["total_usd"], 5.75, "the 40-day-old file is outside");
    let (_, wide) = api(app, "GET", "/api/usage?days=999", None).await;
    assert_eq!(wide["days"].as_array().expect("days").len(), 366, "capped");
    assert_eq!(wide["total_usd"], 5.75 + 99.0);
    let (_, one) = api(app, "GET", "/api/usage?days=0", None).await;
    assert_eq!(one["days"].as_array().expect("days").len(), 1);

    // The costliest conversations, from their summaries.
    let now = chrono::Local::now().to_rfc3339();
    let old = (chrono::Local::now() - chrono::Duration::days(90)).to_rfc3339();
    fixture.write_task("20261120-100000-0001", &now, 0.4, "cheap one", json!([]));
    fixture.write_task("20261120-100000-0002", &now, 2.5, "the big one", json!([]));
    fixture.write_task("20261120-100000-0003", &now, 0.0, "free one", json!([]));
    fixture.write_task("20250101-100000-0004", &old, 9.0, "ancient", json!([]));
    let (app, _) = fixture.restart();
    let (_, report) = api(&app, "GET", "/api/usage?days=30", None).await;
    let top: Vec<&str> = report["top_tasks"]
        .as_array()
        .expect("top")
        .iter()
        .filter_map(|t| t["title"].as_str())
        .collect();
    assert_eq!(top, ["the big one", "cheap one"]);
    assert_eq!(report["top_tasks"][0]["cost_usd"], 2.5);
}

// ---- always-allow rules ----

fn offer_of(snapshot: &Value) -> Value {
    events_of(snapshot, "approval_requested").last().expect("approval")["offer"].clone()
}

async fn answer_approval(app: &Router, id: &str, body: Value) -> (StatusCode, Value) {
    let waiting = wait_for(app, id, status_is("waiting_approval")).await;
    let request = events_of(&waiting, "approval_requested").last().expect("approval")["id"]
        .as_u64()
        .expect("id");
    api(app, "POST", &format!("/api/tasks/{id}/approvals/{request}"), Some(body)).await
}

#[tokio::test]
async fn an_always_allow_rule_is_offered_stored_used_logged_and_deleted() {
    let server = MockServer::start(vec![
        shell_reply("toolu_1", "git push origin main"),
        kairos_llm::testing::report_reply(),
        text_reply("pushed"),
        shell_reply("toolu_2", "git push origin main"),
        kairos_llm::testing::report_reply(),
        text_reply("pushed again"),
        shell_reply("toolu_3", "git push --force origin main"),
        kairos_llm::testing::report_reply(),
        text_reply("not forced"),
        shell_reply("toolu_4", "git push origin main"),
        kairos_llm::testing::report_reply(),
        text_reply("after delete"),
    ])
    .await;
    let fixture = fixture(&server);
    let first = start(&fixture, json!({"prompt": "push it"})).await;
    let waiting = wait_for(&fixture.app, &first, status_is("waiting_approval")).await;
    let offer = offer_of(&waiting);
    assert_eq!(offer["rule"]["kind"], "shell");
    assert_eq!(offer["rule"]["words"], json!(["git", "push"]));
    assert_eq!(offer["rule"]["reason"], "send");
    assert_eq!(offer["always"], true);
    let (status, _) =
        answer_approval(&fixture.app, &first, json!({"approved": true, "remember": "always"}))
            .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let done = wait_for(&fixture.app, &first, status_is("completed")).await;
    assert_eq!(events_of(&done, "approval_resolved")[0]["remember"], "always");

    let (_, rules) = api(&fixture.app, "GET", "/api/rules", None).await;
    let rules = rules.as_array().expect("rules").clone();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["rule"]["words"], json!(["git", "push"]));
    assert_eq!(rules[0]["uses"], 0);
    assert!(rules[0]["created_at"].is_string());
    assert_eq!(rules[0]["last_used_at"], Value::Null);
    let rule_id = rules[0]["id"].as_str().expect("id").to_owned();
    assert!(fixture.data().join("approval-rules.json").is_file());

    // Another conversation: the same command goes through, and the timeline says why.
    let second = start(&fixture, json!({"prompt": "push again"})).await;
    let done = wait_for(&fixture.app, &second, status_is("completed")).await;
    assert!(events_of(&done, "approval_requested").is_empty(), "no card");
    let auto = events_of(&done, "auto_approved");
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0]["scope"], "saved");
    assert_eq!(auto[0]["rule"]["words"], json!(["git", "push"]));
    assert!(auto[0]["action"].as_str().expect("action").contains("git push origin main"));
    let (_, rules) = api(&fixture.app, "GET", "/api/rules", None).await;
    assert_eq!(rules[0]["uses"], 1);
    assert!(rules[0]["last_used_at"].is_string());

    // A force push is a different thing: asked, and no rule is offered for it.
    let third = start(&fixture, json!({"prompt": "force it"})).await;
    let waiting = wait_for(&fixture.app, &third, status_is("waiting_approval")).await;
    assert_eq!(offer_of(&waiting), Value::Null);
    let (status, body) =
        answer_approval(&fixture.app, &third, json!({"approved": true, "remember": "always"}))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().expect("message").contains("기억할 수 없습니다"));
    let still = api(&fixture.app, "GET", &format!("/api/tasks/{third}"), None).await.1;
    assert_eq!(still["task"]["status"], "waiting_approval", "the card is still open");
    let (status, _) = answer_approval(&fixture.app, &third, json!({"approved": false})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for(&fixture.app, &third, status_is("completed")).await;

    // The rule survives a restart.
    let (app, _) = fixture.restart();
    let (_, rules) = api(&app, "GET", "/api/rules", None).await;
    assert_eq!(rules.as_array().expect("rules").len(), 1);

    // Deleting it brings the question back.
    let (status, _) = api(&app, "DELETE", &format!("/api/rules/{rule_id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api(&app, "DELETE", &format!("/api/rules/{rule_id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, rules) = api(&app, "GET", "/api/rules", None).await;
    assert_eq!(rules, json!([]));
    let (status, created) = api(
        &app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "push 4", "workdir": fixture.workdir.display().to_string()})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let fourth = created["id"].as_str().expect("id").to_owned();
    wait_for(&app, &fourth, status_is("waiting_approval")).await;
}

#[tokio::test]
async fn allowing_for_the_conversation_lasts_for_that_task_only() {
    let server = MockServer::start(vec![
        shell_reply("toolu_1", "git push origin a"),
        shell_reply("toolu_2", "git push origin b"),
        shell_reply("toolu_3", "git push origin a && git push --force"),
        kairos_llm::testing::report_reply(),
        text_reply("done"),
        shell_reply("toolu_4", "git push origin c"),
        kairos_llm::testing::report_reply(),
        text_reply("other task"),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start(&fixture, json!({"prompt": "push things"})).await;
    let (status, _) =
        answer_approval(&fixture.app, &id, json!({"approved": true, "remember": "task"})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // The second push needs no answer; the chained command does.
    let waiting = wait_for(&fixture.app, &id, |s| {
        s["task"]["status"] == "waiting_approval" && events_of(s, "approval_requested").len() == 2
    })
    .await;
    assert_eq!(events_of(&waiting, "auto_approved").len(), 1);
    assert_eq!(events_of(&waiting, "auto_approved")[0]["scope"], "task");
    assert_eq!(offer_of(&waiting), Value::Null, "a chained command is never offered");
    let (status, _) = answer_approval(&fixture.app, &id, json!({"approved": false})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for(&fixture.app, &id, status_is("completed")).await;

    // Nothing was stored, and a new conversation asks again.
    let (_, rules) = api(&fixture.app, "GET", "/api/rules", None).await;
    assert_eq!(rules, json!([]));
    let other = start(&fixture, json!({"prompt": "push elsewhere"})).await;
    wait_for(&fixture.app, &other, status_is("waiting_approval")).await;
}

#[tokio::test]
async fn nothing_can_be_remembered_when_no_rule_was_offered() {
    let server = MockServer::start(vec![
        shell_reply("toolu_1", "rm -rf build"),
        kairos_llm::testing::report_reply(),
        text_reply("done"),
    ])
    .await;
    let fixture = fixture(&server);
    let id = start(&fixture, json!({"prompt": "clean"})).await;
    let waiting = wait_for(&fixture.app, &id, status_is("waiting_approval")).await;
    assert_eq!(offer_of(&waiting), Value::Null, "rm takes any target: too broad");
    for remember in ["task", "always"] {
        let (status, _) =
            answer_approval(&fixture.app, &id, json!({"approved": true, "remember": remember}))
                .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{remember}");
    }
    // Denying with a remember flag is just a denial.
    let (status, _) =
        answer_approval(&fixture.app, &id, json!({"approved": false, "remember": "always"})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, rules) = api(&fixture.app, "GET", "/api/rules", None).await;
    assert_eq!(rules, json!([]));
}

#[tokio::test]
async fn stored_rules_are_bounded_by_the_conversation_ask_every_command_switch() {
    // A review of every command overrides rules.
    let server = MockServer::start(vec![
        shell_reply("toolu_1", "git push origin main"),
        kairos_llm::testing::report_reply(),
        text_reply("pushed"),
        shell_reply("toolu_2", "git push origin main"),
        kairos_llm::testing::report_reply(),
        text_reply("pushed"),
    ])
    .await;
    let fixture = fixture(&server);
    let first = start(&fixture, json!({"prompt": "push"})).await;
    answer_approval(&fixture.app, &first, json!({"approved": true, "remember": "always"})).await;
    wait_for(&fixture.app, &first, status_is("completed")).await;
    let second = start(&fixture, json!({"prompt": "push", "ask_every_command": true})).await;
    let waiting = wait_for(&fixture.app, &second, status_is("waiting_approval")).await;
    assert_eq!(offer_of(&waiting), Value::Null);
}
