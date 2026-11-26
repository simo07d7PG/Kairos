//! What Kairos keeps about the owner, against a scripted Messages API: a fact he states is kept
//! with its provenance and shown with a way to take it back, the next session opens with it,
//! recall puts what was said before the session into the now-block, his own corrections keep
//! a history, finished work goes into the journal, the daily consolidation proposes lines he
//! confirms, "이런 건 알리지 마" holds back a kind of message, and a fresh data directory goes
//! through the first run to a finished first job.

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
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
    config::{Config, UserFolders},
    memory::{MemoryStore, Mute, NewLine, Place, Provenance, Section, Source},
    prompt, session, testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, TaskManager, router};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// Replies per kind of request: the desk, a job, and a plain request with no tools (the key's
/// check, the consolidation).
#[derive(Default)]
struct Lanes {
    desk: Mutex<VecDeque<MockReply>>,
    job: Mutex<VecDeque<MockReply>>,
    plain: Mutex<VecDeque<MockReply>>,
}

fn lane_of(body: &Value) -> &'static str {
    if body.get("tools").is_none_or(|tools| tools.as_array().is_none_or(Vec::is_empty)) {
        return "plain";
    }
    let first = body["messages"][0]["content"][0]["text"].as_str().unwrap_or("");
    assert!(!body["messages"].to_string().contains(prompt::HANDOFF_REQUEST), "no handoff here");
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

struct Fixture {
    temp: tempfile::TempDir,
    server: MockServer,
    lanes: Arc<Lanes>,
    app: Router,
    state: AppState,
    loops: Vec<JoinHandle<()>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.loops {
            task.abort();
        }
    }
}

impl Fixture {
    async fn new() -> Self {
        let lanes = Arc::new(Lanes::default());
        let script = lanes.clone();
        let server = MockServer::start_with(move |body, _| {
            let queue = match lane_of(body) {
                "desk" => &script.desk,
                "plain" => &script.plain,
                _ => &script.job,
            };
            queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(|| done("네."))
        })
        .await;
        let temp = tempfile::tempdir().expect("temp dir");
        let (app, state, loops) = start(temp.path(), &server);
        Self { temp, server, lanes, app, state, loops }
    }

    /// A new server over the same data, as after a restart.
    fn restart(&mut self) {
        for task in self.loops.drain(..) {
            task.abort();
        }
        let (app, state, loops) = start(self.temp.path(), &self.server);
        self.app = app;
        self.state = state;
        self.loops = loops;
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.lanes.desk.lock().expect("lock").extend(replies);
    }

    fn job(&self, replies: Vec<MockReply>) {
        self.lanes.job.lock().expect("lock").extend(replies);
    }

