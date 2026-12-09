//! What the owner keeps control of in the thread itself: how Kairos addresses him (a setting
//! with its history, changed by him or by Kairos at his request), the conversation's model
//! (picked from the composer, with how much of the conversation the model reads), and erasing
//! conversation history (by him on the screens, or by the desk after his yes on a card), with
//! a day to bring an erase back.

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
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
    config::{Config, MemoryApproval, ShellApproval},
    prompt,
    session::Session,
    testing,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream, message_stream_with},
};
use kairos_server::{AppState, TaskManager, router};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// Replies per lane: the desk and the job each take their own script.
#[derive(Default)]
struct Lanes {
    desk: Mutex<VecDeque<MockReply>>,
    job: Mutex<VecDeque<MockReply>>,
}

fn lane_of(body: &Value) -> &'static str {
    let first = body["messages"][0]["content"][0]["text"].as_str().unwrap_or("").to_owned();
    if first.contains("Lane: desk") { "desk" } else { "job" }
}

fn done(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

fn calls(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn report(status: &str, did: &str) -> MockReply {
    calls(vec![tool(
        "toolu_report",
        "report",
        json!({"status": status, "did": did, "evidence": ["확인했어요."], "not_verified": [], "pending": [], "files": []}),
    )])
}

struct Fixture {
    temp: tempfile::TempDir,
    server: MockServer,
    lanes: Arc<Lanes>,
    app: Router,
    _state: AppState,
    loops: Vec<JoinHandle<()>>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_config(Config::default()).await
    }

    async fn with_config(config: Config) -> Self {
        let lanes = Arc::new(Lanes::default());
        let script = lanes.clone();
        let server = MockServer::start_with(move |body, _| {
            let queue = if lane_of(body) == "desk" { &script.desk } else { &script.job };
            queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(|| done("네."))
        })
        .await;
        let temp = tempfile::tempdir().expect("temp dir");
        let (app, state, loops) = start(temp.path(), &server, config);
        Self { temp, server, lanes, app, _state: state, loops }
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.lanes.desk.lock().expect("lock").extend(replies);
    }

    fn job(&self, replies: Vec<MockReply>) {
        self.lanes.job.lock().expect("lock").extend(replies);
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn config_text(&self) -> String {
        fs::read_to_string(self.temp.path().join("cfg").join("config.toml")).unwrap_or_default()
    }

    fn requests(&self, lane: &str) -> Vec<Value> {
        self.server.requests().into_iter().map(|r| r.body).filter(|b| lane_of(b) == lane).collect()
    }

    async fn post(&self, text: &str) -> u64 {
        let (status, body) =
            api(&self.app, "POST", "/api/thread/messages", Some(json!({"text": text}))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        body["seq"].as_u64().expect("seq")
    }

    /// Posts and waits for the desk to say `reply` and go idle.
    async fn talk(&self, text: &str, reply: &str) {
        self.post(text).await;
        self.until("the reply", |e| has_text(e, "desk", reply)).await;
        self.idle().await;
    }

    async fn idle(&self) {
        self.until_state("the desk idle", |s| s["desk"]["busy"] == false).await;
    }

    async fn state(&self) -> Value {
        api(&self.app, "GET", "/api/thread/state", None).await.1
    }

    /// The thread state as a second server over the same data sees it, as after a restart.
    async fn state_after_restart(&self) -> Value {
        let (app, _state, loops) = start(self.temp.path(), &self.server, Config::default());
        let (_, state) = api(&app, "GET", "/api/thread/state", None).await;
        for task in loops {
            task.abort();
        }
        state
    }

    async fn entries(&self) -> Vec<Value> {
        let (_, window) = api(&self.app, "GET", "/api/thread?limit=1000", None).await;
        window["entries"].as_array().cloned().unwrap_or_default()
    }

    async fn until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        for _ in 0..600 {
            let entries = self.entries().await;
            if done(&entries) {
                return entries;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the thread never showed {what}: {:#?}", self.entries().await);
    }

    async fn until_state(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..600 {
            let (_, state) = api(&self.app, "GET", "/api/thread/state", None).await;
            if done(&state) {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the state never showed {what}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.loops {
            task.abort();
        }
    }
}

fn start(
    root: &Path,
    server: &MockServer,
    config: Config,
) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let manager = TaskManager::new(
        Settings::from_config(&config),
        testing::toolbox(),
        dirs,
        workdir,
        Arc::new(move || {
            let options = ClientOptions {
                base_url: base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            };
            Client::new("test-key", options).map_err(|e| e.to_string())
        }),
    )
    .with_config(config, root.join("cfg").join("config.toml"));
    let state = AppState::new(manager, TOKEN.to_owned());
    let loops = state.tasks_arc().spawn_loops();
    (router(state.clone()), state, loops)
}

async fn api(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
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

fn of(entries: &[Value], from: &str, kind: &str) -> Vec<Value> {
    entries.iter().filter(|e| e["from"] == from && e["event"]["type"] == kind).cloned().collect()
}

fn texts(entries: &[Value], from: &str) -> Vec<String> {
    of(entries, from, "text")
        .iter()
        .filter_map(|e| e["event"]["text"].as_str().map(str::to_owned))
        .collect()
}

fn has_text(entries: &[Value], from: &str, text: &str) -> bool {
    texts(entries, from).iter().any(|t| t == text)
}

fn said_by_owner(entries: &[Value]) -> Vec<String> {
    of(entries, "owner", "user_message")
        .iter()
        .filter_map(|e| e["event"]["text"].as_str().map(str::to_owned))
        .collect()
}

fn seq_of(entries: &[Value], from: &str, kind: &str, text: &str) -> u64 {
    of(entries, from, kind)
        .iter()
        .find(|e| e["event"]["text"] == text)
        .and_then(|e| e["seq"].as_u64())
        .expect("the entry")
}

// ---- how Kairos addresses him ----

#[tokio::test]
async fn he_is_addressed_as_daepyonim_until_he_changes_it_and_every_change_is_kept() {
    let fixture = Fixture::new().await;
    let (status, view) = api(&fixture.app, "GET", "/api/address", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["address"], "대표님");
    assert_eq!(view["default"], "대표님");
    assert_eq!(view["history"], json!([]));
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["address"], "대표님");

    let (status, view) =
        api(&fixture.app, "PUT", "/api/address", Some(json!({"address": "  호영님 "}))).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["address"], "호영님");
    assert_eq!(view["history"][0]["before"], "대표님");
    assert_eq!(view["history"][0]["after"], "호영님");
    assert_eq!(view["history"][0]["by"], "owner");
    let config = fixture.config_text();
    assert!(config.contains("[owner]") && config.contains("address = \"호영님\""), "{config}");
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["address"], "호영님");
    let entries = fixture.entries().await;
    let line = &of(&entries, "owner", "addressed")[0]["event"];
    assert_eq!((line["before"].as_str(), line["after"].as_str()), (Some("대표님"), Some("호영님")));

    for (bad, says) in [
        ("   ", "입력"),
        ("가나다라마바사아자차카타파하가나다라마바사", "20자"),
        ("호영\n님", "한 줄"),
    ] {
        let (status, body) =
            api(&fixture.app, "PUT", "/api/address", Some(json!({"address": bad}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        assert!(body["fields"]["address"].as_str().is_some_and(|m| m.contains(says)), "{body}");
    }

    // The next session opens with it.
    fixture.desk(vec![done("안녕하세요, 호영님.")]);
    fixture.talk("안녕", "안녕하세요, 호영님.").await;
    let opener = fixture.requests("desk")[0]["messages"][0]["content"][0]["text"]
        .as_str()
        .expect("opener")
        .to_owned();
    assert!(opener.contains("Address him as \"호영님\""), "{opener}");
    // The system prompt never changes with it, so its cache holds.
    assert_eq!(fixture.requests("desk")[0]["system"][0]["text"], prompt::system_prompt().as_str());
}

#[tokio::test]
async fn kairos_changes_the_form_of_address_when_he_asks_and_he_can_take_it_back() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool("toolu_addr", "set_address", json!({"name": "호영님"}))]),
        done("앞으로 호영님이라고 부를게요."),
    ]);
    fixture.talk("앞으로 호영님이라고 불러줘", "앞으로 호영님이라고 부를게요.").await;
    assert!(fixture.config_text().contains("address = \"호영님\""));
    let requests = fixture.requests("desk");
    assert!(
        requests[1]["messages"].to_string().contains("From now on you address the owner as"),
        "the tool result says so"
    );
    let entries = fixture.entries().await;
    assert_eq!(of(&entries, "desk", "addressed")[0]["event"]["after"], "호영님");
    let (_, view) = api(&fixture.app, "GET", "/api/address", None).await;
    assert_eq!(view["history"][0]["by"], "kairos");

    // His undo is a change of his own, kept in the history too.
    let (status, view) =
        api(&fixture.app, "PUT", "/api/address", Some(json!({"address": "대표님"}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["address"], "대표님");
    let by: Vec<&str> = view["history"]
        .as_array()
        .expect("history")
        .iter()
        .filter_map(|c| c["by"].as_str())
        .collect();
    assert_eq!(by, ["owner", "kairos"]);
    let history = fs::read_to_string(fixture.data().join("address-history.jsonl")).expect("file");
    assert_eq!(history.lines().count(), 2);
}

#[tokio::test]
async fn with_every_change_asked_a_new_form_of_address_waits_for_his_yes() {
    let mut config = Config::default();
    config.policy.memory = MemoryApproval::Ask;
    let fixture = Fixture::with_config(config).await;
    let call = || calls(vec![tool("toolu_addr", "set_address", json!({"name": "김 대표님"}))]);
    fixture.desk(vec![call(), done("확인해 주시면 바꿀게요.")]);
    fixture.talk("김 대표님이라고 불러줘", "확인해 주시면 바꿀게요.").await;
    let state = fixture.until_state("the card", |s| !s["pending"][0].is_null()).await;
    let card = &state["pending"][0];
    assert_eq!(card["tool"], "set_address");
    assert!(!fixture.config_text().contains("김 대표님"), "nothing changed before his yes");
    let entries = fixture.entries().await;
    assert_eq!(of(&entries, "desk", "approval_requested")[0]["event"]["noun"], "부르는 말 바꾸기");

    // His yes: the desk makes the same call again and it goes through.
    fixture.desk(vec![call(), done("바꿨어요.")]);
    let id = card["id"].as_u64().expect("id");
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{id}/approve"),
        Some(json!({"approved": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    fixture.until("the change", |e| has_text(e, "desk", "바꿨어요.")).await;
    assert!(fixture.config_text().contains("address = \"김 대표님\""));
}

// ---- erasing conversation history ----

// ---- the conversation's model and its context ----

fn model_lines(entries: &[Value]) -> Vec<Value> {
    of(entries, "owner", "model_changed").iter().map(|e| e["event"].clone()).collect()
}

#[tokio::test]
async fn his_pick_of_model_runs_the_next_answer_and_job_until_he_goes_back_to_the_settings() {
    let fixture = Fixture::new().await;
    let state = fixture.state().await;
    assert_eq!(
        state["desk"]["model"],
        json!({"id": "claude-opus-5-5", "name": "Claude Opus 5.5", "default_id": "claude-opus-5-5",
               "default_name": "Claude Opus 5.5", "chosen": false})
    );
    let (status, menu) = api(&fixture.app, "GET", "/api/thread/model", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(menu["current"]["id"], "claude-opus-5-5");
    assert_eq!(menu["busy"], false);
    let options = menu["options"].as_array().expect("options");
    let sonnet = options.iter().find(|o| o["id"] == "claude-sonnet-5-5").expect("sonnet offered");
    assert_eq!(
        (sonnet["name"].as_str(), sonnet["cost_ratio"].as_f64()),
        (Some("Claude Sonnet 5.5"), Some(0.5))
    );
    assert!(options.iter().any(|o| o["recommended"] == true));

    // Only a model the app offers can be picked; a refusal changes nothing.
    for bad in ["gpt-9", "claude-haiku-4-5"] {
        let (status, body) =
            api(&fixture.app, "PUT", "/api/thread/model", Some(json!({"model": bad}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(body["error"], "목록에 있는 모델 선택 필요.");
    }
    assert_eq!(fixture.state().await["desk"]["model"]["id"], "claude-opus-5-5");

    let (status, picked) = api(
        &fixture.app,
        "PUT",
        "/api/thread/model",
        Some(json!({"model": " claude-sonnet-5-5 "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{picked}");
    assert_eq!(picked["current"]["id"], "claude-sonnet-5-5");
    assert_eq!(picked["current"]["name"], "Claude Sonnet 5.5");
    assert_eq!(picked["current"]["chosen"], true);
    assert_eq!(picked["current"]["default_id"], "claude-opus-5-5");
    assert_eq!(fixture.state().await["desk"]["model"]["id"], "claude-sonnet-5-5");
    assert_eq!(
        model_lines(&fixture.entries().await),
        [
            json!({"type": "model_changed", "before": "claude-opus-5-5", "after": "claude-sonnet-5-5",
                "name": "Claude Sonnet 5.5", "chosen": true})
        ]
    );
    // The settings are not touched.
    assert!(!fixture.config_text().contains("sonnet"), "{}", fixture.config_text());

    // The desk's next answer and the job it starts run on it, at their own efforts.
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "다운로드 정리", "done_when": "정리됐다"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![report("done", "정리했어요."), done("정리했어요.")]);
    fixture.post("다운로드 정리해줘").await;
    fixture.until("the report", |e| !of(e, "job", "finished").is_empty()).await;
    fixture.idle().await;
    let desk = fixture.requests("desk");
    assert!(desk.iter().all(|r| r["model"] == "claude-sonnet-5-5"), "{desk:?}");
    assert_eq!(desk[0]["output_config"]["effort"], "low");
    let job = fixture.requests("job");
    assert!(!job.is_empty() && job.iter().all(|r| r["model"] == "claude-sonnet-5-5"));

    // Kept on disk across a restart.
    let restarted = fixture.state_after_restart().await;
    assert_eq!(restarted["desk"]["model"]["id"], "claude-sonnet-5-5");
    assert_eq!(restarted["desk"]["model"]["chosen"], true);

    // Back to the settings' model.
    let (status, back) =
        api(&fixture.app, "PUT", "/api/thread/model", Some(json!({"model": null}))).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["current"]["id"], "claude-opus-5-5");
    assert_eq!(back["current"]["chosen"], false);
    fixture.desk(vec![done("다시 기본 모델이에요.")]);
    fixture.talk("안녕", "다시 기본 모델이에요.").await;
    assert_eq!(fixture.requests("desk").last().expect("request")["model"], "claude-opus-5-5");
    let lines = model_lines(&fixture.entries().await);
    assert_eq!(lines.len(), 2);
    assert_eq!(
        (lines[1]["after"].as_str(), lines[1]["chosen"].as_bool()),
        (Some("claude-opus-5-5"), Some(false))
    );

    // Picking the settings' model is going back too, and no change draws no line.
    let (_, same) =
        api(&fixture.app, "PUT", "/api/thread/model", Some(json!({"model": "claude-opus-5-5"})))
            .await;
    assert_eq!(same["current"]["chosen"], false);
    assert_eq!(model_lines(&fixture.entries().await).len(), 2);
    assert!(!fixture.data().join("thread").join("model.json").exists());
}

#[tokio::test]
async fn a_new_model_saved_in_the_settings_replaces_his_pick_and_other_settings_do_not() {
    let fixture = Fixture::new().await;
    let pick = |model: &str| json!({"model": model});
    api(&fixture.app, "PUT", "/api/thread/model", Some(pick("claude-sonnet-5-5"))).await;
    let (status, _) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"budget.daily_usd": 30.0}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fixture.state().await["desk"]["model"]["id"], "claude-sonnet-5-5");

    let (status, _) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"llm.model": "claude-fable-5-2"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let model = &fixture.state().await["desk"]["model"];
    assert_eq!(
        (model["id"].as_str(), model["chosen"].as_bool()),
        (Some("claude-fable-5-2"), Some(false))
    );
    assert_eq!(model["default_name"], "Claude Fable 5.2");
    assert!(!fixture.data().join("thread").join("model.json").exists());
}

#[tokio::test]
async fn a_damaged_model_file_follows_the_settings() {
    let fixture = Fixture::new().await;
    fs::create_dir_all(fixture.data().join("thread")).expect("dir");
    fs::write(fixture.data().join("thread").join("model.json"), "{\"model\": 7").expect("write");
    let state = fixture.state_after_restart().await;
    assert_eq!(state["desk"]["model"]["id"], "claude-opus-5-5");
    assert_eq!(state["desk"]["model"]["chosen"], false);
}

#[tokio::test]
async fn the_context_line_counts_the_last_request_and_starts_over_after_an_erase() {
    let fixture = Fixture::new().await;
    assert_eq!(
        fixture.state().await["desk"]["context"],
        json!({"used": 0, "limit": 150_000, "window": 1_000_000, "cold_limit": 60_000, "idle_minutes": 60})
    );
    fixture.desk(vec![MockReply::Stream(message_stream_with(
        vec![json!({"type": "text", "text": "네, 들었어요."})],
        json!({"stop_reason": "end_turn"}),
        json!({"input_tokens": 1200, "cache_read_input_tokens": 40_000,
               "cache_creation_input_tokens": 800, "output_tokens": 30}),
    ))]);
    fixture.talk("긴 이야기를 해 볼게", "네, 들었어요.").await;
    // Cache reads and writes are part of what the model reads.
    assert_eq!(fixture.state().await["desk"]["context"]["used"], 42_000);
    // Read back from the session after a restart.
    assert_eq!(fixture.state_after_restart().await["desk"]["context"]["used"], 42_000);
    // Another model: the same session against that model's bound.
    api(&fixture.app, "PUT", "/api/thread/model", Some(json!({"model": "claude-sonnet-5-5"})))
        .await;
    let context = &fixture.state().await["desk"]["context"];
    assert_eq!(
        (context["used"].as_u64(), context["limit"].as_u64()),
        (Some(42_000), Some(150_000))
    );

    // An erase takes the sessions: the next answer starts a fresh one.
    let (status, _) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"all": true}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fixture.state().await["desk"]["context"]["used"], 0);
    assert_eq!(fixture.state_after_restart().await["desk"]["context"]["used"], 0);
    fixture.desk(vec![done("새로 시작해요.")]);
    fixture.talk("안녕", "새로 시작해요.").await;
    assert_eq!(fixture.state().await["desk"]["context"]["used"], 100);
}

#[tokio::test]
async fn the_context_line_shows_the_bound_he_chose_for_the_conversations_model() {
    let mut config = Config::default();
    config.llm.conversation_context = kairos_core::config::ConversationContext::Wide;
    let fixture = Fixture::with_config(config).await;
    let limits = |context: &Value| {
        (context["limit"].as_u64(), context["window"].as_u64(), context["cold_limit"].as_u64())
    };
    let context = &fixture.state().await["desk"]["context"];
    assert_eq!(limits(context), (Some(400_000), Some(1_000_000), Some(60_000)));

    // Saved in the settings: the line follows at once.
    let (status, view) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"llm.conversation_context": "max"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(fixture.config_text().contains("conversation_context = \"max\""));
    let field = view["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|f| f["key"] == "llm.conversation_context")
        .expect("the setting is listed");
    assert_eq!(field["options"], json!(["standard", "wide", "max"]));
    assert_eq!(field["default"], "standard");
    let context = &fixture.state().await["desk"]["context"];
    assert_eq!(limits(context), (Some(850_000), Some(1_000_000), Some(60_000)));
    let (status, body) = api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"llm.conversation_context": "huge"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Back to the default, with Haiku 5.5 picked in the conversation: below its price step.
    api(
        &fixture.app,
        "PUT",
        "/api/config",
        Some(json!({"values": {"llm.conversation_context": null}})),
    )
    .await;
    api(&fixture.app, "PUT", "/api/thread/model", Some(json!({"model": "claude-haiku-5-5"}))).await;
    let context = &fixture.state().await["desk"]["context"];
    assert_eq!(limits(context), (Some(90_000), Some(1_000_000), Some(60_000)));
}

#[tokio::test]
async fn a_message_or_a_desk_turn_is_erased_and_brought_back() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![done("첫 답이에요."), done("둘째 답이에요.")]);
    fixture.talk("첫 말", "첫 답이에요.").await;
    fixture.talk("둘째 말", "둘째 답이에요.").await;
    assert!(fixture.data().join("sessions").join("1.jsonl").exists());
    let entries = fixture.entries().await;
    let answer = seq_of(&entries, "desk", "text", "첫 답이에요.");
    let first = seq_of(&entries, "owner", "user_message", "첫 말");

    // Any entry of a desk turn takes the whole turn with it.
    let (status, erased) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"messages": [answer]}))).await;
    assert_eq!(status, StatusCode::OK, "{erased}");
    assert_eq!(erased["by"], "owner");
    assert_eq!(erased["messages"], 1);
    assert_eq!(erased["summary"], "메시지 ‘첫 답이에요.’", "he reads which message went");
    let entries = fixture.entries().await;
    assert!(!has_text(&entries, "desk", "첫 답이에요."));
    assert_eq!(of(&entries, "desk", "finished").len(), 1, "its end went with it");
    assert_eq!(said_by_owner(&entries), ["첫 말", "둘째 말"]);
    // The desk's own copy of the conversation is gone: the next wake opens a fresh session.
    assert!(!fixture.data().join("sessions").join("1.jsonl").exists());

    let (status, second) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"messages": [first]}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(said_by_owner(&fixture.entries().await), ["둘째 말"]);
    let (status, _) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"messages": [first]}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "already gone");

    let (_, list) = api(&fixture.app, "GET", "/api/history/erased", None).await;
    let ids: Vec<&str> =
        list.as_array().expect("list").iter().filter_map(|e| e["id"].as_str()).collect();
    assert_eq!(ids, [second["id"].as_str().expect("id"), erased["id"].as_str().expect("id")]);
    assert!(
        list[0]["until"].as_str().is_some_and(|until| until > list[0]["at"].as_str().unwrap_or(""))
    );

    for id in [&erased["id"], &second["id"]] {
        let path = format!("/api/history/erased/{}/restore", id.as_str().expect("id"));
        let (status, _) = api(&fixture.app, "POST", &path, None).await;
        assert_eq!(status, StatusCode::OK);
    }
    let entries = fixture.entries().await;
    assert_eq!(said_by_owner(&entries), ["첫 말", "둘째 말"]);
    assert!(has_text(&entries, "desk", "첫 답이에요."));
    let seqs: Vec<u64> = entries.iter().filter_map(|e| e["seq"].as_u64()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "back in their places: {seqs:?}");
    let path = format!("/api/history/erased/{}/restore", erased["id"].as_str().expect("id"));
    let (status, _) = api(&fixture.app, "POST", &path, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "brought back once");
    let (_, list) = api(&fixture.app, "GET", "/api/history/erased", None).await;
    assert_eq!(list, json!([]));

    // The files say the same after a restart.
    let reloaded = kairos_server::TaskManager::new(
        Settings::from_config(&Config::default()),
        testing::toolbox(),
        DataDirs::new(fixture.data()),
        fixture.temp.path().join("work"),
        Arc::new(|| Err::<Client, String>("offline".to_owned())),
    );
    let said: Vec<u64> = reloaded.thread().all().iter().map(|e| e.seq).collect();
    assert_eq!(said, seqs);
}

#[tokio::test]
async fn erasing_the_turn_that_handed_over_a_job_leaves_the_job() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "다운로드 정리", "done_when": "정리됐다"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![report("done", "정리했어요."), done("정리했어요.")]);
    fixture.post("다운로드 정리해줘").await;
    fixture.until("the report", |e| !of(e, "job", "finished").is_empty()).await;
    fixture.idle().await;
    let entries = fixture.entries().await;
    let job_lines = |entries: &[Value]| entries.iter().filter(|e| e["job"].is_string()).count();
    let lines = job_lines(&entries);
    assert!(lines >= 2, "the job's card and its report");

    let answer = seq_of(&entries, "desk", "text", "맡았어요.");
    let (status, erased) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"messages": [answer]}))).await;
    assert_eq!(status, StatusCode::OK, "{erased}");
    assert_eq!(erased["jobs"], 0);
    let entries = fixture.entries().await;
    assert!(!has_text(&entries, "desk", "맡았어요."));
    assert_eq!(job_lines(&entries), lines, "the job keeps its card and report");
    let (_, records) = api(&fixture.app, "GET", "/api/records", None).await;
    assert_eq!(records.as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn erasing_everything_takes_ended_jobs_and_leaves_memory_skills_and_spending() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "다운로드 정리", "done_when": "정리됐다"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![report("done", "정리했어요."), done("정리했어요.")]);
    fixture.post("다운로드 정리해줘").await;
    fixture.until("the report", |e| !of(e, "job", "finished").is_empty()).await;
    fixture.idle().await;
    let (_, records) = api(&fixture.app, "GET", "/api/records", None).await;
    let job = records[0]["id"].as_str().expect("job").to_owned();
    let kept = [
        fixture.data().join("memories").join("profile.md"),
        fixture.data().join("skills").join("weekly").join("SKILL.md"),
        fixture.data().join("usage").join("kept.jsonl"),
    ];
    for file in &kept {
        fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        fs::write(file, "kept").expect("write");
    }

    let (status, erased) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"all": true}))).await;
    assert_eq!(status, StatusCode::OK, "{erased}");
    assert_eq!(erased["all"], true);
    assert_eq!(erased["jobs"], 1);
    assert!(erased["summary"].as_str().is_some_and(|s| s.contains("대화 기록 전부")), "{erased}");
    assert_eq!(fixture.entries().await, Vec::<Value>::new());
    let (_, records) = api(&fixture.app, "GET", "/api/records", None).await;
    assert_eq!(records, json!([]));
    assert!(!fixture.data().join("workspaces").join(&job).exists());
    let (status, _) = api(&fixture.app, "GET", &format!("/api/tasks/{job}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for file in &kept {
        assert_eq!(fs::read_to_string(file).expect("still there"), "kept", "{}", file.display());
    }

    let id = erased["id"].as_str().expect("id");
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/history/erased/{id}/restore"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, records) = api(&fixture.app, "GET", "/api/records", None).await;
    assert_eq!(records[0]["id"], job.as_str());
    let (status, snapshot) = api(&fixture.app, "GET", &format!("/api/tasks/{job}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot["task"]["title"], records[0]["title"]);
    assert_eq!(said_by_owner(&fixture.entries().await), ["다운로드 정리해줘"]);

    // Gone for good on his word.
    let (_, again) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"jobs": [job]}))).await;
    let id = again["id"].as_str().expect("id");
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/history/erased/{id}/purge"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!fixture.data().join("erased").join(id).exists());
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/history/erased/{id}/restore"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn work_still_going_and_its_card_stay_whatever_is_erased() {
    let mut config = Config::default();
    config.policy.shell = ShellApproval::Ask;
    let fixture = Fixture::with_config(config).await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "표시 파일", "done_when": "있다"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![
        calls(vec![tool("toolu_cmd", "shell", json!({"command": "echo hi"}))]),
        report("blocked", "허락을 기다려요."),
        done("허락을 기다려요."),
    ]);
    fixture.post("표시 파일 만들어줘").await;
    let state =
        fixture.until_state("the approval", |s| s["jobs"][0]["status"] == "waiting_approval").await;
    fixture.idle().await;
    let job = state["jobs"][0]["id"].as_str().expect("job").to_owned();
    let card = state["pending"][0]["id"].as_u64().expect("card");

    let (status, body) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"jobs": [job]}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let entries = fixture.entries().await;
    let card_seq = entries
        .iter()
        .find(|e| e["event"]["type"] == "approval_requested" && e["event"]["id"] == card)
        .and_then(|e| e["seq"].as_u64())
        .expect("card entry");
    let (status, _) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"messages": [card_seq]})))
            .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) =
        api(&fixture.app, "POST", "/api/history/erase", Some(json!({"all": true}))).await;
    assert_eq!(status, StatusCode::OK);
    let entries = fixture.entries().await;
    assert!(said_by_owner(&entries).is_empty(), "his words went");
    assert!(
        entries.iter().all(|e| e["job"] == job.as_str()),
        "only the running job's: {entries:#?}"
    );
    assert!(entries.iter().any(|e| e["event"]["type"] == "approval_requested"));
    let (_, state) = api(&fixture.app, "GET", "/api/thread/state", None).await;
    assert_eq!(state["pending"][0]["id"], card, "the card still waits");
}

