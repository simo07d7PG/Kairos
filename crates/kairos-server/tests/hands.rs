//! Kairos's hands against a scripted Messages API: acts that leave the computer wait on a
//! decision record and are run once by the host, a typed yes counts only for the one last
//! card, grants given on a card cover the next act until revoked, a report's file changes are
//! undone, held files come back, and a job can be paused, reordered and corrected.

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
    DataDirs, agent::Settings, config::Config, connections::Connections, prompt, testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, TaskManager, router};
use kairos_tools::{
    mcp::{ServerSpec, vault::MemoryVault},
    testing::{MailFixture, sent_mail, serve_mail},
};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[derive(Default)]
struct Lanes {
    desk: Mutex<VecDeque<MockReply>>,
    job: Mutex<VecDeque<MockReply>>,
}

fn lane_of(body: &Value) -> &'static str {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let first = messages.first().map(|m| m["content"][0]["text"].as_str().unwrap_or("").to_owned());
    let last_user = messages.iter().rev().find(|m| m["role"] == "user");
    let handoff = last_user
        .and_then(|m| m["content"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|b| b["text"] == prompt::HANDOFF_REQUEST);
    if handoff {
        "handoff"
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

fn send(id: &str, to: &str) -> Value {
    tool(
        id,
        "mcp__mail__send_mail",
        json!({"to": to, "subject": "자료", "body": "요청하신 자료를 보내 드려요."}),
    )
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
        let (app, state, loops) = start(temp.path(), &server, &settings).await;
        Self { temp, server, lanes, app, state, loops, settings }
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.lanes.desk.lock().expect("lock").extend(replies);
    }

    fn job(&self, replies: Vec<MockReply>) {
        self.lanes.job.lock().expect("lock").extend(replies);
    }

    async fn restart(&mut self) {
        for task in self.loops.drain(..) {
            task.abort();
        }
        let (app, state, loops) = start(self.temp.path(), &self.server, &self.settings).await;
        self.app = app;
        self.state = state;
        self.loops = loops;
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn work(&self) -> PathBuf {
        self.temp.path().join("work")
    }

    fn sent(&self) -> Vec<Value> {
        sent_mail(&self.temp.path().join("mail.jsonl"))
    }

    fn requests(&self, lane: &str) -> Vec<Value> {
        self.server.requests().into_iter().map(|r| r.body).filter(|b| lane_of(b) == lane).collect()
    }

    async fn post(&self, text: &str) {
        let (status, body) =
            api(&self.app, "POST", "/api/thread/messages", Some(json!({"text": text}))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    }

    async fn entries(&self) -> Vec<Value> {
        let (_, window) = api(&self.app, "GET", "/api/thread?limit=1000", None).await;
        window["entries"].as_array().cloned().unwrap_or_default()
    }

    async fn state(&self) -> Value {
        api(&self.app, "GET", "/api/thread/state", None).await.1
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
            let state = self.state().await;
            if done(&state) {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the state never showed {what}: {:#}", self.state().await);
    }

    /// Waits until the desk has no wake left and is idle.
    async fn desk_idle(&self) {
        self.until_state("the desk idle", |s| {
            s["desk"]["busy"] == false && s["desk"]["waiting"] == 0
        })
        .await;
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
    settings: &Settings,
) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let mut config = Config::default();
    config.mcp.windows_registry = false;
    let connections = Connections::new(&config, Arc::new(MemoryVault::new()));
    let (near, far) = tokio::io::duplex(64 * 1024);
    let fixture = MailFixture {
        sent_log: root.join("mail.jsonl"),
        page: "견적 페이지".to_owned(),
        inbox: String::new(),
    };
    tokio::spawn(serve_mail(far, fixture));
    connections.hub().attach_stream(ServerSpec::stdio("mail", "unused", &[]), near);
    connections.settle(Duration::from_secs(20)).await;
    let toolbox = Toolbox { mcp: Some(connections), ..testing::toolbox() };
    let manager = TaskManager::new(
        settings.clone(),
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

fn of(entries: &[Value], from: &str, kind: &str) -> Vec<Value> {
    entries.iter().filter(|e| e["from"] == from && e["event"]["type"] == kind).cloned().collect()
}

fn has_text(entries: &[Value], text: &str) -> bool {
    of(entries, "desk", "text").iter().any(|e| e["event"]["text"] == text)
}

fn pending(state: &Value) -> Vec<Value> {
    state["pending"].as_array().cloned().unwrap_or_default()
}

fn record(fixture: &Fixture, id: u64) -> Value {
    let path = fixture.data().join("decisions").join(format!("{id}.json"));
    serde_json::from_str(&fs::read_to_string(path).expect("record")).expect("json")
}

#[tokio::test]
async fn a_typed_yes_approves_only_the_one_card_that_is_the_last_thing_in_the_thread() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![send("toolu_1", "tax@example.com")]),
        done("보낼 메일을 카드로 올렸어요."),
    ]);
    fixture.post("세무사님께 자료 보냈다고 메일 보내줘").await;
    let state = fixture.until_state("the card", |s| !pending(s).is_empty()).await;
    let card = &pending(&state)[0];
    assert_eq!(card["tool"], "mcp__mail__send_mail");
    assert_eq!(card["input"]["to"], "tax@example.com");
    assert_eq!(card["effect"], "outward");
    assert_eq!(card["grantable"], true);
    fixture.desk_idle().await;
    assert_eq!(fixture.state().await["pending"][0]["typed"], true);
    assert!(fixture.sent().is_empty(), "nothing is sent before his yes");
    // No tool lets the model decide a card.
    let tools: Vec<String> = fixture.requests("desk")[0]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    assert!(
        !tools
            .iter()
            .any(|t| ["approve", "decide", "resolve", "grant"].iter().any(|w| t.contains(w))),
        "{tools:?}"
    );

    fixture.desk(vec![done("보냈어요.")]);
    fixture.post("응").await;
    let entries = fixture.until("the desk's word", |e| has_text(e, "보냈어요.")).await;
    let resolved = &of(&entries, "owner", "approval_resolved")[0];
    assert_eq!(resolved["event"]["by"], "typed");
    let sent = fixture.sent();
    assert_eq!(sent.len(), 1, "sent once");
    let id = card["id"].as_u64().expect("id");
    let stored = record(&fixture, id);
    assert_eq!(stored["state"], "done");
    assert_eq!(
        stored["input_sha256"],
        kairos_server::call_sha256("mcp__mail__send_mail", &sent[0]),
        "what was sent is what he approved"
    );
    let woke = fixture.requests("desk").last().cloned().expect("request");
    assert!(!woke["messages"].to_string().contains("\"text\":\"응\""), "the harness took the yes");

    // A later prose question: "응" answers the question, not the card.
    fixture.desk_idle().await;
    fixture.desk(vec![
        calls(vec![send("toolu_2", "kim@example.com")]),
        done("이것도 카드로 올렸어요."),
        done("10시예요. 자료도 같이 보낼까요?"),
        done("네, 자료는 따로 챙길게요."),
    ]);
    fixture.post("김 부장님께도 보내줘").await;
    fixture.until_state("the second card", |s| pending(s).len() == 1).await;
    fixture.desk_idle().await;
    fixture.post("그런데 내일 회의 몇 시지?").await;
    fixture.until("the prose question", |e| has_text(e, "10시예요. 자료도 같이 보낼까요?")).await;
    fixture.desk_idle().await;
    assert_eq!(fixture.state().await["pending"][0]["typed"], false);
    fixture.post("응").await;
    fixture.until("the desk's answer to it", |e| has_text(e, "네, 자료는 따로 챙길게요.")).await;
    assert_eq!(pending(&fixture.state().await).len(), 1, "the card still waits");
    assert_eq!(fixture.sent().len(), 1);

    // Two cards: "응" approves neither.
    fixture.desk_idle().await;
    fixture.desk(vec![
        calls(vec![send("toolu_3", "lee@example.com")]),
        done("하나 더 올렸어요."),
        done("어느 쪽을 보낼지 카드에서 골라 주세요."),
    ]);
    fixture.post("이 과장님께도").await;
    fixture.until_state("two cards", |s| pending(s).len() == 2).await;
    fixture.desk_idle().await;
    fixture.post("응").await;
    fixture
        .until("the desk's answer", |e| has_text(e, "어느 쪽을 보낼지 카드에서 골라 주세요."))
        .await;
    assert_eq!(pending(&fixture.state().await).len(), 2);
    assert_eq!(fixture.sent().len(), 1);
}

#[tokio::test]
async fn a_grant_from_a_card_covers_the_next_send_until_it_is_revoked() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![calls(vec![send("toolu_1", "tax@example.com")]), done("카드로 올렸어요.")]);
    fixture.post("세무사님께 메일 보내줘").await;
    let state = fixture.until_state("the card", |s| !pending(s).is_empty()).await;
    let id = pending(&state)[0]["id"].as_u64().expect("id");
    fixture.desk_idle().await;
    fixture.desk(vec![done("보냈어요.")]);
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{id}/approve"),
        Some(json!({"approved": true, "grant": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    fixture.until("the desk's word", |e| has_text(e, "보냈어요.")).await;
    let (_, grants) = api(&fixture.app, "GET", "/api/grants", None).await;
    assert_eq!(grants["grants"][0]["id"], "G-1");
    assert_eq!(
        grants["grants"][0]["rule"],
        json!({"kind": "mcp", "server": "mail", "tool": "send_mail", "recipients": ["tax@example.com"]})
    );
    assert_eq!(grants["grants"][0]["decision"], id);
    assert!(grants["grants"][0]["expires_at"].is_string());
    assert_eq!(grants["history"][0]["action"], "granted");
    assert_eq!(record(&fixture, id)["grant"], "G-1");

    // The next send goes through without a card, and still leaves a record.
    fixture.desk_idle().await;
    fixture.desk(vec![calls(vec![send("toolu_2", "tax@example.com")]), done("또 보냈어요.")]);
    fixture.post("한 번 더 보내줘").await;
    fixture.until("the second send", |e| has_text(e, "또 보냈어요.")).await;
    assert_eq!(fixture.sent().len(), 2);
    assert!(pending(&fixture.state().await).is_empty());
    let records: Vec<Value> = fs::read_dir(fixture.data().join("decisions"))
        .expect("decisions")
        .flatten()
        .filter_map(|e| serde_json::from_str(&fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    assert!(
        records.iter().any(|r| r["by"] == "grant" && r["state"] == "done" && r["grant"] == "G-1")
    );

    // The grant covers the recipient it was given for: another one asks.
    fixture.desk_idle().await;
    fixture.desk(vec![calls(vec![send("toolu_x", "other@example.com")]), done("카드로 올렸어요.")]);
    fixture.post("다른 분께도 보내줘").await;
    fixture.until_state("a card for another recipient", |s| pending(s).len() == 1).await;
    assert_eq!(fixture.sent().len(), 2);

    // Revoked in 권한: it asks again.
    let (status, _) = api(&fixture.app, "DELETE", "/api/grants/G-1", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    fixture.desk_idle().await;
    fixture.desk(vec![calls(vec![send("toolu_3", "tax@example.com")]), done("카드로 올렸어요.")]);
    fixture.post("또 보내줘").await;
    fixture.until_state("a card again", |s| pending(s).len() == 2).await;
    assert_eq!(fixture.sent().len(), 2);
}

#[tokio::test]
async fn a_reports_file_changes_are_undone_and_a_held_file_comes_back() {
    let fixture = Fixture::new().await;
    let downloads = fixture.work().join("다운로드");
    fs::create_dir_all(&downloads).expect("downloads");
    for name in ["견적서.pdf", "사진.jpg", "setup.exe"] {
        fs::write(downloads.join(name), name).expect("file");
    }
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "다운로드 정리", "done_when": "정리됨"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![
        calls(vec![
            tool("toolu_m", "file_mkdir", json!({"path": "다운로드/문서"})),
            tool(
                "toolu_v",
                "file_move",
                json!({"moves": [
                    {"from": "다운로드/견적서.pdf", "to": "다운로드/문서"},
                    {"from": "다운로드/사진.jpg", "to": "다운로드/사진/사진.jpg"},
                ]}),
            ),
            tool(
                "toolu_h",
                "file_hold",
                json!({"paths": ["다운로드/setup.exe"], "why": "설치 파일"}),
            ),
        ]),
        report("done", "다운로드를 정리했어요."),
        done("정리했어요."),
    ]);
    fixture.post("다운로드 정리해").await;
    let entries = fixture.until("the report", |e| !of(e, "job", "finished").is_empty()).await;
    let finished = &of(&entries, "job", "finished")[0];
    let job = finished["job"].as_str().expect("job").to_owned();
    assert_eq!(finished["event"]["undo"]["key"], job.as_str());
    assert_eq!(finished["event"]["undo"]["unrecorded"], 0);
    assert!(finished["event"]["undo"]["reversible"].as_u64().unwrap_or(0) >= 4);
    assert!(pending(&fixture.state().await).is_empty(), "tidying asks nothing");
    assert!(!fixture.data().join("decisions").exists(), "no decision record at all");
    let (_, held) = api(&fixture.app, "GET", "/api/held", None).await;
    assert_eq!(held[0]["by"], job.as_str());
    assert_eq!(held[0]["why"], "설치 파일");
    assert_eq!(held[0]["by_title"], "다운로드 정리");

    let (_, record) = api(&fixture.app, "GET", &format!("/api/undo/{job}"), None).await;
    assert!(record["entries"].as_array().is_some_and(|e| e.len() >= 4), "{record}");
    let (status, undone) = api(&fixture.app, "POST", &format!("/api/undo/{job}"), None).await;
    assert_eq!(status, StatusCode::OK, "{undone}");
    assert!(undone["skipped"].as_array().is_some_and(Vec::is_empty), "{undone}");
    let mut names: Vec<String> = fs::read_dir(&downloads)
        .expect("list")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["setup.exe", "견적서.pdf", "사진.jpg"].map(String::from));
    let entries = fixture.entries().await;
    assert_eq!(of(&entries, "owner", "undone")[0]["event"]["key"], job.as_str());
    let (_, held) = api(&fixture.app, "GET", "/api/held", None).await;
    assert_eq!(held, json!([]), "the held file went back with the undo");

    // A file held by another job comes back from 보관함.
    fixture.desk_idle().await;
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job2",
            "start_job",
            json!({"goal": "설치 파일 치우기", "done_when": "끝"}),
        )]),
        done("맡았어요."),
    ]);
    fixture.job(vec![
        calls(vec![tool("toolu_h2", "file_hold", json!({"paths": ["다운로드/setup.exe"]}))]),
        report("done", "치웠어요."),
        done("치웠어요."),
    ]);
    fixture.post("설치 파일 치워줘").await;
    fixture.until("the second report", |e| of(e, "job", "finished").len() == 2).await;
    assert!(!downloads.join("setup.exe").exists());
    let (_, held) = api(&fixture.app, "GET", "/api/held", None).await;
    let hold = held[0]["id"].as_str().expect("hold").to_owned();
    let (status, restored) =
        api(&fixture.app, "POST", &format!("/api/held/{hold}/restore"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(restored[0]["skipped"], Value::Null);
    assert!(downloads.join("setup.exe").exists());
    // A record that does not exist is not found.
    let (status, _) = api(&fixture.app, "POST", "/api/undo/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_act_running_when_the_app_died_is_unknown_and_never_run_again() {
    let mut fixture = Fixture::new().await;
    fixture.desk(vec![calls(vec![send("toolu_1", "tax@example.com")]), done("카드로 올렸어요.")]);
    fixture.post("세무사님께 메일 보내줘").await;
    let state = fixture.until_state("the card", |s| !pending(s).is_empty()).await;
    let id = pending(&state)[0]["id"].as_u64().expect("id");
    fixture.desk_idle().await;
    // The process dies after writing `executing`, before the act finished: as the host writes
    // it before it starts.
    let path = fixture.data().join("decisions").join(format!("{id}.json"));
    let mut stored = record(&fixture, id);
    stored["state"] = json!("executing");
    fs::write(&path, stored.to_string()).expect("write");
    fixture.desk(vec![done("됐는지 확인이 필요해요.")]);
    fixture.restart().await;
    let entries = fixture.until("the desk told", |e| has_text(e, "됐는지 확인이 필요해요.")).await;
    let unknown = of(&entries, "host", "decision");
    assert_eq!(unknown.last().map(|e| e["event"]["state"].clone()), Some(json!("unknown")));
    assert_eq!(record(&fixture, id)["state"], "unknown");
    assert!(fixture.sent().is_empty(), "never run by the restart");
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/decisions/{id}/approve"),
        Some(json!({"approved": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "and never run again");
    assert!(fixture.sent().is_empty());
}

#[tokio::test]
async fn a_job_is_paused_between_steps_reordered_corrected_and_its_report_marked_seen() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        calls(vec![
            tool("toolu_a", "start_job", json!({"goal": "첫째 일", "done_when": "끝"})),
            tool("toolu_b", "start_job", json!({"goal": "둘째 일", "done_when": "끝"})),
            tool("toolu_c", "start_job", json!({"goal": "셋째 일", "done_when": "끝"})),
        ]),
        done("세 가지 맡았어요."),
        calls(vec![tool("toolu_tell", "tell_job", json!({}))]),
        done("전했어요."),
    ]);
    fixture.job(vec![
        // The first job's long step: it is paused during it and stops after it.
        MockReply::Delayed(
            Duration::from_millis(1500),
            Box::new(calls(vec![tool(
                "toolu_p",
                "update_plan",
                json!({"steps": [{"text": "목록", "status": "in_progress"}]}),
            )])),
        ),
    ]);
    fixture.post("세 가지 해줘").await;
    let state = fixture
        .until_state("one running, two in line", |s| {
            s["jobs"].as_array().is_some_and(|j| j.len() == 3)
                && s["jobs"][0]["status"] == "running"
        })
        .await;
    let ids: Vec<String> = state["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .map(|j| j["id"].as_str().expect("id").to_owned())
        .collect();
    let (first, second, third) = (&ids[0], &ids[1], &ids[2]);
    // The third moves ahead of the second.
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/tasks/{third}/move"), Some(json!({"by": -1})))
            .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let state = fixture.state().await;
    assert_eq!(state["jobs"][1]["id"], third.as_str());
    assert_eq!(state["jobs"][2]["id"], second.as_str());

    // Words for the running job wait in its queue and can be taken back.
    fixture.desk_idle().await;
    fixture.post("아니 PDF만 해").await;
    let state = fixture
        .until_state("his words waiting", |s| {
            s["jobs"][0]["queued"].as_array().is_some_and(|q| !q.is_empty())
        })
        .await;
    let message = state["jobs"][0]["queued"][0]["id"].as_u64().expect("message");
    let (status, _) =
        api(&fixture.app, "DELETE", &format!("/api/tasks/{first}/queued/{message}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(fixture.state().await["jobs"][0]["queued"].as_array().is_some_and(Vec::is_empty));

    // Paused during its step: it stops after it, and the next in line starts.
    fixture.job(vec![done("셋째 끝."), done("둘째 끝.")]);
    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{first}/pause"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(fixture.state().await["jobs"][0]["pausing"], true);
    let entries =
        fixture.until("the other two ended", |e| of(e, "job", "finished").len() == 2).await;
    let order: Vec<String> = of(&entries, "job", "finished")
        .iter()
        .map(|e| e["event"]["answer"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(order, ["셋째 끝.", "둘째 끝."], "the third went first");
    let state = fixture.state().await;
    assert_eq!(state["jobs"][0]["id"], first.as_str());
    assert_eq!(state["jobs"][0]["status"], "paused");
    let paused_lines =
        of(&entries, "job", "job").iter().filter(|e| e["event"]["state"] == "paused").count();
    assert_eq!(paused_lines, 1);
    // He resumes it: it continues from its transcript.
    fixture.job(vec![done("첫째 끝.")]);
    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{first}/resume"), None).await;
    assert_eq!(status, StatusCode::OK);
    fixture.until("the first ended", |e| of(e, "job", "finished").len() == 3).await;
    let resumed = fixture.requests("job").last().cloned().expect("request");
    assert!(resumed["messages"].to_string().contains("목록"), "the transcript was kept");
    assert!(!resumed["messages"].to_string().contains("아니 PDF만 해"), "taken back, never sent");

    // A report he has seen is marked so in the thread.
    let (status, _) =
        api(&fixture.app, "POST", "/api/thread/reviewed", Some(json!({"job": second}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let entries = fixture.entries().await;
    assert_eq!(of(&entries, "owner", "reviewed")[0]["event"]["job"], second.as_str());
}