    fn plain(&self, replies: Vec<MockReply>) {
        self.lanes.plain.lock().expect("lock").extend(replies);
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn home(&self) -> PathBuf {
        self.temp.path().join("home")
    }

    fn store(&self) -> MemoryStore {
        MemoryStore::new(&self.data(), &self.data().join("memories"))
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

    async fn idle(&self) {
        for _ in 0..600 {
            let (_, state) = api(&self.app, "GET", "/api/thread/state", None).await;
            if state["desk"]["busy"] == false && state["desk"]["waiting"] == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the desk never settled");
    }

    /// Closes the desk's newest session, as a rollover would.
    fn close_session(&self) {
        let sessions = self.data().join("sessions");
        let newest = fs::read_dir(&sessions)
            .expect("sessions")
            .flatten()
            .filter_map(|e| {
                e.file_name().to_string_lossy().strip_suffix(".jsonl")?.parse::<u64>().ok()
            })
            .max()
            .expect("a session");
        let line =
            session::Line::Handoff { at: testing::MOMENT.to_owned(), note: "(closed)".to_owned() };
        session::append(&sessions.join(format!("{newest}.jsonl")), &[line]).expect("closed");
    }
}

fn start(root: &Path, server: &MockServer) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let home = root.join("home");
    for folder in ["Desktop", "Documents", "Downloads"] {
        fs::create_dir_all(home.join(folder)).expect("home folder");
    }
    let toolbox = Toolbox { memory: Some(dirs.memories.clone()), ..testing::toolbox() };
    let manager = TaskManager::new(
        Settings::from_config(&Config::default()),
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
    )
    .with_user_folders(UserFolders {
        desktop: Some(home.join("Desktop")),
        documents: Some(home.join("Documents")),
        downloads: Some(home.join("Downloads")),
    });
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

fn has_text(entries: &[Value], from: &str, text: &str) -> bool {
    of(entries, from, "text").iter().any(|e| e["event"]["text"] == text)
}

fn yesterday_presence(fixture: &Fixture) {
    fs::create_dir_all(fixture.data().join("thread")).expect("thread dir");
    fs::write(
        fixture.data().join("thread").join("presence.json"),
        json!({"day": "2026-11-24", "at": "2026-11-24T18:00:00+09:00"}).to_string(),
    )
    .expect("presence");
}

/// The text of the newest clock note of a request.
fn newest_note(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "system")
        .filter_map(|m| m["content"].as_str().map(str::to_owned))
        .next_back()
        .unwrap_or_default()
}

fn keep(text: &str, section: Section, mutes: Option<Mute>) -> NewLine {
    NewLine {
        place: Place::Profile,
        text: text.to_owned(),
        section: Some(section),
        topic: None,
        source: Source::Owner,
        mutes,
        replaces: None,
    }
}

fn by() -> Provenance {
    Provenance { at: testing::MOMENT.to_owned(), by: "desk".to_owned(), seq: None, job: None }
}

#[tokio::test]
async fn a_fact_he_states_is_kept_with_its_entry_shown_with_a_cancel_and_opens_the_next_session() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_r",
            "remember",
            json!({"where": "profile", "section": "reports", "text": "보고는 표 없이 문장으로 받아요.", "source": "owner"}),
        )]),
        done("기억해 둘게요."),
    ]);
    let seq = fixture.post("앞으로 보고는 표 없이 문장으로 해 줘.").await;
    let entries = fixture.until("the word", |e| has_text(e, "desk", "기억해 둘게요.")).await;
    let kept = &of(&entries, "desk", "remembered")[0];
    assert_eq!(kept["event"]["action"], "added");
    assert_eq!(kept["event"]["id"], "P1");
    assert_eq!(kept["event"]["source"], "owner");
    let line = fixture.store().get("P1").expect("kept");
    assert_eq!(
        (line.seq, line.by.as_str(), line.at.as_str()),
        (Some(seq), "desk", testing::MOMENT)
    );
    // 취소 takes it back, and the thread says so.
    let (status, _) = api(&fixture.app, "POST", "/api/memory/lines/P1/cancel", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(fixture.store().profile().is_empty());
    let entries = fixture.entries().await;
    assert_eq!(of(&entries, "owner", "remembered")[0]["event"]["action"], "cancelled");
    // Kept again, the next session opens with it and its provenance.
    fixture
        .store()
        .write(keep("보고는 표 없이 문장으로 받아요.", Section::Reports, None), &by())
        .expect("kept");
    fixture.idle().await;
    fixture.close_session();
    fixture.desk(vec![done("네.")]);
    fixture.post("안녕").await;
    fixture.until("the reply", |e| of(e, "desk", "finished").len() >= 2).await;
    let opener =
        fixture.requests("desk").last().expect("a request")["messages"][0]["content"][0]["text"]
            .as_str()
            .expect("opener")
            .to_owned();
    assert!(
        opener.contains(
            "How he wants reports:\n- 보고는 표 없이 문장으로 받아요. [P2 · he said · 2026-11-25]"
        ),
        "{opener}"
    );
    assert!(opener.contains("# Notes\nNone yet."), "{opener}");
    let tools = fixture.requests("desk")[0]["tools"].to_string();
    assert!(
        tools.contains("\"remember\"")
            && tools.contains("\"recall\"")
            && !tools.contains("memory_20250818")
    );
}

