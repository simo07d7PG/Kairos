//! The thread, the desk and the job lane against a scripted Messages API: the owner writes in
//! one thread, the desk answers in its own session, long work goes to one job at a time, cards
//! are records on disk that survive a restart, and nothing is lost when the process dies.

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
    config::{Config, ConversationContext},
    prompt,
    session::{self, Session},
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

/// Replies per lane: the desk, the job and the handoff request each take their own script.
#[derive(Default)]
struct Lanes {
    desk: Mutex<VecDeque<MockReply>>,
    job: Mutex<VecDeque<MockReply>>,
    handoff: Mutex<VecDeque<MockReply>>,
}

fn lane_of(body: &Value) -> &'static str {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last_user = messages.iter().rev().find(|m| m["role"] == "user");
    let texts: Vec<String> = last_user
        .and_then(|m| m["content"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|b| b["text"].as_str().map(str::to_owned))
        .collect();
    if texts.iter().any(|t| t == prompt::HANDOFF_REQUEST) {
        return "handoff";
    }
    let first = messages.first().map(|m| m["content"][0]["text"].as_str().unwrap_or("").to_owned());
    if first.unwrap_or_default().contains("Lane: desk") { "desk" } else { "job" }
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
    state: AppState,
    loops: Vec<JoinHandle<()>>,
    settings: Settings,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_settings(Settings::from_config(&Config::default())).await
    }

    async fn with_settings(settings: Settings) -> Self {
        let lanes = Arc::new(Lanes::default());
        let script = lanes.clone();
        let server = MockServer::start_with(move |body, _| {
            let queue = match lane_of(body) {
                "desk" => &script.desk,
                "handoff" => &script.handoff,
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
        let (app, state, loops) = start(temp.path(), &server, &settings);
        Self { temp, server, lanes, app, state, loops, settings }
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.lanes.desk.lock().expect("lock").extend(replies);
    }

    fn job(&self, replies: Vec<MockReply>) {
        self.lanes.job.lock().expect("lock").extend(replies);
    }

    fn handoff(&self, replies: Vec<MockReply>) {
        self.lanes.handoff.lock().expect("lock").extend(replies);
    }

    /// Ends this process's loops and starts a new server over the same data, as after a kill.
    fn restart(&mut self) {
        for task in self.loops.drain(..) {
            task.abort();
        }
        let (app, state, loops) = start(self.temp.path(), &self.server, &self.settings);
        self.app = app;
        self.state = state;
        self.loops = loops;
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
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

    async fn state(&self) -> Value {
        api(&self.app, "GET", "/api/thread/state", None).await.1
    }

    /// Polls the thread until `done` holds for its entries.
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
            let state = self.state().await;
            if done(&state) {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the state never showed {what}: {:#}", self.state().await);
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
    settings: &Settings,
) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let manager = TaskManager::new(
        settings.clone(),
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

fn request_texts(body: &Value) -> String {
    body["messages"].to_string()
}

fn job_finished(entries: &[Value]) -> bool {
    !of(entries, "job", "finished").is_empty()
}

#[tokio::test]
async fn a_message_gets_a_reply_with_its_time_and_the_desk_keeps_its_own_session() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![done("안녕하세요, 대표님.")]);
    let seq = fixture.post("안녕").await;
    let entries = fixture.until("the reply", |e| has_text(e, "desk", "안녕하세요, 대표님.")).await;
    assert_eq!(entries[0]["seq"], seq);
    assert_eq!(entries[0]["event"]["text"], "안녕");
    for entry in &entries {
        let at = entry["at"].as_str().expect("at");
        assert!(chrono::DateTime::parse_from_rfc3339(at).is_ok(), "{at}");
    }
    let seqs: Vec<u64> = entries.iter().map(|e| e["seq"].as_u64().expect("seq")).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    // Entries carry the toolbox's clock (fixed here), and the thread is a file per month of it;
    // the desk's conversation is a session of its own.
    assert!(entries.iter().all(|e| e["at"] == testing::MOMENT), "{entries:?}");
    let month = testing::clock().now().format("%Y-%m").to_string();
    assert!(fixture.data().join("thread").join(format!("{month}.jsonl")).exists());
    let session = Session::load(&fixture.data().join("sessions").join("1.jsonl")).expect("session");
    let opener = session.messages[0].content[0].as_text().expect("opener");
    assert!(opener.starts_with("[Kairos opener] Lane: desk") && opener.contains("No profile yet"));
    assert_eq!(session.messages[0].content[1].as_text(), Some("안녕"));
    let desk = &fixture.requests("desk")[0];
    assert_eq!(desk["system"][0]["text"], prompt::system_prompt().as_str());
    assert_eq!(desk["output_config"]["effort"], "low");
    assert_eq!(desk["messages"][0]["content"][0]["cache_control"]["type"], "ephemeral");
    let note =
        desk["messages"].as_array().expect("messages").iter().find(|m| m["role"] == "system");
    assert!(note.is_some_and(|n| {
        n["content"].as_str().unwrap_or("").contains("Job lane: nothing running")
    }));
    let state = fixture.until_state("the desk idle", |s| s["desk"]["busy"] == false).await;
    assert!(state["jobs"].as_array().expect("jobs").is_empty());
}

#[tokio::test]
async fn the_desk_hands_work_to_a_job_whose_report_reaches_the_thread_as_it_is() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "거래처별 합계 보고서", "done_when": "보고서_11월.md가 있다"}),
        )]),
        done("네, 시작했어요. 20분쯤 걸려요."),
    ]);
    fixture.job(vec![
        calls(vec![tool(
            "toolu_w",
            "str_replace_based_edit_tool",
            json!({"command": "create", "path": "보고서_11월.md", "file_text": "합계 120"}),
        )]),
        report("done", "보고서_11월.md를 만들었어요."),
        done("끝났어요."),
    ]);
    fixture.post("이 엑셀 거래처별로 정리해서 보고서 만들어줘").await;
    let entries = fixture.until("the job's report", job_finished).await;
    let finished = &of(&entries, "job", "finished")[0];
    assert_eq!(finished["event"]["status"], "completed");
    assert_eq!(finished["event"]["report"]["did"], "보고서_11월.md를 만들었어요.");
    let job = finished["job"].as_str().expect("job id").to_owned();
    let states: Vec<String> = of(&entries, "job", "job")
        .iter()
        .map(|e| e["event"]["state"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(states, ["queued", "started"]);
    assert!(has_text(&entries, "desk", "네, 시작했어요. 20분쯤 걸려요."));
    assert!(fixture.temp.path().join("work").join("보고서_11월.md").exists());
    // The job opened from the thread as it was said, and the goal.
    let opener = fixture.requests("job")[0]["messages"][0]["content"][0]["text"]
        .as_str()
        .expect("opener")
        .to_owned();
    assert!(opener.contains("Lane: job"));
    assert!(opener.contains("owner] 이 엑셀 거래처별로 정리해서 보고서 만들어줘"), "{opener}");
    assert!(
        opener.contains("# Goal\n거래처별 합계 보고서")
            && opener.contains("# Done when\n보고서_11월.md가 있다")
    );
    assert_eq!(fixture.requests("job")[0]["output_config"]["effort"], "high");
    // The job keeps its own log; the desk takes note of the end without a request.
    let dir = fixture.data().join("workspaces").join(&job);
    assert!(dir.join("job.json").exists() && dir.join("events.jsonl").exists());
    let session_path = fixture.data().join("sessions").join("1.jsonl");
    for _ in 0..200 {
        if fs::read_to_string(&session_path).expect("session").contains("[Kairos event] Job") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(fs::read_to_string(&session_path).expect("session").contains("ended: done"));
    assert_eq!(fixture.requests("desk").len(), 2, "the report took no desk request");
    let (_, records) = api(&fixture.app, "GET", "/api/records", None).await;
    assert_eq!(records[0]["id"], job.as_str());
    assert_eq!(records[0]["kind"], "job");
}

#[tokio::test]
async fn talk_during_a_job_gets_an_answer_from_its_state_and_a_correction_reaches_it_verbatim() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "PDF와 엑셀 정리", "done_when": "정리됨"}),
        )]),
        done("시작했어요."),
        done("파일을 정리하는 중이에요."),
        calls(vec![tool("toolu_tell", "tell_job", json!({}))]),
        done("전했어요."),
    ]);
    fixture.job(vec![
        calls(vec![tool(
            "toolu_plan",
            "update_plan",
            json!({"steps": [
                {"text": "파일 목록 만들기", "status": "done"},
                {"text": "PDF 옮기기", "status": "in_progress"},
                {"text": "엑셀 옮기기", "status": "pending"},
            ]}),
        )]),
        // The long step: the job is busy while the owner talks.
        MockReply::Delayed(Duration::from_millis(2500), Box::new(done("목록을 다 봤어요."))),
        done("PDF만 정리했어요."),
    ]);
    fixture.post("다운로드 정리해줘").await;
    fixture
        .until_state("the job running", |s| {
            s["jobs"][0]["status"] == "running"
                && s["jobs"][0]["plan"].as_array().is_some_and(|p| !p.is_empty())
        })
        .await;
    fixture.post("지금 뭐 해?").await;
    let entries = fixture
        .until("the desk's answer", |e| has_text(e, "desk", "파일을 정리하는 중이에요."))
        .await;
    assert!(!job_finished(&entries), "the answer came before the job ended");
    let asked = fixture
        .requests("desk")
        .into_iter()
        .find(|b| request_texts(b).contains("지금 뭐 해?"))
        .expect("the desk request");
    let now_block = request_texts(&asked);
    assert!(
        now_block.contains("running") && now_block.contains("plan step 2 of 3: \\\"PDF 옮기기\\\""),
        "{now_block}"
    );

    fixture.post("아니 PDF만 해").await;
    let entries = fixture.until("the job's end", job_finished).await;
    let told: Vec<Value> =
        of(&entries, "job", "job").into_iter().filter(|e| e["event"]["state"] == "told").collect();
    assert_eq!(told.len(), 1);
    let corrected = fixture.requests("job").into_iter().any(|b| {
        b["messages"].as_array().into_iter().flatten().any(|m| {
            m["content"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|block| block["text"] == "아니 PDF만 해")
        })
    });
    assert!(corrected, "his words reached the job as they are");
}

