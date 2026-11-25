//! Schedules, the backlog, watchers and the heartbeat, driven with injected
//! time against a scripted Messages API.

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use chrono::{DateTime, FixedOffset, Utc};
use http_body_util::BodyExt;
use kairos_core::{
    DataDirs,
    agent::Settings,
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ProactiveConfig,
        ProactiveMode, ShellApproval,
    },
    proactive::{
        Origin,
        backlog::{ItemPatch, NewItem, Source, Status as ItemStatus},
        schedule::Rule,
        schedules::{SchedulePatch, ScheduleSpec},
        watchers::{WatchKind, WatcherSpec},
    },
    testing,
    toolbox::Toolbox,
    usage::Ledger,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, ClientFactory, TaskManager, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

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

fn client_for(base_url: &str) -> Result<Client, String> {
    let options = ClientOptions {
        base_url: base_url.to_owned(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    Client::new("test-key", options).map_err(|e| e.to_string())
}

fn factory(server: &MockServer) -> ClientFactory {
    let base_url = server.base_url.clone();
    Arc::new(move || client_for(&base_url))
}

struct Fixture {
    temp: Arc<tempfile::TempDir>,
    state: AppState,
    app: Router,
}

fn manager(
    root: &std::path::Path,
    factory: ClientFactory,
    max_running: usize,
    toolbox: Toolbox,
) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(settings(), toolbox, dirs, root.join("default"), factory, max_running)
}

fn fixture_with(server: &MockServer, max_running: usize, toolbox: Toolbox) -> Fixture {
    let temp = Arc::new(tempfile::tempdir().expect("temp dir"));
    let tasks = manager(temp.path(), factory(server), max_running, toolbox);
    let state = AppState::new(tasks, TOKEN.to_owned());
    let app = router(state.clone());
    Fixture { temp, state, app }
}

fn fixture(server: &MockServer) -> Fixture {
    fixture_with(server, 5, Toolbox { proactive: true, ..testing::toolbox() })
}

impl Fixture {
    fn tasks(&self) -> &TaskManager {
        self.state.tasks()
    }

    fn root(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    /// A new process over the same data folder.
    fn restart(&self, server: &MockServer) -> Fixture {
        let toolbox = Toolbox { proactive: true, ..testing::toolbox() };
        let tasks = manager(self.temp.path(), factory(server), 5, toolbox);
        let state = AppState::new(tasks, TOKEN.to_owned());
        let app = router(state.clone());
        Fixture { temp: self.temp.clone(), state, app }
    }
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

fn seoul() -> FixedOffset {
    FixedOffset::east_opt(9 * 3600).expect("offset")
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).expect("time").with_timezone(&Utc)
}

/// 03:00 UTC (noon in Seoul) on the machine's current day: the status screen counts "today" by
/// the real clock, so a tick that is checked there has to happen on it.
fn noon_today() -> DateTime<Utc> {
    at(&format!("{}T03:00:00Z", chrono::Local::now().format("%Y-%m-%d")))
}

fn text_reply(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

fn tool_reply(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

async fn finished(app: &Router, id: &str) -> Value {
    for _ in 0..500 {
        let (_, snapshot) = api(app, "GET", &format!("/api/tasks/{id}"), None).await;
        let status = snapshot["task"]["status"].as_str().unwrap_or("");
        if !matches!(status, "running" | "waiting_approval" | "waiting_answer") {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("task {id} did not finish");
}

fn daily(time: &str) -> Rule {
    Rule::Daily { time: time.to_owned() }
}

fn make_schedule(fixture: &Fixture, name: &str, rule: Rule, now: DateTime<Utc>) -> String {
    fixture
        .tasks()
        .schedules()
        .create(ScheduleSpec::new(name, "Summarize my mail", rule), &Origin::user(), now, &seoul())
        .expect("created")
        .id
}

// ----- schedules -----

#[tokio::test]
async fn schedules_are_managed_over_the_api() {
    let server = MockServer::start(vec![]).await;
    let f = fixture(&server);
    let (status, made) = api(
        &f.app,
        "POST",
        "/api/schedules",
        Some(json!({"name": "Report", "prompt": "Write the report", "rule": {"kind": "daily", "time": "09:00"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["enabled"], true);
    assert_eq!(made["catch_up"], true);
    assert!(made["next_run"].is_string());
    assert_eq!(made["last_result"], "아직 실행하지 않음");
    let id = made["id"].as_str().expect("id").to_owned();

    // Bad input gets a Korean message.
    for (body, expected) in [
        (json!({"prompt": "p", "rule": {"kind": "interval", "minutes": 5}}), "15분"),
        (json!({"prompt": " ", "rule": {"kind": "daily", "time": "09:00"}}), "프롬프트"),
        (json!({"prompt": "p", "rule": {"kind": "once", "at": "2001-01-01T00:00"}}), "지난"),
        (json!({"prompt": "p", "rule": {"kind": "weekly", "days": [], "time": "09:00"}}), "요일"),
        (json!({"prompt": "p"}), "규칙"),
    ] {
        let (status, error) = api(&f.app, "POST", "/api/schedules", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["error"].as_str().expect("message").contains(expected), "{error}");
    }

    let (_, paused) =
        api(&f.app, "PATCH", &format!("/api/schedules/{id}"), Some(json!({"enabled": false})))
            .await;
    assert_eq!(paused["enabled"], false);
    assert!(paused["next_run"].is_null());
    let (_, renamed) = api(
        &f.app,
        "PATCH",
        &format!("/api/schedules/{id}"),
        Some(json!({"name": "Weekly", "rule": {"kind": "weekly", "days": [1, 5], "time": "07:30"}, "catch_up": false})),
    )
    .await;
    assert_eq!(renamed["rule"], json!({"kind": "weekly", "days": [1, 5], "time": "07:30"}));
    assert_eq!(renamed["catch_up"], false);
    let (_, list) = api(&f.app, "GET", "/api/schedules", None).await;
    assert_eq!(list.as_array().expect("list").len(), 1);

    let (status, history) = api(&f.app, "GET", "/api/proactive/history/schedules", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history.as_array().expect("history").len(), 3);
    let (status, _) = api(&f.app, "DELETE", &format!("/api/schedules/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api(&f.app, "DELETE", &format!("/api/schedules/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_due_schedule_starts_one_tagged_conversation_and_never_fires_twice() {
    let server =
        MockServer::start(vec![text_reply("Mail summarized."), text_reply("again?")]).await;
    let f = fixture(&server);
    let created = at("2026-11-23T20:00:00Z"); // 05:00 on 11-24 in Seoul
    let id = make_schedule(&f, "Morning mail", daily("09:00"), created);
    let tz = seoul();
    // 08:59 local: not yet.
    f.tasks().scheduler_tick(at("2026-11-23T23:59:00Z"), &tz);
    assert!(f.tasks().list().is_empty());
    // 09:00:20 local.
    let due = at("2026-11-24T00:00:20Z");
    f.tasks().scheduler_tick(due, &tz);
    let list = f.tasks().list();
    assert_eq!(list.len(), 1);
    let task = &list[0];
    assert_eq!(task.title, "Morning mail · 11/24 09:00");
    assert!(task.title_manual);
    assert_eq!(task.origin_ref.as_deref(), Some(id.as_str()));
    let snapshot = finished(&f.app, &task.id).await;
    assert_eq!(snapshot["task"]["origin"], "scheduled");
    assert_eq!(snapshot["task"]["status"], "completed");

    // Further passes and a restart do not run it again.
    f.tasks().scheduler_tick(due + chrono::Duration::seconds(15), &tz);
    let restarted = f.restart(&server);
    restarted.tasks().scheduler_tick(due + chrono::Duration::seconds(30), &tz);
    assert_eq!(f.tasks().list().len(), 1);
    assert_eq!(server.requests().len(), 1);

    // The listing links to the conversation and shows its result.
    let (_, schedules) = api(&f.app, "GET", "/api/schedules", None).await;
    assert_eq!(schedules[0]["last_task"]["id"], task.id.as_str());
    assert!(
        schedules[0]["last_result"].as_str().expect("text").starts_with("완료 · Mail summarized")
    );
    // Next day it fires again.
    f.tasks().scheduler_tick(at("2026-11-25T00:00:05Z"), &tz);
    assert_eq!(f.tasks().list().len(), 2);
}

#[tokio::test]
async fn missed_firings_run_once_or_are_skipped() {
    let server = MockServer::start(vec![text_reply("ok"), text_reply("ok")]).await;
    let f = fixture(&server);
    let created = at("2026-11-20T00:00:00Z");
    let catching = make_schedule(&f, "Catches up", daily("09:00"), created);
    let skipping = make_schedule(&f, "Skips", daily("09:00"), created);
    f.tasks()
        .schedules()
        .update(
            &skipping,
            SchedulePatch { catch_up: Some(false), ..Default::default() },
            &Origin::user(),
            created,
            &seoul(),
        )
        .expect("patched");
    // The app was off for four days and starts at 15:00 local.
    let back = at("2026-11-24T06:00:00Z");
    f.tasks().scheduler_tick(back, &seoul());
    let list = f.tasks().list();
    assert_eq!(list.len(), 1, "one catch-up run, no burst");
    assert_eq!(list[0].origin_ref.as_deref(), Some(catching.as_str()));
    let skipped = f.tasks().schedules().get(&skipping).expect("stored");
    assert!(skipped.last_skipped_at.is_some());
    assert!(skipped.last_task_id.is_none());
    // Neither runs again until the next 09:00.
    f.tasks().scheduler_tick(back + chrono::Duration::minutes(1), &seoul());
    assert_eq!(f.tasks().list().len(), 1);
}

#[tokio::test]
async fn a_paused_schedule_does_not_fire_and_resuming_does_not_catch_up() {
    let server = MockServer::start(vec![]).await;
    let f = fixture(&server);
    let created = at("2026-11-20T00:00:00Z");
    let id = make_schedule(&f, "Paused", daily("09:00"), created);
    f.tasks()
        .schedules()
        .update(
            &id,
            SchedulePatch { enabled: Some(false), ..Default::default() },
            &Origin::user(),
            created,
            &seoul(),
        )
        .expect("paused");
    f.tasks().scheduler_tick(at("2026-11-24T00:00:10Z"), &seoul());
    assert!(f.tasks().list().is_empty());
    let resumed_at = at("2026-11-24T06:00:00Z");
    f.tasks()
        .schedules()
        .update(
            &id,
            SchedulePatch { enabled: Some(true), ..Default::default() },
            &Origin::user(),
            resumed_at,
            &seoul(),
        )
        .expect("resumed");
    f.tasks().scheduler_tick(resumed_at + chrono::Duration::minutes(1), &seoul());
    assert!(f.tasks().list().is_empty(), "the days it was paused are not missed firings");
}

#[tokio::test]
async fn a_firing_waits_for_a_free_place_instead_of_being_dropped() {
    // One task at a time. The first task asks a question and so stays active.
    let server = MockServer::start(vec![
        tool_reply(vec![json!({"type": "tool_use", "id": "q", "name": "ask_user", "input": {"question": "Which?"}})]),
        text_reply("scheduled run done"),
    ])
    .await;
    let f = fixture_with(&server, 1, Toolbox { proactive: true, ..testing::toolbox() });
    let (_, first) = api(
        &f.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "Hold the place", "workdir": f.temp.path().display().to_string()})),
    )
    .await;
    let first_id = first["id"].as_str().expect("id").to_owned();
    for _ in 0..200 {
        let (_, snapshot) = api(&f.app, "GET", &format!("/api/tasks/{first_id}"), None).await;
        if snapshot["task"]["status"] == "waiting_answer" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let created = at("2026-11-23T20:00:00Z");
    let id = make_schedule(&f, "Waits", daily("09:00"), created);
    let due = at("2026-11-24T00:00:10Z");
    f.tasks().scheduler_tick(due, &seoul());
    let waiting = f.tasks().schedules().get(&id).expect("stored");
    assert!(waiting.pending, "kept waiting");
    assert_eq!(f.tasks().list().len(), 1);
    // Still full a while later, then a place frees up.
    f.tasks().scheduler_tick(due + chrono::Duration::minutes(30), &seoul());
    assert_eq!(f.tasks().list().len(), 1);
    f.tasks().stop(&first_id).expect("stopped");
    f.tasks().scheduler_tick(due + chrono::Duration::minutes(31), &seoul());
    let list = f.tasks().list();
    assert_eq!(list.len(), 2, "the waiting firing started");
    assert!(!f.tasks().schedules().get(&id).expect("stored").pending);
    // Not started twice.
    f.tasks().scheduler_tick(due + chrono::Duration::minutes(32), &seoul());
    assert_eq!(f.tasks().list().len(), 2);
}

#[tokio::test]
async fn run_now_starts_a_conversation_without_moving_the_schedule() {
    let server = MockServer::start(vec![text_reply("done")]).await;
    let f = fixture(&server);
    let (_, made) = api(
        &f.app,
        "POST",
        "/api/schedules",
        Some(json!({"name": "Now", "prompt": "Do it now", "rule": {"kind": "daily", "time": "03:00"}})),
    )
    .await;
    let id = made["id"].as_str().expect("id");
    let (status, task) = api(&f.app, "POST", &format!("/api/schedules/{id}/run"), None).await;
    assert_eq!(status, StatusCode::CREATED);
    let snapshot = finished(&f.app, task["id"].as_str().expect("id")).await;
    assert_eq!(snapshot["task"]["origin"], "scheduled");
    let (_, after) = api(&f.app, "GET", "/api/schedules", None).await;
    assert_eq!(after[0]["next_run"], made["next_run"]);
    assert_eq!(after[0]["last_task"]["id"], task["id"]);
}

// ----- backlog -----

#[tokio::test]
async fn the_backlog_is_managed_over_the_api() {
    let server = MockServer::start(vec![text_reply("started")]).await;
    let f = fixture(&server);
    let mut ids = Vec::new();
    for title in ["First", "Second", "Third"] {
        let (status, item) =
            api(&f.app, "POST", "/api/backlog", Some(json!({"title": title, "detail": "d"}))).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(item["status"], "todo");
        assert_eq!(item["source"], "user");
        ids.push(item["id"].as_str().expect("id").to_owned());
    }
    let order = |list: &Value| -> Vec<String> {
        list.as_array()
            .expect("list")
            .iter()
            .map(|i| i["title"].as_str().expect("t").to_owned())
            .collect()
    };
    let (_, list) = api(&f.app, "GET", "/api/backlog", None).await;
    assert_eq!(order(&list), ["First", "Second", "Third"]);
    api(&f.app, "POST", &format!("/api/backlog/{}/move", ids[2]), Some(json!({"before": ids[0]})))
        .await;
    let (_, list) = api(&f.app, "GET", "/api/backlog", None).await;
    assert_eq!(order(&list), ["Third", "First", "Second"]);
    let (status, _) = api(
        &f.app,
        "POST",
        &format!("/api/backlog/{}/move", ids[0]),
        Some(json!({"before": null})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, edited) = api(
        &f.app,
        "PATCH",
        &format!("/api/backlog/{}", ids[1]),
        Some(json!({"title": "Second!", "detail": "more"})),
    )
    .await;
    assert_eq!(edited["title"], "Second!");
    let (status, error) =
        api(&f.app, "PATCH", &format!("/api/backlog/{}", ids[1]), Some(json!({"status": "nope"})))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().expect("m").contains("상태"));
    let (status, error) = api(&f.app, "POST", "/api/backlog", Some(json!({"title": " "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().expect("m").contains("제목"));

    // Starting opens a conversation with the item as the prompt and links back.
    let (status, task) = api(&f.app, "POST", &format!("/api/backlog/{}/start", ids[1]), None).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(task["title"], "Second!");
    assert!(task["prompt"].as_str().expect("p").starts_with("Second!"));
    let (_, list) = api(&f.app, "GET", "/api/backlog", None).await;
    let started = list
        .as_array()
        .expect("l")
        .iter()
        .find(|i| i["id"] == ids[1].as_str())
        .expect("item")
        .clone();
    assert_eq!(started["status"], "in_progress");
    assert_eq!(started["task_id"], task["id"]);
    // Once the conversation completes the item is done.
    finished(&f.app, task["id"].as_str().expect("id")).await;
    let (_, list) = api(&f.app, "GET", "/api/backlog", None).await;
    let done = list
        .as_array()
        .expect("l")
        .iter()
        .find(|i| i["id"] == ids[1].as_str())
        .expect("item")
        .clone();
    assert_eq!(done["status"], "done");
    // It cannot be started twice.
    let (status, _) = api(&f.app, "POST", &format!("/api/backlog/{}/start", ids[1]), None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = api(&f.app, "DELETE", &format!("/api/backlog/{}", ids[0]), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn suggestions_count_in_info_and_questions_can_be_answered() {
    let server = MockServer::start(vec![]).await;
    let f = fixture(&server);
    let backlog = f.tasks().backlog();
    let mut question =
        NewItem::suggestion(Source::Heartbeat, "Which folder holds the receipts?", "");
    question.kind = kairos_core::proactive::backlog::Kind::Question;
    let question = backlog.add(question, &Origin::heartbeat(), Utc::now()).expect("q");
    backlog
        .add(
            NewItem::suggestion(Source::Claude, "Archive old files", ""),
            &Origin::claude("t"),
            Utc::now(),
        )
        .expect("s");
    let (_, info) = api(&f.app, "GET", "/api/info", None).await;
    assert_eq!(info["backlog_suggested"], 2);
    assert_eq!(info["proactive_mode"], "off", "the heartbeat is off until the owner turns it on");
    let (status, answered) = api(
        &f.app,
        "POST",
        &format!("/api/backlog/{}/answer", question.id),
        Some(json!({"answer": "D:/Receipts"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answered["status"], "done");
    let (_, info) = api(&f.app, "GET", "/api/info", None).await;
    assert_eq!(info["backlog_suggested"], 1);
    let (status, _) = api(
        &f.app,
        "POST",
        &format!("/api/backlog/{}/answer", question.id),
        Some(json!({"answer": " "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ----- heartbeat -----

fn decision(value: Value) -> MockReply {
    text_reply(&value.to_string())
}

fn config(mode: ProactiveMode) -> ProactiveConfig {
    ProactiveConfig { mode, ..ProactiveConfig::default() }
}

#[tokio::test]
async fn a_tick_adds_suggestions_notifies_and_spends_from_its_own_line() {
    let server = MockServer::start(vec![decision(json!({
        "suggestions": [{"title": "Archive the old reports", "detail": "They are from 2024."}],
        "message": {"kind": "question", "text": "Should I clean the Downloads folder?"},
        "start": null
    }))])
    .await;
    let f = fixture(&server);
    f.tasks().set_proactive(config(ProactiveMode::Suggest), "");
    let mut notices = f.tasks().activity().subscribe();
    let now = noon_today();
    let record = f.tasks().heartbeat_tick(now, &seoul(), false).await;
    assert_eq!(record.outcome, "asked", "{record:?}");
    assert_eq!(record.suggestions, 1);
    assert!(record.model_called && record.cost_usd > 0.0);

    let items = f.tasks().backlog().list();
    assert_eq!(items.len(), 2);
    assert!(
        items.iter().all(|i| i.source == Source::Heartbeat && i.status == ItemStatus::Suggested)
    );
    let note = notices.try_recv().expect("the user is told");
    assert_eq!(note.kind, "proactive");
    assert_eq!(note.task_id, "~backlog");
    assert!(note.text.contains("Downloads"));

    let model = &server.requests()[0].body;
    assert_eq!(model["model"], "claude-haiku-5-5", "the small model, not the main one");
    assert!(model.get("tools").is_none_or(|t| t.as_array().is_some_and(Vec::is_empty)), "no tools");
    assert!(
        model["system"][0]["text"].as_str().expect("system").contains("strict")
            || model["system"][0]["text"].as_str().expect("system").contains("one JSON object")
    );

    // The spend is on the heartbeat's own line, and in the total.
    let ledger = Ledger::new(f.root().join("usage"));
    assert!(ledger.heartbeat_today() > 0.0);
    assert!((ledger.today() - ledger.heartbeat_today()).abs() < 1e-12);
    let (_, usage) = api(&f.app, "GET", "/api/usage?days=3", None).await;
    assert!(usage["heartbeat_today_usd"].as_f64().expect("number") > 0.0);
    assert_eq!(usage["days"][2]["heartbeat_usd"], usage["heartbeat_today_usd"]);
    let (_, status) = api(&f.app, "GET", "/api/proactive", None).await;
    assert_eq!(status["last_tick"]["outcome"], "asked");
    assert_eq!(status["proposals_today"], 2);
    assert_eq!(status["suggested"], 2);
}

#[tokio::test]
async fn an_unchanged_situation_skips_the_model_call() {
    let server = MockServer::start(vec![
        decision(json!({"suggestions": [], "message": null, "start": null})),
        decision(json!({"suggestions": [], "message": null, "start": null})),
        decision(json!({"suggestions": [{"title": "New idea"}], "message": null, "start": null})),
    ])
    .await;
    let f = fixture(&server);
    f.tasks().set_proactive(config(ProactiveMode::Suggest), "");
    let first = f.tasks().heartbeat_tick(at("2026-11-24T03:00:00Z"), &seoul(), false).await;
    assert_eq!(first.outcome, "nothing");
    assert_eq!(server.requests().len(), 1);
    // Hours later, nothing changed: no request at all, so no cost.
    let second = f.tasks().heartbeat_tick(at("2026-11-24T09:00:00Z"), &seoul(), false).await;
    assert_eq!((second.outcome.as_str(), second.reason.as_deref()), ("skipped", Some("unchanged")));
    assert!(!second.model_called);
    assert_eq!(server.requests().len(), 1);
    // The button forces a look.
    let manual = f.tasks().heartbeat_tick(at("2026-11-24T09:05:00Z"), &seoul(), true).await;
    assert!(manual.model_called);
    assert_eq!(server.requests().len(), 2);
    // A change (a new backlog item) is looked at again.
    f.tasks()
        .backlog()
        .add(NewItem::user("Pay the rent", ""), &Origin::user(), Utc::now())
        .expect("added");
    let third = f.tasks().heartbeat_tick(at("2026-11-24T10:00:00Z"), &seoul(), false).await;
    assert_eq!(third.outcome, "suggested");
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn a_dismissed_suggestion_never_comes_back() {
    let idea = json!({"suggestions": [{"title": "Clean up the Downloads folder"}], "message": null, "start": null});
    let server =
        MockServer::start(vec![decision(idea.clone()), decision(idea.clone()), decision(idea)])
            .await;
    let f = fixture(&server);
    f.tasks().set_proactive(config(ProactiveMode::Suggest), "");
    f.tasks().heartbeat_tick(at("2026-11-24T03:00:00Z"), &seoul(), false).await;
    let item = f.tasks().backlog().list().remove(0);
    let (status, _) = api(
        &f.app,
        "PATCH",
        &format!("/api/backlog/{}", item.id),
        Some(json!({"status": "dismissed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The model proposes it again (reworded); it is not added.
    let again = f.tasks().heartbeat_tick(at("2026-11-24T05:00:00Z"), &seoul(), true).await;
    assert_eq!(again.suggestions, 0);
    assert_eq!(again.outcome, "nothing");
    assert_eq!(f.tasks().backlog().list().len(), 1);
    // And what it decided is fed back to the model.
    let sent = server.requests()[1].conversation()[0]["content"][0]["text"]
        .as_str()
        .expect("text")
        .to_owned();
    assert!(sent.contains("dismissed: Clean up the Downloads folder"), "{sent}");
}

#[tokio::test]
async fn bad_answers_and_failures_are_silent() {
    let server = MockServer::start(vec![
        text_reply("Sorry, I cannot produce JSON right now."),
        MockReply::status(500, "api_error", "boom"),
        decision(json!({"suggestions": "everything", "message": 5})),
    ])
    .await;
    let f = fixture(&server);
    f.tasks().set_proactive(config(ProactiveMode::Suggest), "");
    let mut notices = f.tasks().activity().subscribe();
    let first = f.tasks().heartbeat_tick(at("2026-11-24T03:00:00Z"), &seoul(), true).await;
    assert_eq!((first.outcome.as_str(), first.reason.as_deref()), ("failed", Some("unreadable")));
    let second = f.tasks().heartbeat_tick(at("2026-11-24T04:00:00Z"), &seoul(), true).await;
    assert_eq!(
        (second.outcome.as_str(), second.reason.as_deref()),
        ("failed", Some("model_error"))
    );
    let third = f.tasks().heartbeat_tick(at("2026-11-24T05:00:00Z"), &seoul(), true).await;
    assert_eq!(third.reason.as_deref(), Some("unreadable"));
    assert!(f.tasks().backlog().list().is_empty());
    assert!(notices.try_recv().is_err(), "failures never reach the user");
    // An unusable answer is not asked again until something changes.
    let skipped = f.tasks().heartbeat_tick(at("2026-11-24T06:00:00Z"), &seoul(), false).await;
    assert_eq!(skipped.reason.as_deref(), Some("unchanged"));
}

#[tokio::test]
async fn each_mode_allows_only_its_own_actions() {
    // Suggest mode: a request to start a task is ignored.
    let server = MockServer::start(vec![decision(json!({"suggestions": [], "message": null, "start": {"title": "Read it", "prompt": "Read the file"}}))]).await;
    let f = fixture(&server);
    f.tasks().set_proactive(config(ProactiveMode::Suggest), "");
    let record = f.tasks().heartbeat_tick(at("2026-11-24T03:00:00Z"), &seoul(), true).await;
    assert!(record.started_task.is_none());
    assert!(f.tasks().list().is_empty());
    assert!(f.tasks().backlog().list().is_empty());

    // Off: nothing runs, and the button says so.
    f.tasks().set_proactive(config(ProactiveMode::Off), "");
    let off = f.tasks().heartbeat_tick(at("2026-11-24T04:00:00Z"), &seoul(), true).await;
    assert_eq!(off.reason.as_deref(), Some("off"));
    assert_eq!(server.requests().len(), 1);
    let (status, error) = api(&f.app, "POST", "/api/proactive/tick", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(error["error"].as_str().expect("m").contains("꺼져"));
    assert!(!f.tasks().heartbeat_due(at("2026-11-30T00:00:00Z")));
}

#[tokio::test]
async fn act_mode_starts_a_tagged_small_budget_task_and_announces_it() {
    let server = MockServer::start(vec![
        decision(json!({"suggestions": [], "message": null, "start": {"title": "Read the new report", "prompt": "Read report.pdf and summarize it"}})),
        text_reply("Summary written."),
    ])
    .await;
    let f = fixture(&server);
    f.tasks().set_proactive(
        ProactiveConfig {
            mode: ProactiveMode::Act,
            act_task_usd: 0.25,
            ..ProactiveConfig::default()
        },
        "",
    );
    let mut notices = f.tasks().activity().subscribe();
    let record = f.tasks().heartbeat_tick(noon_today(), &seoul(), true).await;
    assert_eq!(record.outcome, "started", "{record:?}");
    let id = record.started_task.expect("task");
    let snapshot = finished(&f.app, &id).await;
    assert_eq!(snapshot["task"]["origin"], "self_started");
    assert_eq!(snapshot["task"]["title"], "Read the new report");
    let note = notices.try_recv().expect("announced");
    assert_eq!((note.kind.as_str(), note.task_id.as_str()), ("proactive", id.as_str()));
    // The backlog shows it in progress, linked to the conversation.
    let item = f.tasks().backlog().list().remove(0);
    assert_eq!((item.status, item.task_id.as_deref()), (ItemStatus::InProgress, Some(id.as_str())));
    // The run used the self-started instructions and had no creation tools.
    let run_request = &server.requests()[1].body;
    let system = run_request["system"][0]["text"].as_str().expect("system");
    assert!(system.contains("Started by Kairos itself"));
    let names: Vec<&str> = run_request["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names.contains(&"schedule_create") && !names.contains(&"ui_elements"), "{names:?}");
    // It shows in the status as a start of the day.
    let (_, status) = api(&f.app, "GET", "/api/proactive", None).await;
    assert_eq!(status["starts_today"], 1);
}

#[tokio::test]
async fn act_mode_is_limited_per_day() {
    let start = |n: u32| {
        decision(
            json!({"start": {"title": format!("Task number {n} to read"), "prompt": "Read it"}}),
        )
    };
    let server =
        MockServer::start(vec![start(1), text_reply("ok"), start(2), text_reply("ok"), start(3)])
            .await;
    let f = fixture(&server);
    f.tasks().set_proactive(
        ProactiveConfig {
            mode: ProactiveMode::Act,
            act_max_per_day: 2,
            max_per_day: 1,
            ..ProactiveConfig::default()
        },
        "",
    );
    for hour in 3..5 {
        let record = f
            .tasks()
            .heartbeat_tick(at(&format!("2026-11-24T0{hour}:00:00Z")), &seoul(), true)
            .await;
        assert_eq!(record.outcome, "started", "{record:?}");
    }
    let third = f.tasks().heartbeat_tick(at("2026-11-24T06:00:00Z"), &seoul(), true).await;
    assert_ne!(third.outcome, "started");
    assert_eq!(f.tasks().list().len(), 2);
}

#[tokio::test]
async fn the_daily_caps_quiet_hours_and_suggestion_limit_hold() {
    let many = json!({"suggestions": [{"title": "Idea number one"}, {"title": "Something else entirely"}, {"title": "A third unrelated thing"}]});
    let server = MockServer::start(vec![decision(many.clone()), decision(many)]).await;
    let f = fixture(&server);
    f.tasks().set_proactive(
        ProactiveConfig { max_per_day: 2, ..config(ProactiveMode::Suggest) },
        "22:00-08:00",
    );
    // 03:00 local is quiet: skipped without a request; the button ignores quiet hours.
    let quiet = f.tasks().heartbeat_tick(at("2026-11-23T18:00:00Z"), &seoul(), false).await;
    assert_eq!(quiet.reason.as_deref(), Some("quiet_hours"));
    assert!(server.requests().is_empty());
    let daytime = at("2026-11-24T03:00:00Z"); // 12:00 local
    let record = f.tasks().heartbeat_tick(daytime, &seoul(), false).await;
    assert_eq!(record.suggestions, 2, "at most two a day");
    assert_eq!(f.tasks().backlog().list().len(), 2);
    // The day's allowance is used up: no more calls today, even when forced by a change.
    f.tasks()
        .backlog()
        .add(NewItem::user("Something changed", ""), &Origin::user(), Utc::now())
        .expect("added");
    let capped =
        f.tasks().heartbeat_tick(daytime + chrono::Duration::hours(1), &seoul(), false).await;
    assert_eq!(capped.reason.as_deref(), Some("proposals_cap"));
    assert_eq!(server.requests().len(), 1);
    // Tomorrow it starts over.
    let next_day =
        f.tasks().heartbeat_tick(daytime + chrono::Duration::days(1), &seoul(), false).await;
    assert!(next_day.model_called);

    // The heartbeat's own money cap.
    let tiny = MockServer::start(vec![
        decision(json!({"suggestions": []})),
        decision(json!({"suggestions": []})),
    ])
    .await;
    let g = fixture(&tiny);
    g.tasks().set_proactive(
        ProactiveConfig { daily_usd: 0.000_01, ..config(ProactiveMode::Suggest) },
        "",
    );
    let first = g.tasks().heartbeat_tick(daytime, &seoul(), true).await;
    assert!(first.model_called);
    let over = g.tasks().heartbeat_tick(daytime + chrono::Duration::hours(1), &seoul(), true).await;
    assert_eq!(over.reason.as_deref(), Some("daily_cap"));
    assert_eq!(tiny.requests().len(), 1);
}

#[tokio::test]
async fn the_context_holds_what_changed_and_stays_small() {
    let temp = tempfile::tempdir().expect("temp");
    let memories = temp.path().join("data/memories");
    fs::create_dir_all(&memories).expect("memories");
    fs::write(
        memories.join("preferences.md"),
        format!("Prefers Korean replies.\n{}", "x".repeat(5000)),
    )
    .expect("prefs");
    let watched = temp.path().join("watched");
    fs::create_dir_all(&watched).expect("watched");
    let server = MockServer::start(vec![
        tool_reply(vec![json!({"type": "tool_use", "id": "q", "name": "ask_user", "input": {"question": "Which sheet?"}})]),
        decision(json!({})),
        decision(json!({})),
        decision(json!({})),
    ])
    .await;
    let toolbox = Toolbox { proactive: true, memory: Some(memories), ..testing::toolbox() };
    let tasks = manager(temp.path(), factory(&server), 5, toolbox);
    let state = AppState::new(tasks, TOKEN.to_owned());
    let app = router(state.clone());
    let tasks = state.tasks();
    tasks.set_proactive(config(ProactiveMode::Suggest), "");

    // A conversation waiting for an answer, a schedule, a backlog item and a folder watcher.
    let (_, started) = api(
        &app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "Fill in the sheet", "workdir": temp.path().display().to_string()})),
    )
    .await;
    let task_id = started["id"].as_str().expect("id").to_owned();
    for _ in 0..200 {
        let (_, s) = api(&app, "GET", &format!("/api/tasks/{task_id}"), None).await;
        if s["task"]["status"] == "waiting_answer" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tasks
        .backlog()
        .add(NewItem::user("Renew the passport", ""), &Origin::user(), Utc::now())
        .expect("added");
    tasks
        .schedules()
        .create(
            ScheduleSpec::new("Weekly review", "p", daily("09:00")),
            &Origin::user(),
            Utc::now(),
            &seoul(),
        )
        .expect("schedule");
    let spec = WatcherSpec {
        name: "Downloads".to_owned(),
        enabled: true,
        watch: WatchKind::Folder { path: watched.display().to_string(), glob: None },
        keep_runs: None,
    };
    tasks.watchers().create(spec, &Origin::user(), Utc::now()).expect("watcher");

    // First tick: the baseline of the folder is taken; nothing is reported yet.
    tasks.heartbeat_tick(at("2026-11-24T03:00:00Z"), &seoul(), true).await;
    fs::write(watched.join("invoice-2026.pdf"), "x").expect("file");
    tasks.heartbeat_tick(at("2026-11-24T04:00:00Z"), &seoul(), true).await;
    // Third tick: the new file was reported once, to the second tick only.
    tasks.heartbeat_tick(at("2026-11-24T05:00:00Z"), &seoul(), true).await;
    let texts: Vec<String> = server
        .requests()
        .iter()
        .skip(1)
        .map(|r| r.conversation()[0]["content"][0]["text"].as_str().expect("text").to_owned())
        .collect();
    let second = &texts[0];
    assert!(second.contains("Renew the passport"));
    assert!(second.contains("Weekly review"));
    assert!(
        second.contains("Fill in the sheet") && second.contains("Which sheet?"),
        "pending question: {second}"
    );
    assert!(second.contains("Prefers Korean replies"));
    assert!(second.contains("Local time: 2026-11-24 (Tuesday) 12:00"), "{second}");
    assert!(second.chars().count() < 14_000);
    assert!(!second.contains("invoice-2026.pdf"), "baseline only");
    assert!(
        texts[1].contains("invoice-2026.pdf") && texts[1].contains("Downloads"),
        "{}",
        texts[1]
    );
    assert!(!texts[1].contains(&"x".repeat(1500)), "the excerpt of the preferences is bounded");
    assert!(!texts[2].contains("invoice-2026.pdf"), "reported once");
}

// ----- watcher checks -----

#[tokio::test]
async fn quiet_checks_are_hidden_read_only_and_pruned() {
    let server = MockServer::start(vec![
        text_reply("Nothing urgent."),
        text_reply("Nothing urgent."),
        text_reply("Nothing urgent."),
        tool_reply(vec![json!({"type": "tool_use", "id": "n", "name": "notify", "input": {"title": "An urgent mail arrived"}})]),
        text_reply("Told the user."),
    ])
    .await;
    let f = fixture(&server);
    let (status, watcher) = api(
        &f.app,
        "POST",
        "/api/watchers",
        Some(json!({"name": "Inbox", "kind": "check", "prompt": "Check my inbox for anything urgent", "every_minutes": 30, "keep_runs": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{watcher}");
    let id = watcher["id"].as_str().expect("id").to_owned();
    let created = DateTime::parse_from_rfc3339(watcher["next_run"].as_str().expect("next"))
        .expect("t")
        .with_timezone(&Utc)
        - chrono::Duration::minutes(30);
    let mut notices = f.tasks().activity().subscribe();
    for round in 1..=3 {
        f.tasks().scheduler_tick(
            created + chrono::Duration::minutes(30 * round) + chrono::Duration::seconds(5),
            &seoul(),
        );
        let runs = f.tasks().watcher_runs(&id);
        assert_eq!(runs.len(), (round as usize).min(3));
        finished(&f.app, &runs[0].id).await;
    }
    // Quiet: not in the conversation list, no toasts, visible under the watcher.
    let (_, list) = api(&f.app, "GET", "/api/tasks", None).await;
    assert!(list.as_array().expect("list").is_empty());
    assert!(notices.try_recv().is_err(), "a quiet check does not notify");
    let (_, runs) = api(&f.app, "GET", &format!("/api/watchers/{id}/runs"), None).await;
    assert_eq!(runs.as_array().expect("runs").len(), 3);
    assert_eq!(runs[0]["origin"], "watcher");
    // Read-only tools: no shell, no screen.
    let first = &server.requests()[0].body;
    let names: Vec<&str> = first["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names.contains(&"shell") && !names.contains(&"schedule_create"), "{names:?}");
    assert!(names.contains(&"notify"));
    assert_eq!(first["model"], "claude-haiku-5-5");
    assert!(first["system"][0]["text"].as_str().expect("system").contains("Quiet check"));

    // The next pass prunes to the two most recent quiet runs, then a run that notifies is kept and shown.
    f.tasks().scheduler_tick(
        created + chrono::Duration::minutes(30 * 4) + chrono::Duration::seconds(5),
        &seoul(),
    );
    let loud = f.tasks().watcher_runs(&id).remove(0);
    finished(&f.app, &loud.id).await;
    let (_, list) = api(&f.app, "GET", "/api/tasks", None).await;
    assert_eq!(list.as_array().expect("list").len(), 1, "the noteworthy run appears");
    assert_eq!(list[0]["quiet"], false);
    f.tasks().scheduler_tick(
        created + chrono::Duration::minutes(30 * 4) + chrono::Duration::seconds(20),
        &seoul(),
    );
    let remaining = f.tasks().watcher_runs(&id);
    assert_eq!(remaining.iter().filter(|r| r.quiet).count(), 2, "pruned to keep_runs");
    assert!(remaining.iter().any(|r| !r.quiet), "the noteworthy run is not pruned");
    let (_, views) = api(&f.app, "GET", "/api/watchers", None).await;
    assert_eq!(views[0]["quiet_runs"], 2);
    assert_eq!(views[0]["loud_runs"], 1);
}

#[tokio::test]
async fn watchers_are_validated_and_listed() {
    let server = MockServer::start(vec![]).await;
    let f = fixture(&server);
    let (status, error) = api(
        &f.app,
        "POST",
        "/api/watchers",
        Some(json!({"name": "x", "kind": "check", "prompt": "p", "every_minutes": 5})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().expect("m").contains("15분"));
    let (status, error) = api(
        &f.app,
        "POST",
        "/api/watchers",
        Some(json!({"name": "x", "kind": "folder", "path": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().expect("m").contains("폴더"));
    let dir = f.temp.path().display().to_string();
    let (status, made) = api(
        &f.app,
        "POST",
        "/api/watchers",
        Some(json!({"name": "Docs", "kind": "folder", "path": dir, "glob": "*.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(made["kind"], "folder");
    let id = made["id"].as_str().expect("id");
    let (_, edited) = api(
        &f.app,
        "PATCH",
        &format!("/api/watchers/{id}"),
        Some(json!({"glob": "*.docx", "enabled": false})),
    )
    .await;
    assert_eq!(
        (edited["glob"].clone(), edited["enabled"].clone()),
        (json!("*.docx"), json!(false))
    );
    assert_eq!(edited["path"], json!(dir));
    let (status, _) = api(&f.app, "DELETE", &format!("/api/watchers/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

// ----- briefing, config, old data -----

#[tokio::test]
async fn the_morning_briefing_is_offered_once_and_off_until_accepted() {
    let server = MockServer::start(vec![text_reply("Good morning. Two items are open.")]).await;
    let f = fixture(&server);
    let (_, status) = api(&f.app, "GET", "/api/proactive", None).await;
    assert_eq!(status["briefing_offer"], "");
    assert!(status["briefing_schedule"].is_null());
    assert!(f.tasks().schedules().list().is_empty(), "nothing is turned on by itself");
    f.tasks()
        .backlog()
        .add(NewItem::user("Renew the passport", ""), &Origin::user(), Utc::now())
        .expect("added");
    let (code, schedule) =
        api(&f.app, "POST", "/api/proactive/briefing", Some(json!({"accept": true}))).await;
    assert_eq!(code, StatusCode::CREATED);
    assert_eq!(schedule["name"], "하루 시작 브리핑");
    assert_eq!(schedule["briefing"], true);
    assert_eq!(schedule["options"]["model"], "claude-haiku-5-5");
    let (_, status) = api(&f.app, "GET", "/api/proactive", None).await;
    assert_eq!(status["briefing_offer"], "accepted");
    assert_eq!(status["briefing_schedule"], schedule["id"]);
    // When it fires, the digest is appended to its prompt.
    let created = DateTime::parse_from_rfc3339(schedule["created_at"].as_str().expect("c"))
        .expect("t")
        .with_timezone(&Utc);
    f.tasks().scheduler_tick(created + chrono::Duration::days(2), &seoul());
    let task = f.tasks().list().remove(0);
    finished(&f.app, &task.id).await;
    let prompt = server.requests()[0].conversation()[0]["content"][0]["text"]
        .as_str()
        .expect("prompt")
        .to_owned();
    assert!(
        prompt.contains("morning briefing")
            && prompt.contains("Renew the passport")
            && prompt.contains("<data>")
    );

    let other = MockServer::start(vec![]).await;
    let g = fixture(&other);
    let (code, _) =
        api(&g.app, "POST", "/api/proactive/briefing", Some(json!({"accept": false}))).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let (_, status) = api(&g.app, "GET", "/api/proactive", None).await;
    assert_eq!(status["briefing_offer"], "declined");
    assert!(g.tasks().schedules().list().is_empty());
}

#[tokio::test]
async fn the_settings_screen_edits_the_proactive_section() {
    let server = MockServer::start(vec![]).await;
    let temp = tempfile::tempdir().expect("temp");
    let config_file = temp.path().join("config.toml");
    let tasks = manager(temp.path(), factory(&server), 5, testing::toolbox())
        .with_config(kairos_core::Config::default(), config_file.clone());
    let app = router(AppState::new(tasks, TOKEN.to_owned()));
    let (_, view) = api(&app, "GET", "/api/config", None).await;
    let keys: Vec<&str> = view["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .filter_map(|f| f["key"].as_str())
        .collect();
    for key in [
        "proactive.mode",
        "proactive.interval_minutes",
        "proactive.daily_usd",
        "proactive.max_per_day",
        "notifications.proactive",
    ] {
        assert!(keys.contains(&key), "{key}");
    }
    let (status, _) = api(
        &app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"proactive.mode": "act", "proactive.interval_minutes": 30}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, state) = api(&app, "GET", "/api/proactive", None).await;
    assert_eq!(
        (state["mode"].clone(), state["interval_minutes"].clone()),
        (json!("act"), json!(30))
    );
    let (status, error) =
        api(&app, "PUT", "/api/config", Some(json!({"values": {"proactive.interval_minutes": 5}})))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("proactive.interval_minutes"));
    assert!(fs::read_to_string(&config_file).expect("file").contains("mode = \"act\""));
}

#[tokio::test]
async fn old_conversations_load_as_the_users_own() {
    let server = MockServer::start(vec![]).await;
    let temp = tempfile::tempdir().expect("temp");
    let dir = temp.path().join("data/workspaces/20260101-000000-0001");
    fs::create_dir_all(&dir).expect("dir");
    let old = json!({"task": {
        "id": "20260101-000000-0001", "prompt": "old", "workdir": temp.path().display().to_string(),
        "status": "completed", "created_at": "2026-01-01T00:00:00+09:00", "turns": 1, "cost_usd": 0.1,
        "ask_every_command": false}, "events": []});
    fs::write(dir.join("task.json"), old.to_string()).expect("write");
    let tasks = manager(temp.path(), factory(&server), 5, testing::toolbox());
    let app = router(AppState::new(tasks, TOKEN.to_owned()));
    let (_, list) = api(&app, "GET", "/api/tasks", None).await;
    assert_eq!(list[0]["origin"], "user");
    assert_eq!(list[0]["quiet"], false);
    assert!(list[0]["origin_ref"].is_null());
}

#[tokio::test]
async fn items_added_by_claude_and_the_user_leave_a_history() {
    let server = MockServer::start(vec![]).await;
    let f = fixture(&server);
    let backlog = f.tasks().backlog();
    let item = backlog.add(NewItem::user("A", ""), &Origin::user(), Utc::now()).expect("added");
    backlog
        .update(
            &item.id,
            ItemPatch { status: Some(ItemStatus::Done), ..Default::default() },
            &Origin::user(),
            Utc::now(),
        )
        .expect("updated");
    let (_, history) = api(&f.app, "GET", "/api/proactive/history/backlog", None).await;
    assert_eq!(history.as_array().expect("h").len(), 2);
    let (status, _) = api(&f.app, "GET", "/api/proactive/history/other", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_repeated_idea_does_not_use_up_the_place_of_a_new_one() {
    let server = MockServer::start(vec![decision(json!({
        "suggestions": [{"title": "Clean up the Downloads folder"}, {"title": "Back up the photos"}]
    }))])
    .await;
    let f = fixture(&server);
    f.tasks()
        .set_proactive(ProactiveConfig { max_per_day: 1, ..config(ProactiveMode::Suggest) }, "");
    f.tasks()
        .backlog()
        .add(
            NewItem::suggestion(Source::Heartbeat, "Clean up the Downloads folder", ""),
            &Origin::heartbeat(),
            Utc::now(),
        )
        .expect("added");
    let record = f.tasks().heartbeat_tick(at("2026-11-24T03:00:00Z"), &seoul(), true).await;
    assert_eq!(record.suggestions, 1);
    let titles: Vec<String> = f.tasks().backlog().list().into_iter().map(|i| i.title).collect();
    assert_eq!(titles, ["Clean up the Downloads folder", "Back up the photos"]);
}