#[tokio::test]
async fn recall_puts_what_was_said_before_the_session_in_the_now_block_and_a_short_yes_gets_none() {
    let mut fixture = Fixture::new().await;
    // Said yesterday, and more since: older than the ten messages a session opens with.
    let mut said = vec!["참고로 법인 카드 끝 네 자리는 4821이야."];
    let fillers = [
        "오늘 비 와?",
        "점심 뭐 먹지",
        "회의 자료 봤어",
        "세무사님 연락 왔어?",
        "택배 왔어",
        "커피 마시자",
        "견적 다시 볼게",
        "내일 쉬어",
        "보고서 고마워",
        "차 막히네",
        "퇴근할게",
    ];
    said.extend(fillers);
    yesterday_thread(&fixture, &said);
    fixture.restart();
    fixture.desk(vec![done("4821이에요."), done("네.")]);
    fixture.post("법인 카드 끝 네 자리가 뭐였지?").await;
    fixture.until("the answer", |e| has_text(e, "desk", "4821이에요.")).await;
    let note = newest_note(fixture.requests("desk").last().expect("request"));
    assert!(note.contains("Recall:"), "{note}");
    assert!(
        note.contains(
            "[thread #1, owner · 2026-11-24 (Tue) 10:00] 참고로 법인 카드 끝 네 자리는 4821이야."
        ),
        "{note}"
    );
    fixture.idle().await;
    fixture.post("응").await;
    fixture.until("the second reply", |e| of(e, "desk", "finished").len() >= 2).await;
    let note = newest_note(fixture.requests("desk").last().expect("request"));
    assert!(!note.contains("Recall:"), "a short yes is not looked up: {note}");
}

