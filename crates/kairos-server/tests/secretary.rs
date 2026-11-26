//! The secretary's part against a scripted Messages API: a connected calendar is read at his
//! first presence of a day and its entries are a cause the desk sees as outside content, an
//! empty one is none; the now-block says what of mail and calendar is connected; a long job is
//! asked once for a skill that is kept only on his [저장].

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
    DataDirs, agent::Settings, config::Config, connections::Connections, prompt, secretary,
    testing, toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, TaskManager, router};
use kairos_tools::{
    mcp::{ServerSpec, vault::MemoryVault},
    testing::{Appointment, CalendarFixture, MailFixture, serve_calendar, serve_mail},
};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[derive(Default)]
struct Lanes {
    desk: Mutex<VecDeque<MockReply>>,
    job: Mutex<VecDeque<MockReply>>,
    other: Mutex<VecDeque<MockReply>>,
}

fn lane_of(body: &Value) -> &'static str {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last_user = messages.iter().rev().find(|m| m["role"] == "user");
    let asked = last_user
        .and_then(|m| m["content"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|b| b["text"].as_str().is_some_and(|t| t.starts_with("[Kairos] This job took")));
    let first = messages.first().map(|m| m["content"][0]["text"].as_str().unwrap_or("").to_owned());
    if asked {
        "skill"
    } else if first.unwrap_or_default().contains("Lane: desk") {
        "desk"
    } else {
        "job"
    }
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

/// Today in the fixed test clock (2026-11-25, Asia/Seoul).
fn today_at(time: &str) -> String {
    format!("2026-11-25T{time}:00+09:00")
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
    async fn new(events: Option<Vec<Appointment>>) -> Self {
        Self::with(events, |_| {}).await
    }

    async fn with(events: Option<Vec<Appointment>>, change: impl FnOnce(&mut Toolbox)) -> Self {
        let lanes = Arc::new(Lanes::default());
        let script = lanes.clone();
        let server = MockServer::start_with(move |body, _| {
            let queue = match lane_of(body) {
                "desk" => &script.desk,
                "job" => &script.job,
                _ => &script.other,
            };
            queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(|| done("네."))
        })
        .await;
        let temp = tempfile::tempdir().expect("temp dir");
        let (app, state, loops) = start(temp.path(), &server, events, change).await;
        Self { temp, server, lanes, app, _state: state, loops }
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.lanes.desk.lock().expect("lock").extend(replies);
    }

    fn job(&self, replies: Vec<MockReply>) {
        self.lanes.job.lock().expect("lock").extend(replies);
    }

    fn other(&self, replies: Vec<MockReply>) {
        self.lanes.other.lock().expect("lock").extend(replies);
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn requests(&self, lane: &str) -> Vec<Value> {
        self.server.requests().into_iter().map(|r| r.body).filter(|b| lane_of(b) == lane).collect()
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

    async fn desk_idle(&self) {
        for _ in 0..600 {
            let (_, state) = api(&self.app, "GET", "/api/thread/state", None).await;
            if state["desk"]["busy"] == false && state["desk"]["waiting"] == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the desk never went idle");
    }

    fn yesterday_presence(&self) {
        let dir = self.data().join("thread");
        fs::create_dir_all(&dir).expect("thread dir");
        fs::write(
            dir.join("presence.json"),
            json!({"day": "2026-11-24", "at": "2026-11-24T18:00:00+09:00"}).to_string(),
        )
        .expect("presence");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.loops {
            task.abort();
        }
    }
}

async fn start(
    root: &Path,
    server: &MockServer,
    events: Option<Vec<Appointment>>,
    change: impl FnOnce(&mut Toolbox),
) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let mut toolbox = testing::toolbox();
    if let Some(events) = events {
        let mut config = Config::default();
        config.mcp.windows_registry = false;
        let connections = Connections::new(&config, Arc::new(MemoryVault::new()));
        let (near, far) = tokio::io::duplex(64 * 1024);
        let mail = MailFixture {
            sent_log: root.join("mail.jsonl"),
            page: String::new(),
            inbox: "1. 한빛상사 김 차장: 견적서 회신 (11-24)".to_owned(),
        };
        tokio::spawn(serve_mail(far, mail));
        connections.hub().attach_stream(ServerSpec::stdio("mail", "unused", &[]), near);
        let (near, far) = tokio::io::duplex(64 * 1024);
        let calendar = CalendarFixture { events, created_log: root.join("created.jsonl") };
        tokio::spawn(serve_calendar(far, calendar));
        connections.hub().attach_stream(ServerSpec::stdio("calendar", "unused", &[]), near);
        connections.settle(Duration::from_secs(20)).await;
        toolbox.mcp = Some(connections);
    }
    change(&mut toolbox);
    let settings = Settings::from_config(&Config::default());
    let manager = TaskManager::new(
        settings,
        toolbox,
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
    );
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

/// The text of every user block of a request.
fn user_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .filter_map(|b| b["text"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n")
}

fn system_notes(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "system")
        .filter_map(|m| m["content"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n")
}

fn appointments() -> Vec<Appointment> {
    vec![
        Appointment {
            start: today_at("10:00"),
            end: today_at("11:00"),
            summary: "한빛 미팅".to_owned(),
        },
        Appointment {
            start: "2026-11-26T15:00:00+09:00".to_owned(),
            end: "2026-11-26T16:00:00+09:00".to_owned(),
            summary: "세무 상담".to_owned(),
        },
    ]
}

#[tokio::test]
async fn todays_calendar_is_a_cause_at_the_first_presence_and_reaches_the_desk_as_outside_content()
{
    let fixture = Fixture::new(Some(appointments())).await;
    fixture.yesterday_presence();
    fixture.desk(vec![done("좋은 아침이에요, 대표님. 오늘은 10시에 한빛 미팅이 있어요.")]);
    let (status, _) =
        api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let entries = fixture
        .until("the desk's morning words", |entries| {
            entries.iter().any(|e| e["from"] == "desk" && e["event"]["type"] == "finished")
        })
        .await;
    let returned = entries.iter().find(|e| e["event"]["type"] == "returned").expect("returned");
    assert_eq!(returned["event"]["calendar"], true, "{returned}");
    let desk = fixture.requests("desk");
    let text = user_text(&desk[0]);
    assert!(text.contains(secretary::OUTSIDE_MARK), "{text}");
    assert!(text.contains("한빛 미팅"), "today's appointment is shown");
    assert!(!text.contains("세무 상담"), "tomorrow's is not today's");
    // The now-block names what is connected.
    let notes = system_notes(&desk[0]);
    assert!(
        notes.contains("Mail connected as `mail`; calendar connected as `calendar`"),
        "{notes}"
    );
}

#[tokio::test]
async fn an_empty_calendar_is_no_cause_and_nothing_is_said() {
    let fixture = Fixture::new(Some(Vec::new())).await;
    fixture.yesterday_presence();
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    fixture.desk_idle().await;
    assert!(fixture.entries().await.iter().all(|e| e["event"]["type"] != "returned"));
    assert!(fixture.requests("desk").is_empty(), "no model call");
}

#[tokio::test]
async fn without_mail_and_calendar_the_now_block_says_they_are_not_connected() {
    let fixture = Fixture::new(None).await;
    fixture.desk(vec![done("메일과 일정은 아직 연결되지 않았어요.")]);
    let (status, _) =
        api(&fixture.app, "POST", "/api/thread/messages", Some(json!({"text": "오늘 일정 뭐야?"})))
            .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    fixture
        .until("the desk's answer", |entries| {
            entries.iter().any(|e| e["from"] == "desk" && e["event"]["type"] == "finished")
        })
        .await;
    let notes = system_notes(&fixture.requests("desk")[0]);
    assert!(notes.contains("Mail and calendar: not connected"), "{notes}");
}

#[tokio::test]
async fn a_long_job_is_asked_once_for_a_skill_that_is_kept_only_on_his_save() {
    let fixture = Fixture::with(None, |toolbox| {
        toolbox.skills = Some(PathBuf::from("unused"));
    })
    .await;
    // The desk hands the work to a job, which takes 16 tool turns and reports.
    fixture.desk(vec![
        calls(vec![tool(
            "s1",
            "start_job",
            json!({"goal": "거래처별 보고서", "done_when": "보고서가 있다"}),
        )]),
        done("네, 맡겼어요."),
    ]);
    let mut job: Vec<MockReply> = (0..16)
        .map(|n| {
            calls(vec![tool(
                &format!("p{n}"),
                "update_plan",
                json!({"steps": [{"text": format!("단계 {n}"), "status": "in_progress"}]}),
            )])
        })
        .collect();
    job.push(done("보고서를 만들었어요."));
    fixture.job(job);
    let draft = json!({
        "name": "client-report",
        "description": "거래처별 보고서를 만들 때",
        "content": "1. 엑셀을 연다\n2. 거래처별로 합계를 맞춘다",
    });
    fixture.other(vec![done(&draft.to_string())]);
    let (status, _) = api(
        &fixture.app,
        "POST",
        "/api/thread/messages",
        Some(json!({"text": "이 엑셀 거래처별로 정리해줘"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let entries = fixture
        .until("the skill draft", |entries| {
            entries.iter().any(|e| e["event"]["type"] == "skill_draft")
        })
        .await;
    let card = entries.iter().find(|e| e["event"]["type"] == "skill_draft").expect("draft");
    assert_eq!(card["event"]["name"], "client-report");
    assert_eq!(card["event"]["turns"], 16);
    let asked = fixture.requests("skill");
    assert_eq!(asked.len(), 1, "asked once");
    assert!(user_text(&asked[0]).contains(&prompt::SKILL_REQUEST.replace("{turns}", "16")));
    // Nothing is kept before his word.
    let skill = fixture.data().join("skills").join("client-report").join("SKILL.md");
    assert!(!skill.exists());
    let id = card["event"]["id"].as_u64().expect("id");
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/skill-drafts/{id}"), Some(json!({"save": true})))
            .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let saved = fs::read_to_string(&skill).expect("kept on his save");
    assert!(saved.contains("거래처별로 합계를 맞춘다"));
    let log = fs::read_to_string(fixture.data().join("skills-history").join("log.jsonl"))
        .expect("history");
    assert!(log.contains("\"owner\""), "{log}");
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/skill-drafts/{id}"), Some(json!({"save": true})))
            .await;
    assert_eq!(status, StatusCode::CONFLICT, "answered once");
    let entries = fixture.entries().await;
    assert!(
        entries
            .iter()
            .any(|e| e["event"]["type"] == "skill_draft_resolved" && e["event"]["saved"] == true)
    );
}