#[tokio::test]
async fn the_desk_erases_only_after_his_yes_and_starts_afresh() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![done("안녕하세요.")]);
    fixture.talk("안녕", "안녕하세요.").await;
    fixture.desk(vec![
        calls(vec![tool("toolu_erase", "erase_history", json!({"scope": "all"}))]),
        done("카드에서 확인해 주세요."),
    ]);
    fixture.talk("대화 기록 다 지워줘", "카드에서 확인해 주세요.").await;
    let state = fixture.until_state("the card", |s| !s["pending"][0].is_null()).await;
    let card = &state["pending"][0];
    assert_eq!(card["tool"], "erase_history");
    assert!(
        card["input"]["summary"].as_str().is_some_and(|s| s.contains("대화 기록 전부")),
        "{card}"
    );
    let entries = fixture.entries().await;
    assert_eq!(said_by_owner(&entries), ["안녕", "대화 기록 다 지워줘"], "nothing went yet");
    let requested = &of(&entries, "desk", "approval_requested")[0]["event"];
    assert_eq!(requested["effect"], "irreversible");
    assert_eq!(requested["headline"], "대화 기록 삭제 요청");
    assert_eq!(requested["grantable"], false);

    fixture.desk(vec![done("지웠어요.")]);
    let id = card["id"].as_u64().expect("id");
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{id}/approve"),
        Some(json!({"approved": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let entries = fixture.until("the desk's word", |e| has_text(e, "desk", "지웠어요.")).await;
    assert!(said_by_owner(&entries).is_empty(), "{entries:#?}");
    assert!(!has_text(&entries, "desk", "안녕하세요."));
    // The card stays as the record, with what happened.
    let states: Vec<String> = of(&entries, "host", "decision")
        .iter()
        .filter_map(|e| e["event"]["state"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(states, ["executing", "done"]);
    assert_eq!(of(&entries, "desk", "approval_requested").len(), 1);
    let (_, list) = api(&fixture.app, "GET", "/api/history/erased", None).await;
    assert_eq!(list[0]["by"], "kairos");
    // The desk opened a fresh session without what was erased.
    let session = Session::load(&fixture.data().join("sessions").join("1.jsonl")).expect("session");
    let opener = session.messages[0].content[0].as_text().expect("opener").to_owned();
    assert!(opener.contains("None: this is the first session."), "{opener}");
    assert!(!opener.contains("안녕"), "{opener}");
    let woke = fixture.requests("desk").last().cloned().expect("request");
    assert!(woke["messages"].to_string().contains("Erased "), "the desk heard what happened");
}