#[tokio::test]
async fn he_corrects_restores_and_forgets_lines_and_the_desk_takes_note() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![done("안녕하세요.")]);
    fixture.post("안녕").await;
    fixture.until("the reply", |e| has_text(e, "desk", "안녕하세요.")).await;
    fixture
        .store()
        .write(keep("한빛 담당은 김 과장이에요.", Section::People, None), &by())
        .expect("kept");
    let (status, line) = api(
        &fixture.app,
        "PATCH",
        "/api/memory/lines/P1",
        Some(json!({"text": "한빛 담당은 김 차장이에요."})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{line}");
    assert_eq!(
        (line["text"].as_str(), line["source"].as_str(), line["by"].as_str()),
        (Some("한빛 담당은 김 차장이에요."), Some("owner"), Some("owner"))
    );
    let (_, history) = api(&fixture.app, "GET", "/api/memory/lines/P1/history", None).await;
    let actions: Vec<&str> =
        history.as_array().expect("versions").iter().filter_map(|v| v["action"].as_str()).collect();
    assert_eq!(actions, ["added", "edited"]);
    let (status, restored) =
        api(&fixture.app, "POST", "/api/memory/lines/P1/restore", Some(json!({"version": 0})))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(restored["text"], "한빛 담당은 김 과장이에요.");
    let (status, _) = api(&fixture.app, "DELETE", "/api/memory/lines/P1", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, missing) = api(&fixture.app, "DELETE", "/api/memory/lines/P1", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "그 기억이 없어요.");
    let (_, view) = api(&fixture.app, "GET", "/api/memory", None).await;
    assert_eq!(
        (view["on"].as_bool(), view["profile"].as_array().map(Vec::len)),
        (Some(true), Some(0))
    );
    // The desk's session took note of each change without a turn.
    fixture.idle().await;
    let session =
        session::Session::load(&fixture.data().join("sessions").join("1.jsonl")).expect("session");
    let text = serde_json::to_string(&session.messages).expect("json");
    assert!(text.contains("On the 기억 screen the owner corrected P1"), "{text}");
    assert!(text.contains("On the 기억 screen the owner removed P1"), "{text}");
    assert_eq!(fixture.requests("desk").len(), 1, "no model call for a note");
}

#[tokio::test]
async fn a_finished_job_goes_into_the_journal_with_the_files_it_made() {
    let fixture = Fixture::new().await;
    let report = fixture.temp.path().join("work").join("보고서_11월.md");
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_j",
            "start_job",
            json!({"goal": "11월 보고서", "done_when": "보고서_11월.md"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![
        calls(vec![tool(
            "toolu_w",
            "str_replace_based_edit_tool",
            json!({"command": "create", "path": report.display().to_string(), "file_text": "# 11월\n"}),
        )]),
        calls(vec![tool(
            "toolu_rep",
            "report",
            json!({"status": "done", "did": "보고서를 만들었어요.", "evidence": ["다시 열어 봤어요."], "not_verified": [], "pending": [], "files": ["보고서_11월.md"]}),
        )]),
        done("다 했어요."),
    ]);
    fixture.post("11월 보고서 만들어 줘").await;
    fixture.until("the report", |e| !of(e, "job", "finished").is_empty()).await;
    let (_, view) = api(&fixture.app, "GET", "/api/memory", None).await;
    assert_eq!(view["days"][0]["day"], "2026-11-25");
    let (_, day) = api(&fixture.app, "GET", "/api/journal?day=2026-11-25", None).await;
    let job = day
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["kind"] == "job")
        .cloned()
        .expect("the job");
    assert_eq!(job["status"], "done");
    assert_eq!(job["title"], "11월 보고서");
    let files: Vec<String> = job["files"]
        .as_array()
        .expect("files")
        .iter()
        .filter_map(|f| f.as_str().map(str::to_owned))
        .collect();
    assert!(
        files.iter().any(|f| Path::new(f).is_absolute() && f.ends_with("보고서_11월.md")),
        "{files:?}"
    );
    // Recall finds it by what he would call it.
    let docs =
        kairos_core::recall::records(&fixture.data(), Some(&fixture.data().join("memories")));
    let hits = kairos_core::recall::search(
        &docs,
        "보고서 어디 있어",
        testing::clock().now(),
        kairos_core::recall::DEEP,
        None,
    );
    assert!(hits.first().is_some_and(|h| h.doc.text.contains("보고서_11월.md")), "{hits:?}");
}

/// Yesterday's conversation, written into the thread before the server starts.
fn yesterday_thread(fixture: &Fixture, said: &[&str]) {
    let mut text = String::new();
    for (n, words) in said.iter().enumerate() {
        let entry = json!({"seq": n + 1, "at": format!("2026-11-24T{:02}:00:00+09:00", 10 + n), "from": "owner",
            "event": {"type": "user_message", "text": words, "attachments": [], "steered": false}});
        text.push_str(&entry.to_string());
        text.push('\n');
    }
    fs::create_dir_all(fixture.data().join("thread")).expect("thread");
    fs::write(fixture.data().join("thread").join("2026-11.jsonl"), text).expect("thread");
}

#[tokio::test]
async fn the_daily_consolidation_proposes_lines_and_keeps_only_what_he_confirms() {
    let mut fixture = Fixture::new().await;
    yesterday_thread(
        &fixture,
        &["보고서 표 빼고 문장으로 줘", "이번에도 표 없이 써 줘", "한빛 건 정리해 줘"],
    );
    yesterday_presence(&fixture);
    fixture.restart();
    fixture.plain(vec![done(
        r#"{"lines": [
            {"section": "reports", "text": "보고는 표 없이 문장으로 받는 걸 좋아해요.", "why": "어제 두 번 표를 빼 달라고 하셨어요.", "seq": 2},
            {"section": "work", "text": "한빛과 거래해요.", "why": "한빛 건을 맡기셨어요.", "seq": 3}
        ]}"#,
    )]);
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    let entries = fixture.until("the proposals", |e| of(e, "host", "proposal").len() == 2).await;
    let first = of(&entries, "host", "proposal")[0]["event"]["id"].as_u64().expect("id");
    let second = of(&entries, "host", "proposal")[1]["event"]["id"].as_u64().expect("id");
    let consolidation = &fixture.requests("plain")[0];
    assert!(
        consolidation["messages"]
            .to_string()
            .contains("[#2 11-24 11:00 owner] 이번에도 표 없이 써 줘")
    );
    assert!(consolidation.get("tools").is_none());
    // Nothing is kept until he says so.
    assert!(fixture.store().profile().is_empty());
    let (_, view) = api(&fixture.app, "GET", "/api/memory", None).await;
    assert_eq!(view["proposals"].as_array().map(Vec::len), Some(2));
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/memory/proposals/{first}"),
        Some(json!({"accept": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/memory/proposals/{second}"),
        Some(json!({"accept": false})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/memory/proposals/{second}"),
        Some(json!({"accept": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let profile = fixture.store().profile();
    assert_eq!(profile.len(), 1);
    assert_eq!(
        (profile[0].source, profile[0].seq, profile[0].by.as_str()),
        (Source::Inferred, Some(2), "consolidation")
    );
    let entries = fixture.entries().await;
    assert_eq!(of(&entries, "owner", "proposal_resolved").len(), 2);
    // Once a day: a second return the same day asks nothing.
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.requests("plain").len(), 1);
}

#[tokio::test]
async fn too_little_said_yesterday_costs_no_consolidation() {
    let mut fixture = Fixture::new().await;
    yesterday_thread(&fixture, &["안녕"]);
    yesterday_presence(&fixture);
    fixture.restart();
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fixture.requests("plain").is_empty(), "no model call");
}

#[tokio::test]
async fn new_files_are_named_only_beside_another_cause_and_not_once_he_said_so() {
    let fixture = Fixture::new().await;
    // Came in this morning, by the fixed clock (not the host's).
    let morning: SystemTime =
        chrono::DateTime::parse_from_rfc3339("2026-11-25T09:00:00+09:00").expect("time").into();
    for path in [
        fixture.home().join("Downloads").join("견적서_A사.pdf"),
        fixture.home().join("Desktop").join("메모.txt"),
    ] {
        fs::write(&path, "x").expect("new file");
        fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(morning)
            .expect("mtime");
    }
    // No other cause: silence, whatever came in.
    yesterday_presence(&fixture);
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fixture.requests("desk").is_empty(), "no word without a cause");
    // With a promise due today, the names come along.
    kairos_core::proactive::followups::FollowUpStore::new(&fixture.data())
        .create(
            kairos_core::proactive::followups::Spec {
                what: "세무사 답장 확인".to_owned(),
                rule: Some(kairos_core::proactive::schedule::Rule::Once {
                    at: "2026-11-25T17:00".to_owned(),
                }),
                until: None,
                probe: None,
                source: "said".to_owned(),
                task: None,
            },
            &kairos_core::proactive::Origin::user(),
            testing::clock().now_utc(),
            &testing::clock().zone(),
        )
        .expect("promise");
    fixture.desk(vec![done("오늘 5시 약속이 있어요."), done("오늘 5시 약속이 있어요.")]);
    yesterday_presence(&fixture);
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    let entries =
        fixture.until("the word", |e| has_text(e, "desk", "오늘 5시 약속이 있어요.")).await;
    assert_eq!(of(&entries, "host", "returned")[0]["event"]["new_files"], 2);
    let words = fixture.requests("desk")[0]["messages"].to_string();
    assert!(words.contains("견적서_A사.pdf") && words.contains("메모.txt"), "{words}");
    // "다운로드 새 파일은 얘기하지 마": a quiet line holds the names back.
    fixture
        .store()
        .write(
            keep("다운로드 새 파일 이름은 말하지 않아요.", Section::Quiet, Some(Mute::NewFiles)),
            &by(),
        )
        .expect("quiet");
    fixture.idle().await;
    yesterday_presence(&fixture);
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    let entries = fixture.until("the second word", |e| of(e, "host", "returned").len() == 2).await;
    assert_eq!(of(&entries, "host", "returned")[1]["event"]["new_files"], 0);
    fixture.idle().await;
    let last = fixture.requests("desk").last().expect("request")["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(last.contains("first time today") && !last.contains("견적서_A사.pdf"), "{last}");
}

#[tokio::test]
async fn a_fresh_data_directory_reaches_a_finished_first_job() {
    let fixture = Fixture::new().await;
    // Three installers in Downloads, older than three months.
    let downloads = fixture.home().join("Downloads");
    let old = SystemTime::now() - Duration::from_secs(120 * 24 * 3600);
    let mut installers = Vec::new();
    for name in ["카카오톡_설치.exe", "한글2024.msi", "zoom_setup.exe"] {
        let path = downloads.join(name);
        fs::write(&path, vec![0u8; 4096]).expect("installer");
        fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(old)
            .expect("mtime");
        installers.push(path.display().to_string());
    }
    let (_, view) = api(&fixture.app, "GET", "/api/onboarding", None).await;
    assert_eq!(view["step"], "not_started");
    let remember = |id: &str, section: &str, text: &str| {
        tool(
            id,
            "remember",
            json!({"where": "profile", "section": section, "text": text, "source": "owner"}),
        )
    };
    fixture.plain(vec![done("ok")]);
    fixture.desk(vec![
        done("안녕하세요, Kairos예요. 뭐라고 불러 드릴까요? 저는 뭐라고 부르시겠어요?"),
        calls(vec![remember("r1", "address", "대표님이라고 불러요."), remember("r2", "address", "Kairos를 카이로스라고 불러요.")]),
        done("네, 대표님. 어떤 일을 하세요?"),
        calls(vec![remember("r3", "work", "세무 회계 사무소를 운영해요.")]),
        done("제가 제일 먼저 덜어 드릴 일이 뭘까요?"),
        calls(vec![remember("r4", "standing", "파일 정리를 맡기고 싶어 해요.")]),
        done("파일 정리는 제가 혼자 하고 되돌리실 수 있어요. 메일과 메시지는 늘 먼저 여쭤봐요. 다운로드에 석 달 넘은 설치 파일이 3개 있어요. 보관함으로 옮길까요?"),
        calls(vec![tool("j1", "start_job", json!({"goal": "다운로드의 석 달 넘은 설치 파일 3개를 보관함으로", "done_when": "다운로드에 그 파일이 없다"}))]),
        done("맡았어요."),
        done("내일 아침에 뭐부터 알려 드릴까요?"),
        calls(vec![tool("f1", "follow_up", json!({"what": "오늘 일정과 할 일 알려 드리기", "every": {"kind": "daily", "time": "09:00"}}))]),
        done("네, 매일 아침 9시에 알려 드릴게요."),
    ]);
    fixture.job(vec![
        calls(vec![tool("h1", "file_hold", json!({"paths": installers, "why": "석 달 넘은 설치 파일"}))]),
        calls(vec![tool("rep", "report", json!({"status": "done", "did": "설치 파일 3개를 보관함으로 옮겼어요.", "evidence": ["다운로드에 남지 않은 걸 봤어요."], "not_verified": [], "pending": [], "files": []}))]),
        done("옮겼어요."),
    ]);
    let started = Instant::now();
    let mut marks: Vec<(&str, Duration)> = Vec::new();
    let (status, view) = api(&fixture.app, "POST", "/api/onboarding/start", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    marks.push(("key checked, look at the PC, first question asked", started.elapsed()));
    fixture
        .until("the first question", |e| {
            has_text(
                e,
                "desk",
                "안녕하세요, Kairos예요. 뭐라고 불러 드릴까요? 저는 뭐라고 부르시겠어요?",
            )
        })
        .await;
    let pc: Vec<String> = fixture.store().profile().into_iter().map(|l| l.text).collect();
    assert!(pc.iter().any(|l| l.contains("석 달 넘은 설치 파일 3개")), "{pc:?}");
    let answers = [
        ("대표님이라고 불러. 너는 카이로스.", "네, 대표님. 어떤 일을 하세요?"),
        ("세무 회계 사무소를 해.", "제가 제일 먼저 덜어 드릴 일이 뭘까요?"),
        (
            "다운로드 폴더 정리부터 해 줘.",
            "파일 정리는 제가 혼자 하고 되돌리실 수 있어요. 메일과 메시지는 늘 먼저 여쭤봐요. 다운로드에 석 달 넘은 설치 파일이 3개 있어요. 보관함으로 옮길까요?",
        ),
    ];
    for (said, reply) in answers {
        fixture.idle().await;
        fixture.post(said).await;
        fixture.until(reply, |e| has_text(e, "desk", reply)).await;
    }
    marks.push(("three questions answered", started.elapsed()));
    let guidance = newest_note(fixture.requests("desk").last().expect("request"));
    assert!(
        guidance.contains("First run, question 3 of 3")
            && guidance.contains("installer file(s) older than three months"),
        "{guidance}"
    );
    fixture.idle().await;
    fixture.post("응").await;
    let entries = fixture.until("the review", |e| !of(e, "host", "review").is_empty()).await;
    marks.push(("first job done, review shown", started.elapsed()));
    let report = of(&entries, "job", "finished");
    assert_eq!(report[0]["event"]["status"], "completed");
    assert!(
        report[0]["event"]["undo"]["reversible"].as_u64().unwrap_or(0) >= 1,
        "되돌리기 offered: {}",
        report[0]
    );
    assert!(installers.iter().all(|path| !Path::new(path).exists()), "put aside");
    let review = &of(&entries, "host", "review")[0]["event"];
    let lines: Vec<&str> = review["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .filter_map(|l| l["text"].as_str())
        .collect();
    assert!(
        lines.contains(&"대표님이라고 불러요.") && lines.contains(&"세무 회계 사무소를 운영해요."),
        "{lines:?}"
    );
    assert!(review["cannot_see"].to_string().contains("메일과 일정"));
    let offers: Vec<String> = of(&entries, "host", "offer")
        .iter()
        .filter_map(|e| e["event"]["kind"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(offers, ["mail"], "Telegram is off, so it is not offered");
    fixture
        .until("the tomorrow question", |e| {
            has_text(e, "desk", "내일 아침에 뭐부터 알려 드릴까요?")
        })
        .await;
    fixture.idle().await;
    fixture.post("아침 9시에 오늘 일정이랑 할 일 알려줘").await;
    fixture
        .until("the promise", |e| has_text(e, "desk", "네, 매일 아침 9시에 알려 드릴게요."))
        .await;
    fixture.idle().await;
    marks.push(("first promise made, first run done", started.elapsed()));
    let (_, view) = api(&fixture.app, "GET", "/api/onboarding", None).await;
    assert_eq!(view["step"], "done");
    let (_, promises) = api(&fixture.app, "GET", "/api/followups", None).await;
    assert_eq!(promises["active"].as_array().map(Vec::len), Some(1));
    // The harness's own part of the ten minutes, the model answering at once.
    for (what, at) in &marks {
        eprintln!("first run on the mock: {:>6} ms  {what}", at.as_millis());
    }
    let total = started.elapsed();
    assert!(total < Duration::from_secs(60), "the harness alone took {total:?}");
}