#[tokio::test]
async fn a_second_job_waits_in_line_until_the_first_ends() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![
            tool("toolu_a", "start_job", json!({"goal": "첫째 일", "done_when": "끝"})),
            tool("toolu_b", "start_job", json!({"goal": "둘째 일", "done_when": "끝"})),
        ]),
        done("둘 다 맡았어요."),
    ]);
    fixture.job(vec![
        MockReply::Delayed(Duration::from_millis(800), Box::new(done("첫째 끝."))),
        done("둘째 끝."),
    ]);
    fixture.post("두 가지 해줘").await;
    let state = fixture
        .until_state("one running, one in line", |s| {
            s["jobs"].as_array().is_some_and(|jobs| jobs.len() == 2)
        })
        .await;
    assert_eq!(state["jobs"][0]["status"], "running");
    assert_eq!(state["jobs"][1]["status"], "queued");
    assert_eq!(state["jobs"][1]["title"], "둘째 일");
    let entries = fixture.until("both reports", |e| of(e, "job", "finished").len() == 2).await;
    let order: Vec<String> = of(&entries, "job", "finished")
        .iter()
        .map(|e| e["event"]["answer"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(order, ["첫째 끝.", "둘째 끝."]);
}

#[tokio::test]
async fn a_parked_question_survives_a_restart_and_his_answer_resumes_the_job() {
    let mut fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "거래처 합치기", "done_when": "합쳐짐"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![
        calls(vec![tool(
            "toolu_q",
            "ask_user",
            json!({"question": "'(주)한빛'과 '한빛상사'가 같은 회사인가요?"}),
        )]),
        report("blocked", "답을 기다려요."),
        done("답을 기다릴게요."),
    ]);
    fixture.post("거래처 합쳐줘").await;
    let state = fixture
        .until_state("the card", |s| {
            s["pending"].as_array().is_some_and(|p| !p.is_empty())
                && s["jobs"][0]["status"] == "waiting_answer"
        })
        .await;
    let card = state["pending"][0]["id"].as_u64().expect("card id");
    assert_eq!(state["pending"][0]["kind"], "question");
    let entries = fixture.entries().await;
    assert!(of(&entries, "job", "finished").is_empty(), "a parked job shows no report yet");
    assert_eq!(of(&entries, "job", "question_asked")[0]["event"]["id"], card);
    assert!(fixture.data().join("decisions").join(format!("{card}.json")).exists());

    fixture.restart();
    let state = fixture.state().await;
    assert_eq!(state["pending"][0]["id"], card, "the card is still there");
    assert_eq!(state["jobs"][0]["status"], "waiting_answer");
    fixture.job(vec![report("done", "같은 회사로 합쳤어요."), done("합쳤어요.")]);
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{card}/answer"),
        Some(json!({"answer": "네, 같은 회사예요"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let entries = fixture.until("the report", job_finished).await;
    assert_eq!(
        of(&entries, "owner", "question_answered")[0]["event"]["answer"],
        "네, 같은 회사예요"
    );
    let resumed = fixture.requests("job").last().cloned().expect("resumed request");
    assert!(request_texts(&resumed).contains("네, 같은 회사예요"));
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{card}/answer"),
        Some(json!({"answer": "또"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "answered once");
}

#[tokio::test]
async fn an_approved_act_is_run_once_by_the_host_and_the_job_hears_the_result() {
    let mut settings = Settings::from_config(&Config::default());
    // Every command asks: a harmless one stands in for an act that leaves the computer.
    settings.shell_approval = kairos_core::config::ShellApproval::Ask;
    let fixture = Fixture::with_settings(settings).await;
    let marker = fixture.temp.path().join("work").join("ran.txt");
    let command = "echo ran > ran.txt";
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "표시 파일 만들기", "done_when": "ran.txt가 있다"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![
        calls(vec![tool("toolu_cmd", "shell", json!({"command": command}))]),
        report("blocked", "허락을 기다려요."),
        done("허락을 기다려요."),
    ]);
    fixture.post("표시 파일 만들어줘").await;
    let state =
        fixture.until_state("the approval", |s| s["jobs"][0]["status"] == "waiting_approval").await;
    let card = &state["pending"][0];
    assert_eq!(card["kind"], "approval");
    assert_eq!(card["label"], format!("D-{}", card["id"]));
    assert_eq!(card["tool"], "shell");
    assert_eq!(card["input"]["command"], command, "the card is drawn from the stored call");
    assert_eq!(card["typed"], true, "the only card, and the last item");
    assert!(card["expires_at"].is_string());
    assert!(!marker.exists(), "nothing ran before his yes");
    let id = card["id"].as_u64().expect("id");
    let record = fixture.data().join("decisions").join(format!("{id}.json"));
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(&record).expect("record")).expect("json");
    assert_eq!(stored["state"], "pending");
    assert_eq!(stored["input_sha256"].as_str().map(str::len), Some(64));
    fixture.job(vec![report("done", "만들었어요."), done("만들었어요.")]);
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{id}/approve"),
        Some(json!({"approved": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let entries = fixture.until("the report", job_finished).await;
    assert_eq!(of(&entries, "job", "finished")[0]["event"]["status"], "completed");
    assert!(marker.exists(), "the host ran the stored call");
    let states: Vec<String> = of(&entries, "host", "decision")
        .iter()
        .map(|e| e["event"]["state"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(states, ["executing", "done"]);
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(&record).expect("record")).expect("json");
    assert_eq!(stored["state"], "done");
    let resumed = fixture.requests("job").last().cloned().expect("resumed request");
    assert!(request_texts(&resumed).contains("Kairos ran it once"), "the job heard the result");
    assert_eq!(of(&entries, "owner", "approval_resolved")[0]["event"]["approved"], true);
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{id}/approve"),
        Some(json!({"approved": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "decided once, run once");
}

#[tokio::test]
async fn the_checkpoint_asks_in_won_and_his_no_stops_the_job() {
    let mut settings = Settings::from_config(&Config::default());
    settings.per_task_usd = 0.01;
    let fixture = Fixture::with_settings(settings).await;
    fixture.desk(vec![
        calls(vec![tool("toolu_job", "start_job", json!({"goal": "큰 일", "done_when": "끝"}))]),
        done("맡았어요."),
    ]);
    fixture.job(vec![MockReply::Stream(message_stream_with(
        vec![tool("toolu_1", "shell", json!({"command": "echo step"}))],
        json!({"stop_reason": "tool_use"}),
        json!({"input_tokens": 100_000, "output_tokens": 10_000}),
    ))]);
    fixture.post("큰 일 해줘").await;
    let state =
        fixture.until_state("the checkpoint", |s| s["pending"][0]["kind"] == "checkpoint").await;
    assert_eq!(state["pending"][0]["text"], "이 일에 1천 원쯤 사용. 계속 진행?");
    assert_eq!(state["jobs"][0]["status"], "waiting_answer");
    let card = state["pending"][0]["id"].as_u64().expect("id");
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{card}/approve"),
        Some(json!({"approved": false})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let entries = fixture.until("the end", job_finished).await;
    assert_eq!(of(&entries, "job", "finished")[0]["event"]["status"], "stopped");
}

#[tokio::test]
async fn killing_the_process_mid_turn_loses_no_message_and_the_wake_is_answered_after() {
    let mut fixture = Fixture::new().await;
    fixture.desk(vec![MockReply::Delayed(Duration::from_secs(30), Box::new(done("늦은 답")))]);
    let seq = fixture.post("견적 비교 끝났어?").await;
    // Killed while the desk's request is out.
    for _ in 0..500 {
        if !fixture.requests("desk").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fixture.requests("desk").len(), 1);
    fixture.restart();
    fixture.desk(vec![done("네, 끝났어요. A사가 12% 싸요.")]);
    let entries = fixture
        .until("the answer after the restart", |e| {
            has_text(e, "desk", "네, 끝났어요. A사가 12% 싸요.")
        })
        .await;
    let owner: Vec<&Value> = entries.iter().filter(|e| e["from"] == "owner").collect();
    assert_eq!(owner.len(), 1, "the message is there once");
    assert_eq!(owner[0]["seq"], seq);
    let session = Session::load(&fixture.data().join("sessions").join("1.jsonl")).expect("session");
    let asked = session
        .messages
        .iter()
        .filter(|m| m.content.iter().any(|b| b.as_text() == Some("견적 비교 끝났어?")))
        .count();
    assert_eq!(asked, 1, "the wake went into the session once");
}

#[tokio::test]
async fn an_old_conversation_loads_read_only_as_a_record() {
    let temp_fixture = Fixture::new().await;
    let dir = temp_fixture.data().join("workspaces").join("20261101-090000-0001");
    fs::create_dir_all(&dir).expect("dir");
    let old = json!({
        "task": {"id": "20261101-090000-0001", "prompt": "계약서 봐줘", "title": "계약서 봐줘", "title_manual": true,
                 "starred": true, "project_id": "p1", "workdir": "C:/work", "status": "running",
                 "created_at": "2026-11-01T09:00:00+09:00", "turns": 2, "cost_usd": 0.4,
                 "ask_every_command": false, "origin": "user", "quiet": false},
        "events": [{"type": "text", "text": "9조가 위험해요."}],
    });
    fs::write(dir.join("task.json"), old.to_string()).expect("write");
    let before = fs::read(dir.join("task.json")).expect("read");
    let mut fixture = temp_fixture;
    fixture.restart();
    let (_, records) = api(&fixture.app, "GET", "/api/records", None).await;
    assert_eq!(records[0]["id"], "20261101-090000-0001");
    assert_eq!(records[0]["kind"], "conversation");
    assert_eq!(records[0]["status"], "interrupted");
    let (status, snapshot) =
        api(&fixture.app, "GET", "/api/tasks/20261101-090000-0001", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot["events"][0]["text"], "9조가 위험해요.");
    let (status, _) =
        api(&fixture.app, "POST", "/api/tasks/20261101-090000-0001/resume", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(fs::read(dir.join("task.json")).expect("read"), before, "nothing is written back");
}

fn promise(fixture: &Fixture, what: &str, at: &str) -> u64 {
    use kairos_core::proactive::{
        Origin,
        followups::{FollowUpStore, Spec},
        schedule::Rule,
    };
    let clock = testing::clock();
    FollowUpStore::new(&fixture.data())
        .create(
            Spec {
                what: what.to_owned(),
                rule: Some(Rule::Once { at: at.to_owned() }),
                until: None,
                probe: None,
                source: "said".to_owned(),
                task: None,
            },
            &Origin::claude("desk"),
            clock.now_utc(),
            &clock.zone(),
        )
        .expect("promise")
        .id
}

#[tokio::test]
async fn a_promise_that_comes_due_wakes_the_desk_in_the_thread() {
    let fixture = Fixture::new().await;
    // He is at the PC (input a moment ago), so a due promise interrupts with a toast.
    fixture.state.tasks().set_idle_probe(Arc::new(|| Some(Duration::ZERO)));
    // The clock stands at Wednesday 14:32 in Seoul.
    let id = promise(&fixture, "세무사님 답장이 왔는지 봐줘", "2026-11-25T14:40");
    let (_, listed) = api(&fixture.app, "GET", "/api/followups", None).await;
    assert_eq!(listed["active"][0]["label"], "F-1");
    assert_eq!(listed["active"][0]["next"], "2026-11-25T14:40:00+09:00");
    let mut notable = fixture.state.tasks().activity().subscribe();
    fixture.desk(vec![done("세무사님 답이 아직 없어요.")]);
    let now = testing::clock().now_utc();
    fixture.state.tasks().followup_tick(now + chrono::Duration::minutes(5)).await;
    assert_eq!(fixture.requests("desk").len(), 0, "not before its time");
    fixture.state.tasks().followup_tick(now + chrono::Duration::minutes(9)).await;
    let entries = fixture
        .until("the desk's word", |e| has_text(e, "desk", "세무사님 답이 아직 없어요."))
        .await;
    let due = &of(&entries, "host", "promise")[0];
    assert_eq!(
        (due["event"]["action"].as_str(), due["event"]["id"].as_u64()),
        (Some("due"), Some(id))
    );
    assert_eq!(due["event"]["at"], "2026-11-25T14:40:00+09:00");
    assert_eq!(due["event"]["missed"], false);
    let desk = request_texts(&fixture.requests("desk")[0]);
    assert!(desk.contains("Promise F-1 came due; it was set for 2026-11-25 14:40 (Wed)"), "{desk}");
    assert!(desk.contains("세무사님 답장이 왔는지 봐줘") && !desk.contains("comes late"));
    // A due promise interrupts: the desk's words go out as a `now` message.
    let said = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(event) = notable.recv().await
                && event.kind == "proactive"
            {
                return event;
            }
        }
    })
    .await
    .expect("announced");
    assert_eq!(said.text, "세무사님 답이 아직 없어요.");
    let (_, listed) = api(&fixture.app, "GET", "/api/followups", None).await;
    assert_eq!(listed["active"].as_array().map(Vec::len), Some(0));
    assert_eq!(listed["ended"][0]["state"], "done");
    assert!(
        !fixture.data().join("workspaces").read_dir().is_ok_and(|mut d| d.next().is_some()),
        "no separate conversation"
    );
}

#[tokio::test]
async fn away_from_the_pc_a_due_promise_waits_for_his_return() {
    let fixture = Fixture::new().await;
    // The PC cannot tell idle time: he counts as away.
    let id = promise(&fixture, "세무사님 답장이 왔는지 봐줘", "2026-11-25T14:40");
    let mut notable = fixture.state.tasks().activity().subscribe();
    fixture.desk(vec![
        done("세무사님 답이 아직 없어요."),
        done("다시 오셨네요. 세무사님 답은 아직이에요."),
    ]);
    let now = testing::clock().now_utc();
    fixture.state.tasks().followup_tick(now + chrono::Duration::minutes(9)).await;
    fixture.until("the desk's word", |e| has_text(e, "desk", "세무사님 답이 아직 없어요.")).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut interrupted = false;
    while let Ok(event) = notable.try_recv() {
        interrupted |= event.kind == "proactive";
    }
    assert!(!interrupted, "no toast while he is away");
    assert!(of(&fixture.entries().await, "host", "promise").iter().any(|e| e["event"]["id"] == id));
    // His next first presence names the message that waited.
    yesterday_presence(&fixture);
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    let entries = fixture
        .until("the return", |e| has_text(e, "desk", "다시 오셨네요. 세무사님 답은 아직이에요."))
        .await;
    assert_eq!(of(&entries, "host", "returned")[0]["event"]["kept"], 1);
}

#[tokio::test]
async fn a_promise_missed_while_the_app_was_off_fires_once_at_start_with_its_time() {
    let fixture = Fixture::new().await;
    promise(&fixture, "금요일 오전 확인", "2026-11-27T10:00");
    fixture.desk(vec![done("금요일 10시 약속이었는데 앱이 꺼져 있었어요. 지금 확인했어요.")]);
    let later = chrono::DateTime::parse_from_rfc3339("2026-11-27T13:05:00+09:00")
        .expect("time")
        .with_timezone(&chrono::Utc);
    for _ in 0..3 {
        fixture.state.tasks().followup_tick(later).await;
    }
    fixture
        .until("the late word", |e| {
            has_text(e, "desk", "금요일 10시 약속이었는데 앱이 꺼져 있었어요. 지금 확인했어요.")
        })
        .await;
    let entries = fixture.entries().await;
    let due = of(&entries, "host", "promise");
    assert_eq!(due.len(), 1, "once, however many passes");
    assert_eq!(due[0]["event"]["missed"], true);
    assert_eq!(due[0]["event"]["at"], "2026-11-27T10:00:00+09:00");
    let desk = request_texts(&fixture.requests("desk")[0]);
    assert!(
        desk.contains("set for 2026-11-27 10:00 (Fri)") && desk.contains("comes late"),
        "{desk}"
    );
}

#[tokio::test]
async fn a_promise_due_in_quiet_hours_waits_for_them_to_end() {
    let fixture = Fixture::new().await;
    let tasks = fixture.state.tasks();
    tasks.activity().set_settings(kairos_core::config::NotificationsConfig {
        quiet_hours: "22:00-08:00".to_owned(),
        ..Default::default()
    });
    promise(&fixture, "밤에 확인", "2026-11-25T23:00");
    let at = |text: &str| {
        chrono::DateTime::parse_from_rfc3339(text).expect("time").with_timezone(&chrono::Utc)
    };
    tasks.followup_tick(at("2026-11-25T23:30:00+09:00")).await;
    tasks.followup_tick(at("2026-11-26T07:59:00+09:00")).await;
    assert!(of(&fixture.entries().await, "host", "promise").is_empty(), "nothing in quiet hours");
    let (_, listed) = api(&fixture.app, "GET", "/api/followups", None).await;
    assert_eq!(listed["active"][0]["held"], true);
    fixture.desk(vec![done("밤 11시 약속, 지금 확인했어요.")]);
    tasks.followup_tick(at("2026-11-26T08:01:00+09:00")).await;
    fixture
        .until("the word after quiet hours", |e| {
            has_text(e, "desk", "밤 11시 약속, 지금 확인했어요.")
        })
        .await;
    assert_eq!(fixture.requests("desk").len(), 1);
}

#[tokio::test]
async fn a_probe_wakes_the_desk_only_when_a_matching_file_appears() {
    use kairos_core::proactive::{
        Origin,
        followups::{FollowUpStore, Probe, Spec},
    };
    let fixture = Fixture::new().await;
    let downloads = fixture.temp.path().join("work").join("다운로드");
    fs::create_dir_all(&downloads).expect("downloads");
    fs::write(downloads.join("예전_계약서.pdf"), "old").expect("old file");
    let clock = testing::clock();
    FollowUpStore::new(&fixture.data())
        .create(
            Spec {
                what: "계약서가 들어오면 계약 폴더로 옮기고 알려줘".to_owned(),
                rule: None,
                until: None,
                probe: Some(Probe::Files {
                    folder: downloads.display().to_string(),
                    pattern: "*계약*".to_owned(),
                    recursive: false,
                }),
                source: "said".to_owned(),
                task: None,
            },
            &Origin::claude("desk"),
            clock.now_utc(),
            &clock.zone(),
        )
        .expect("promise");
    let tasks = fixture.state.tasks();
    let mut now = clock.now_utc();
    for n in 0..10 {
        // Noise: files that do not match.
        fs::write(downloads.join(format!("사진_{n}.jpg")), "x").expect("noise");
        tasks.followup_tick(now).await;
        now += chrono::Duration::minutes(5);
    }
    assert_eq!(fixture.requests("desk").len(), 0, "ten unchanged probes, no model call");
    assert!(of(&fixture.entries().await, "host", "promise").is_empty());
    fixture.desk(vec![done("한빛 계약서가 들어와서 계약 폴더로 옮겼어요.")]);
    fs::write(downloads.join("한빛_계약서.pdf"), "contract").expect("contract");
    tasks.followup_tick(now).await;
    fixture
        .until("the word", |e| has_text(e, "desk", "한빛 계약서가 들어와서 계약 폴더로 옮겼어요."))
        .await;
    let changed = &of(&fixture.entries().await, "host", "promise")[0];
    assert_eq!(changed["event"]["action"], "changed");
    assert_eq!(changed["event"]["change"], "새 파일: 한빛_계약서.pdf");
    let desk = request_texts(&fixture.requests("desk")[0]);
    assert!(desk.contains("new: 한빛_계약서.pdf") && desk.contains("계약 폴더로 옮기고"), "{desk}");
    // The file moved away: nothing more.
    fs::remove_file(downloads.join("한빛_계약서.pdf")).expect("moved");
    tasks.followup_tick(now + chrono::Duration::minutes(5)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.requests("desk").len(), 1);
}

#[tokio::test]
async fn a_promise_the_desk_makes_is_shown_and_he_can_snooze_and_cancel_it() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_f",
            "follow_up",
            json!({"what": "세무사 답장 확인", "when": "2026-11-27T10:00"}),
        )]),
        done("네, 금요일 10시에 확인하고 말씀드릴게요."),
    ]);
    fixture.post("금요일 오전 10시에 세무사 답장 챙겨줘").await;
    let entries = fixture
        .until("the word", |e| has_text(e, "desk", "네, 금요일 10시에 확인하고 말씀드릴게요."))
        .await;
    let made = &of(&entries, "desk", "promise")[0];
    assert_eq!(made["event"]["action"], "made");
    assert_eq!(made["event"]["next"], "2026-11-27T10:00:00+09:00");
    let (_, listed) = api(&fixture.app, "GET", "/api/followups", None).await;
    let id = listed["active"][0]["id"].as_u64().expect("id");
    assert_eq!(listed["active"][0]["when"], "2026-11-27T10:00");
    let (status, edited) = api(
        &fixture.app,
        "PATCH",
        &format!("/api/followups/{id}"),
        Some(json!({"when": "2026-11-27T11:00"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["next"], "2026-11-27T11:00:00+09:00");
    let (status, snoozed) = api(
        &fixture.app,
        "POST",
        &format!("/api/followups/{id}/snooze"),
        Some(json!({"until": "2026-11-28T09:00"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{snoozed}");
    assert_eq!(snoozed["next"], "2026-11-28T09:00:00+09:00");
    let (status, _) = api(&fixture.app, "POST", &format!("/api/followups/{id}/cancel"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, again) =
        api(&fixture.app, "POST", &format!("/api/followups/{id}/cancel"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(again["error"], "이미 지켰거나 취소한 약속.");
    let actions: Vec<String> = of(&fixture.entries().await, "owner", "promise")
        .iter()
        .filter_map(|e| e["event"]["action"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(actions, ["edited", "snoozed", "cancelled"]);
    let history =
        fs::read_to_string(fixture.data().join("proactive-history").join("followups.jsonl"))
            .expect("history");
    assert_eq!(history.lines().count(), 4, "made, edited, snoozed, cancelled: {history}");
}

#[tokio::test]
async fn the_first_presence_of_a_day_with_news_wakes_the_desk_once() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![tool("toolu_job", "start_job", json!({"goal": "정리", "done_when": "끝"}))]),
        done("맡았어요."),
        done("좋은 아침이에요. 어제 맡기신 정리는 끝냈어요."),
    ]);
    fixture.job(vec![done("정리했어요.")]);
    fixture.post("정리해줘").await;
    fixture.until("the job's end", job_finished).await;
    fixture
        .until_state("the desk idle", |s| s["desk"]["busy"] == false && s["desk"]["waiting"] == 0)
        .await;
    // Presence is judged by the fixture's fixed clock, so "yesterday" is fixed too.
    yesterday_presence(&fixture);
    for _ in 0..2 {
        let (status, _) =
            api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    fixture
        .until("the morning word", |e| {
            has_text(e, "desk", "좋은 아침이에요. 어제 맡기신 정리는 끝냈어요.")
        })
        .await;
    let woke: Vec<Value> = fixture
        .requests("desk")
        .into_iter()
        .filter(|b| request_texts(b).contains("first time today"))
        .collect();
    assert_eq!(woke.len(), 1);
    assert!(request_texts(&woke[0]).contains("job \\\"정리\\\" ended: done"));
}

fn yesterday_presence(fixture: &Fixture) {
    fs::create_dir_all(fixture.data().join("thread")).expect("thread dir");
    fs::write(
        fixture.data().join("thread").join("presence.json"),
        json!({"day": "2026-11-24", "at": "2026-11-24T18:00:00+09:00"}).to_string(),
    )
    .expect("presence");
}

#[tokio::test]
async fn his_return_with_nothing_to_tell_is_met_with_silence() {
    let fixture = Fixture::new().await;
    yesterday_presence(&fixture);
    let (status, _) =
        api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fixture.entries().await.is_empty(), "no word without a cause");
    assert!(fixture.requests("desk").is_empty(), "and no model call");
}

#[tokio::test]
async fn his_return_names_what_is_due_today_and_old_held_items_once() {
    let fixture = Fixture::new().await;
    promise(&fixture, "한빛 견적 회신 확인", "2026-11-25T17:00");
    let hold = fixture.data().join("held").join("20261010-1");
    fs::create_dir_all(hold.join("files")).expect("hold");
    fs::write(
        hold.join("manifest.json"),
        json!({"id": "20261010-1", "at": "2026-10-10T10:00:00+09:00", "by": "job", "why": "정리",
               "items": [{"original": "C:/Users/kim/Downloads/옛날_설치파일.exe", "stored": "1", "size": 3}]})
        .to_string(),
    )
    .expect("manifest");
    yesterday_presence(&fixture);
    fixture.desk(vec![done(
        "오늘 5시에 한빛 견적 회신을 확인할게요. 보관함에 오래된 파일이 하나 있어요.",
    )]);
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    let entries = fixture
        .until("the word", |e| {
            has_text(
                e,
                "desk",
                "오늘 5시에 한빛 견적 회신을 확인할게요. 보관함에 오래된 파일이 하나 있어요.",
            )
        })
        .await;
    let returned = &of(&entries, "host", "returned")[0];
    assert_eq!(returned["seq"], 1, "the causes come before the word");
    assert_eq!(
        (returned["event"]["due"].as_u64(), returned["event"]["held"].as_u64()),
        (Some(1), Some(1))
    );
    let desk = request_texts(&fixture.requests("desk")[0]);
    assert!(desk.contains("Promises due today: F-1 at 17:00"), "{desk}");
    assert!(desk.contains("옛날_설치파일.exe"), "{desk}");
    // The next day the held item is not mentioned again.
    yesterday_presence(&fixture);
    fixture.desk(vec![done("오늘 5시 약속이 있어요.")]);
    api(&fixture.app, "PUT", "/api/presence", Some(json!({"focused": true}))).await;
    let entries =
        fixture.until("the second word", |e| has_text(e, "desk", "오늘 5시 약속이 있어요.")).await;
    let second = &of(&entries, "host", "returned")[1];
    assert_eq!(
        (second["event"]["due"].as_u64(), second["event"]["held"].as_u64()),
        (Some(1), Some(0))
    );
}

#[tokio::test]
async fn the_desk_session_rolls_over_with_a_handoff_note_at_the_bound() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        MockReply::Stream(message_stream_with(
            vec![json!({"type": "text", "text": "기억해 둘게요."})],
            json!({"stop_reason": "end_turn"}),
            json!({"input_tokens": 1000, "cache_read_input_tokens": 155_000, "output_tokens": 20}),
        )),
        done("12가 3456이에요."),
    ]);
    fixture.handoff(vec![done("He drives car 12가 3456.")]);
    fixture.post("내 차 번호는 12가 3456이야").await;
    let sessions = fixture.data().join("sessions");
    for _ in 0..300 {
        if Session::load(&sessions.join("1.jsonl")).is_ok_and(|s| s.handoff.is_some()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let first = Session::load(&sessions.join("1.jsonl")).expect("first");
    assert_eq!(first.handoff.as_deref(), Some("He drives car 12가 3456."));
    fixture.post("내 차 번호 뭐였지?").await;
    fixture.until("the answer", |e| has_text(e, "desk", "12가 3456이에요.")).await;
    let second = Session::load(&sessions.join("2.jsonl")).expect("second");
    let opener = second.messages[0].content[0].as_text().expect("opener");
    assert!(
        opener.contains("He drives car 12가 3456.")
            && opener.contains("owner] 내 차 번호는 12가 3456이야"),
        "{opener}"
    );
    let handoff = &fixture.requests("handoff")[0];
    assert_eq!(
        handoff["system"],
        fixture.requests("desk")[0]["system"],
        "the handoff reads the same prefix"
    );
}

#[tokio::test]
async fn a_widened_conversation_keeps_its_session_past_the_default_bound() {
    let mut settings = Settings::from_config(&Config::default());
    settings.conversation_context = ConversationContext::Wide;
    let fixture = Fixture::with_settings(settings).await;
    let long = |cache_read: u64, text: &str| {
        MockReply::Stream(message_stream_with(
            vec![json!({"type": "text", "text": text})],
            json!({"stop_reason": "end_turn"}),
            json!({"input_tokens": 1000, "cache_read_input_tokens": cache_read, "output_tokens": 20}),
        ))
    };
    fixture.desk(vec![long(155_000, "첫 답이에요."), long(400_000, "둘째 답이에요.")]);
    fixture.handoff(vec![done("A long talk.")]);
    fixture.post("긴 이야기 하나").await;
    fixture.until("the first answer", |e| has_text(e, "desk", "첫 답이에요.")).await;
    fixture.post("긴 이야기 둘").await;
    fixture.until("the second answer", |e| has_text(e, "desk", "둘째 답이에요.")).await;
    let path = fixture.data().join("sessions").join("1.jsonl");
    for _ in 0..300 {
        if Session::load(&path).is_ok_and(|s| s.handoff.is_some()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // 156k did not close the session; 401k, past the wide bound, did.
    let first = Session::load(&path).expect("first");
    let answers: Vec<&str> = first
        .messages
        .iter()
        .filter(|m| m.role == kairos_llm::Role::Assistant)
        .flat_map(|m| m.content.iter().filter_map(|b| b.as_text()))
        .collect();
    assert_eq!(answers, ["첫 답이에요.", "둘째 답이에요."]);
    assert_eq!(first.handoff.as_deref(), Some("A long talk."));
}

#[tokio::test]
async fn a_session_past_the_cold_bound_rolls_over_when_its_cache_has_gone() {
    let fixture = Fixture::new().await;
    let path = fixture.data().join("sessions").join("1.jsonl");
    // Three hours before the fixed clock: the cache has gone cold, whatever the real time.
    let old = (testing::clock().now() - chrono::Duration::hours(3)).to_rfc3339();
    session::append(
        &path,
        &[
            session::Line::Header {
                n: 1,
                started_at: old.clone(),
                model: "claude-opus-5-5".to_owned(),
                thread_from: 0,
            },
            session::Line::Message {
                message: kairos_llm::Message::user_text(
                    "[Kairos opener] Lane: desk.\n\n어제 이야기",
                ),
            },
            session::Line::Message {
                message: kairos_llm::Message::assistant(vec![kairos_llm::Block::text("네.")]),
            },
            session::Line::Request {
                at: old,
                input_tokens: 500,
                output_tokens: 10,
                cache_read_input_tokens: 64_000,
                cache_creation_input_tokens: 0,
                system_sha256: String::new(),
            },
        ],
    )
    .expect("old session");
    fixture.handoff(vec![done("Yesterday: small talk.")]);
    fixture.desk(vec![done("안녕하세요.")]);
    fixture.post("안녕").await;
    fixture.until("the reply", |e| has_text(e, "desk", "안녕하세요.")).await;
    assert_eq!(
        Session::load(&path).expect("old").handoff.as_deref(),
        Some("Yesterday: small talk.")
    );
    let second = Session::load(&fixture.data().join("sessions").join("2.jsonl")).expect("new");
    assert!(
        second.messages[0].content[0].as_text().expect("opener").contains("Yesterday: small talk.")
    );
    assert_eq!(second.messages[0].content[1].as_text(), Some("안녕"));
}
