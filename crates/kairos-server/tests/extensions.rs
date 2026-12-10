//! In-app extensions against a scripted Messages API: the desk drafts a panel, an automation or
//! a skill with `build_extension`; the thread shows a preview (a panel drawn with live data) and
//! only his 추가 keeps it. A spec outside the schema, or a folder outside his own, is returned
//! to the model as an error. Automations make and cancel promises through the promise store,
//! skills go through the skill store, every version comes back, and a deleted extension can be
//! brought back. Data directories from before load.

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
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
    memory::{MemoryStore, NewLine, Place, Provenance, Source},
    proactive::{
        Origin,
        followups::{FollowUpStore, Spec as FollowUpSpec},
        goals::{GoalStore, Horizon},
        schedule::Rule,
    },
    testing,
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

fn done(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

fn silent() -> MockReply {
    MockReply::Stream(message_stream(Vec::new(), "end_turn"))
}

fn call(name: &str, input: Value) -> MockReply {
    MockReply::Stream(message_stream(
        vec![
            json!({"type": "tool_use", "id": format!("toolu_{name}"), "name": name, "input": input}),
        ],
        "tool_use",
    ))
}

fn build(kind: &str, name: &str, spec: Value) -> MockReply {
    call(
        "build_extension",
        json!({"kind": kind, "name": name, "spec": spec, "why": "견적 마감을 한눈에 보려고 함."}),
    )
}

/// A panel over his goals, a few rows written in the spec and the PDFs in `folder`.
fn quotes_panel(folder: &Path) -> Value {
    json!({
        "sources": {
            "goals": {"kind": "goals"},
            "quotes": {"kind": "static", "rows": [
                {"name": "한빛", "due": "12-15", "amount": 1200},
                {"name": "대성", "due": "12-20", "amount": 800},
            ]},
            "pdfs": {"kind": "files", "folder": folder.display().to_string(), "pattern": "*.pdf"},
        },
        "blocks": [
            {"type": "heading", "text": "견적 마감"},
            {"type": "table", "source": "quotes", "columns": [
                {"field": "name", "label": "거래처"}, {"field": "due", "label": "마감"},
            ]},
            {"type": "stats", "items": [
                {"label": "견적", "value": {"source": "quotes", "agg": "count"}},
                {"label": "합계", "value": {"source": "quotes", "agg": "sum", "field": "amount"}},
            ]},
            {"type": "progress", "label": "목표", "value": {"source": "goals", "agg": "count"}, "max": 3},
            {"type": "list", "source": "pdfs", "text": "name", "meta": "age_days"},
            {"type": "buttons", "items": [
                {"label": "다시 정리", "send": "견적 마감 다시 정리해 줘"},
                {"label": "쓴 돈", "open": "usage"},
            ]},
        ],
    })
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    server: MockServer,
    desk: Arc<Mutex<VecDeque<MockReply>>>,
    app: Router,
    loops: Vec<JoinHandle<()>>,
}

impl Fixture {
    async fn new() -> Self {
        Self::seeded(|_| {}).await
    }

    async fn seeded(seed: impl FnOnce(&Path)) -> Self {
        let desk: Arc<Mutex<VecDeque<MockReply>>> = Arc::default();
        let script = desk.clone();
        let server = MockServer::start_with(move |_, _| {
            script.lock().unwrap_or_else(PoisonError::into_inner).pop_front().unwrap_or_else(silent)
        })
        .await;
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().to_path_buf();
        fs::create_dir_all(root.join("data")).expect("data dir");
        fs::create_dir_all(root.join("Downloads")).expect("downloads");
        seed(&root.join("data"));
        let (app, loops) = start(&root, &server);
        Self { _temp: temp, root, server, desk, app, loops }
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn downloads(&self) -> PathBuf {
        self.root.join("Downloads")
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.desk.lock().expect("lock").extend(replies);
    }

    fn requests(&self) -> Vec<String> {
        self.server.requests().into_iter().map(|r| r.body["messages"].to_string()).collect()
    }

    async fn entries(&self) -> Vec<Value> {
        let (_, window) = api(&self.app, "GET", "/api/thread?limit=1000", None).await;
        window["entries"].as_array().cloned().unwrap_or_default()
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

    /// He says `text`; the desk answers with the replies queued before.
    async fn say(&self, text: &str) {
        let (status, _) =
            api(&self.app, "POST", "/api/thread/messages", Some(json!({"text": text}))).await;
        assert!(status.is_success(), "{status}");
        // The wake is taken before the desk turns busy.
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.desk_idle().await;
    }

    async fn drafts(&self) -> Vec<Value> {
        of(&self.entries().await, "desk", "extension_draft")
    }

    async fn answer(&self, id: u64, answer: &str) -> StatusCode {
        let path = format!("/api/extension-drafts/{id}");
        api(&self.app, "POST", &path, Some(json!({"answer": answer}))).await.0
    }

    async fn list(&self) -> Value {
        api(&self.app, "GET", "/api/extensions", None).await.1
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.loops {
            task.abort();
        }
    }
}

fn start(root: &Path, server: &MockServer) -> (Router, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let toolbox = Toolbox {
        memory: Some(dirs.memories.clone()),
        skills: Some(dirs.skills.clone()),
        ..testing::toolbox()
    };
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
        desktop: None,
        documents: None,
        downloads: Some(root.join("Downloads")),
    });
    let state = AppState::new(manager, TOKEN.to_owned());
    let loops = state.tasks_arc().spawn_loops();
    (router(state), loops)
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

fn block<'a>(view: &'a Value, kind: &str) -> &'a Value {
    view["blocks"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == kind))
        .unwrap_or_else(|| panic!("no {kind} block in {view}"))
}

/// Writes `name` in `folder`, last changed `days_ago` days before the fixed clock.
fn file(folder: &Path, name: &str, bytes: usize, days_ago: u64) {
    let path = folder.join(name);
    fs::write(&path, vec![b'x'; bytes]).expect("write");
    let now: SystemTime = testing::clock().now_utc().into();
    let when = now - Duration::from_secs(days_ago * 86_400);
    fs::File::options().write(true).open(&path).expect("open").set_modified(when).expect("mtime");
}

#[tokio::test]
async fn a_panel_draft_shows_live_data_and_only_add_keeps_it() {
    let fixture = Fixture::new().await;
    let clock = testing::clock();
    GoalStore::new(&fixture.data())
        .add("견적서 마감", Horizon::Week, "said", &Origin::user(), clock.now_utc(), &clock.zone())
        .expect("goal");
    file(&fixture.downloads(), "견적_한빛.pdf", 2048, 3);
    file(&fixture.downloads(), "메모.txt", 10, 1);
    fixture.desk(vec![
        build("panel", "견적 마감 현황", quotes_panel(&fixture.downloads())),
        done("이렇게 만들어 봤어요."),
    ]);
    fixture.say("견적 마감 현황 보는 화면 있으면 좋겠어").await;

    let drafts = fixture.drafts().await;
    assert_eq!(drafts.len(), 1, "{drafts:#?}");
    let card = &drafts[0]["event"];
    assert_eq!(
        (card["kind"].as_str(), card["name"].as_str()),
        (Some("panel"), Some("견적 마감 현황"))
    );
    assert_eq!(card["outside"], false);
    let view = &card["preview"]["panel"];
    assert_eq!(block(view, "table")["rows"], json!([["한빛", "12-15"], ["대성", "12-20"]]));
    assert_eq!(block(view, "stats")["items"][1], json!({"label": "합계", "value": "2,000"}));
    assert_eq!(block(view, "progress")["text"], "1 / 3");
    let files = &block(view, "list")["items"];
    assert_eq!(files.as_array().map(Vec::len), Some(1), "only the PDF: {files}");
    assert_eq!(files[0], json!({"text": "견적_한빛.pdf", "meta": "3일 전"}));
    assert_eq!(block(view, "buttons")["items"][0]["send"], "견적 마감 다시 정리해 줘");
    let result = &fixture.requests()[1];
    assert!(result.contains("Shown to the owner as draft XD-1"), "{result}");

    // Nothing is kept before 추가.
    assert_eq!(fixture.list().await["items"], json!([]));
    assert!(
        !fixture.data().join("extensions.json").exists() || {
            let (_, panels) = api(&fixture.app, "GET", "/api/extensions/panels", None).await;
            panels == json!([])
        }
    );

    assert_eq!(fixture.answer(1, "add").await, StatusCode::NO_CONTENT);
    assert_eq!(fixture.answer(1, "add").await, StatusCode::CONFLICT, "once");
    let list = fixture.list().await;
    assert_eq!(list["items"][0]["name"], "견적 마감 현황");
    assert_eq!(list["items"][0]["version"], 1);
    let (_, panels) = api(&fixture.app, "GET", "/api/extensions/panels", None).await;
    assert_eq!(panels[0]["view"]["blocks"][0]["text"], "견적 마감");
    let entries = fixture.entries().await;
    let resolved = &of(&entries, "owner", "extension_draft_resolved")[0]["event"];
    assert_eq!(
        (resolved["answer"].as_str(), resolved["extension"].as_u64()),
        (Some("added"), Some(1))
    );
    // The history keeps each change with who made it.
    let history = fs::read_to_string(fixture.data().join("proactive-history/extensions.jsonl"))
        .expect("history");
    assert!(history.contains("\"action\":\"draft\"") && history.contains("\"action\":\"add\""));
    assert!(history.contains("\"origin\":\"user\""));

    // The desk hears it at its next turn, and knows the extension by its id.
    fixture.desk(vec![done("네.")]);
    fixture.say("고마워").await;
    let last = fixture.requests().last().cloned().expect("request");
    assert!(last.contains("pressed 추가 on draft XD-1: extension X-1"), "{last}");
    assert!(last.contains("X-1 panel \\\"견적 마감 현황\\\""), "{last}");
}

#[tokio::test]
async fn dismissing_keeps_nothing_and_a_draft_is_answered_once() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![build("panel", "견적 마감", quotes_panel(&fixture.downloads())), silent()]);
    fixture.say("견적 화면 만들어 줘").await;
    assert_eq!(fixture.answer(1, "dismiss").await, StatusCode::NO_CONTENT);
    assert_eq!(fixture.answer(1, "add").await, StatusCode::CONFLICT);
    assert_eq!(fixture.answer(9, "add").await, StatusCode::NOT_FOUND);
    assert_eq!(fixture.answer(1, "maybe").await, StatusCode::BAD_REQUEST);
    assert_eq!(fixture.list().await["items"], json!([]));
    let entries = fixture.entries().await;
    assert_eq!(
        of(&entries, "owner", "extension_draft_resolved")[0]["event"]["answer"],
        "dismissed"
    );
}

#[tokio::test]
async fn specs_outside_the_schema_or_his_folders_go_back_to_the_model() {
    let fixture = Fixture::new().await;
    let elsewhere = fixture.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("dir");
    let mut unknown = quotes_panel(&fixture.downloads());
    unknown["blocks"][0] = json!({"type": "html", "html": "<b>견적</b>"});
    let mut oversized = quotes_panel(&fixture.downloads());
    oversized["blocks"][0]["text"] = json!("가".repeat(20_000));
    let mut shell = quotes_panel(&fixture.downloads());
    shell["sources"]["disk"] = json!({"kind": "shell", "command": "dir"});
    fixture.desk(vec![
        build("panel", "견적", unknown),
        build("panel", "견적", oversized),
        build("panel", "견적", shell),
        build("panel", "견적", quotes_panel(&elsewhere)),
        build("panel", "견적", quotes_panel(&fixture.data())),
        done("만들 수 없었어요."),
    ]);
    fixture.say("견적 화면 만들어 줘").await;
    let requests = fixture.requests();
    let results: Vec<&String> = requests.iter().skip(1).collect();
    assert!(results[0].contains("unknown type `html`"), "{}", results[0]);
    assert!(results[1].contains("bytes; at most"), "{}", results[1]);
    assert!(results[2].contains("unknown source kind `shell`"), "{}", results[2]);
    assert!(results[3].contains("outside the folders a panel may list"), "{}", results[3]);
    assert!(results[4].contains("Kairos's own folders"), "{}", results[4]);
    assert!(fixture.drafts().await.is_empty(), "nothing drafted");
}

#[tokio::test]
async fn versions_come_back_and_a_deleted_extension_can_be_brought_back() {
    let fixture = Fixture::new().await;
    let mut second = quotes_panel(&fixture.downloads());
    second["blocks"][0]["text"] = json!("이번 주 견적");
    fixture.desk(vec![build("panel", "견적 마감", quotes_panel(&fixture.downloads())), silent()]);
    fixture.say("견적 화면 만들어 줘").await;
    assert_eq!(fixture.answer(1, "add").await, StatusCode::NO_CONTENT);

    // 고치기 on the panel: his words in the thread, and the desk gets the spec to change.
    fixture.desk(vec![
        call(
            "build_extension",
            json!({"kind": "panel", "name": "견적 마감", "spec": second, "why": "제목 변경", "replaces": "X-1"}),
        ),
        silent(),
    ]);
    let (status, _) = api(
        &fixture.app,
        "POST",
        "/api/extensions/1/revise",
        Some(json!({"text": "제목을 이번 주 견적으로"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(50)).await;
    fixture.desk_idle().await;
    let entries = fixture.entries().await;
    let said = of(&entries, "owner", "user_message");
    assert_eq!(
        said.last().expect("his words")["event"]["text"],
        "‘견적 마감’ 고치기: 제목을 이번 주 견적으로"
    );
    let asked = fixture.requests().iter().rev().nth(1).cloned().expect("request");
    assert!(asked.contains("asks to change extension X-1"), "{asked}");
    assert!(asked.contains("Its spec now:"), "{asked}");
    let drafts = fixture.drafts().await;
    assert_eq!(drafts[1]["event"]["replaces"], 1);
    assert_eq!(fixture.answer(2, "add").await, StatusCode::NO_CONTENT);
    let list = fixture.list().await;
    assert_eq!(
        (list["items"].as_array().map(Vec::len), list["items"][0]["version"].as_u64()),
        (Some(1), Some(2))
    );

    // 되돌리기 to version 1 is version 3 with version 1's spec.
    let (status, _) =
        api(&fixture.app, "POST", "/api/extensions/1/revert", Some(json!({"version": 1}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, history) = api(&fixture.app, "GET", "/api/extensions/1/history", None).await;
    let versions: Vec<(u64, String, bool)> = history
        .as_array()
        .expect("history")
        .iter()
        .map(|v| {
            (
                v["n"].as_u64().unwrap_or(0),
                v["from"].as_str().unwrap_or("").to_owned(),
                v["current"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        versions,
        [(3, "v1".to_owned(), true), (2, "XD-2".to_owned(), false), (1, "XD-1".to_owned(), false)]
    );
    let (_, panels) = api(&fixture.app, "GET", "/api/extensions/panels", None).await;
    assert_eq!(panels[0]["view"]["blocks"][0]["text"], "견적 마감");

    // 숨기기 takes it off the tab; deleting keeps it to bring back.
    let (status, _) =
        api(&fixture.app, "POST", "/api/extensions/1/enabled", Some(json!({"enabled": false})))
            .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, panels) = api(&fixture.app, "GET", "/api/extensions/panels", None).await;
    assert_eq!(panels, json!([]));
    let (status, _) = api(&fixture.app, "DELETE", "/api/extensions/1", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let list = fixture.list().await;
    assert_eq!(list["items"], json!([]));
    assert_eq!(list["removed"][0]["name"], "견적 마감");
    let (status, _) = api(&fixture.app, "POST", "/api/extensions/1/restore", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let list = fixture.list().await;
    assert_eq!(
        (list["items"][0]["enabled"].as_bool(), list["items"][0]["versions"].as_u64()),
        (Some(true), Some(3))
    );
}

#[tokio::test]
async fn an_automation_makes_its_promises_and_taking_it_away_cancels_them() {
    let fixture = Fixture::new().await;
    let spec = json!({
        "instruction": "다운로드 폴더에서 석 달 넘은 설치 파일을 보관함으로 옮기고 결과를 알려 줘.",
        "triggers": [{"every": {"kind": "weekly", "days": [1], "time": "09:00"}}],
    });
    fixture.desk(vec![build("automation", "월요일 다운로드 정리", spec), silent()]);
    fixture.say("매주 월요일 다운로드 정리해 줘").await;
    let card = &fixture.drafts().await[0]["event"];
    assert_eq!(card["preview"]["automation"]["triggers"], json!(["매주 월 09:00"]));
    let store = FollowUpStore::new(&fixture.data());
    assert!(store.active().is_empty(), "no promise before 추가");

    assert_eq!(fixture.answer(1, "add").await, StatusCode::NO_CONTENT);
    let active = store.active();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].source, "extension");
    assert!(active[0].what.starts_with("다운로드 폴더에서"));
    assert_eq!(fixture.list().await["items"][0]["summary"], "매주 월 09:00");

    // Off cancels the promise; on makes it again; deleting cancels it for good.
    let toggle = |on: bool| {
        api(&fixture.app, "POST", "/api/extensions/1/enabled", Some(json!({"enabled": on})))
    };
    assert_eq!(toggle(false).await.0, StatusCode::NO_CONTENT);
    assert!(store.active().is_empty());
    assert_eq!(toggle(true).await.0, StatusCode::NO_CONTENT);
    assert_eq!(store.active().len(), 1);
    assert_eq!(
        api(&fixture.app, "DELETE", "/api/extensions/1", None).await.0,
        StatusCode::NO_CONTENT
    );
    assert!(store.active().is_empty());
    let cancelled = fs::read_to_string(fixture.data().join("proactive-history/followups.jsonl"))
        .expect("promise history");
    assert_eq!(cancelled.matches("\"action\":\"cancel\"").count(), 2);
}

#[tokio::test]
async fn a_skill_extension_is_kept_through_the_skill_store() {
    let fixture = Fixture::new().await;
    let spec = json!({
        "name": "weekly-report",
        "description": "주간 보고서를 쓸 때",
        "content": "1. 표 없이 문장으로 쓴다.\n2. 숫자는 원본과 대조한다.",
    });
    fixture.desk(vec![build("skill", "주간 보고서 방식", spec), silent()]);
    fixture.say("보고서 쓸 때 이렇게 해: 표 없이 문장으로, 숫자는 원본과 대조").await;
    let card = &fixture.drafts().await[0]["event"];
    assert_eq!(card["preview"]["skill"]["name"], "weekly-report");
    let skill = fixture.data().join("skills").join("weekly-report").join("SKILL.md");
    assert!(!skill.exists(), "nothing before 추가");
    assert_eq!(fixture.answer(1, "add").await, StatusCode::NO_CONTENT);
    let text = fs::read_to_string(&skill).expect("skill");
    assert!(text.contains("표 없이 문장으로"));
    let (_, history) = api(&fixture.app, "GET", "/api/skills/weekly-report/history", None).await;
    assert!(history.as_array().is_some_and(|list| !list.is_empty()), "{history}");
    assert_eq!(
        api(&fixture.app, "DELETE", "/api/extensions/1", None).await.0,
        StatusCode::NO_CONTENT
    );
    assert!(!skill.exists(), "taken out with the extension");
    let (_, deleted) = api(&fixture.app, "GET", "/api/deleted-skills", None).await;
    assert!(deleted.to_string().contains("weekly-report"), "the skill history keeps it: {deleted}");
}

#[tokio::test]
async fn a_draft_says_it_read_outside_content_and_a_revision_or_redraft_replaces_it() {
    let fixture = Fixture::new().await;
    let doc = fixture.root.join("work").join("견적.txt");
    fs::write(&doc, "한빛 12-15 마감").expect("doc");
    fixture.desk(vec![
        call("read_file", json!({"path": doc.display().to_string()})),
        build("panel", "견적 마감", quotes_panel(&fixture.downloads())),
        silent(),
    ]);
    fixture.say("이 파일 보고 견적 화면 만들어 줘").await;
    let card = &fixture.drafts().await[0]["event"];
    assert_eq!(card["outside"], true, "{card}");

    fixture.desk(vec![build("panel", "견적 마감", quotes_panel(&fixture.downloads())), silent()]);
    let (status, _) = api(
        &fixture.app,
        "POST",
        "/api/extension-drafts/1/revise",
        Some(json!({"text": "금액도 보여 줘"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(50)).await;
    fixture.desk_idle().await;
    let asked = fixture.requests().iter().rev().nth(1).cloned().expect("request");
    assert!(asked.contains("asks to change draft XD-1"), "{asked}");
    assert!(asked.contains("금액도 보여 줘"), "{asked}");
    assert_eq!(fixture.answer(1, "add").await, StatusCode::CONFLICT, "revised: answered");
    assert_eq!(fixture.drafts().await.len(), 2);

    // The same thing drafted again: the open card gives way, so one waits for him.
    fixture.desk(vec![
        build("panel", "견적 마감", quotes_panel(&fixture.downloads())),
        build("panel", "견적 마감", quotes_panel(&fixture.downloads())),
        silent(),
    ]);
    fixture.say("다시 만들어 줘").await;
    let replaced: Vec<(Value, Value)> =
        of(&fixture.entries().await, "desk", "extension_draft_resolved")
            .iter()
            .map(|entry| (entry["event"]["id"].clone(), entry["event"]["answer"].clone()))
            .collect();
    assert_eq!(replaced, vec![(json!(2), json!("replaced")), (json!(3), json!("replaced"))]);
    let told = fixture.requests().last().cloned().expect("request");
    assert!(told.contains("It takes the place of XD-3"), "{told}");
    assert_eq!(fixture.answer(3, "add").await, StatusCode::CONFLICT);
    assert_eq!(fixture.answer(4, "add").await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn each_source_reads_with_the_fixed_clock() {
    let fixture = Fixture::new().await;
    let data = fixture.data();
    let clock = testing::clock();
    let (now, zone) = (clock.now_utc(), clock.zone());
    GoalStore::new(&data)
        .add("견적서 마감", Horizon::Week, "said", &Origin::user(), now, &zone)
        .expect("goal");
    FollowUpStore::new(&data)
        .create(
            FollowUpSpec {
                what: "세무사 답장 확인".to_owned(),
                rule: Some(Rule::Daily { time: "10:00".to_owned() }),
                until: None,
                probe: None,
                source: "said".to_owned(),
                task: None,
            },
            &Origin::user(),
            now,
            &zone,
        )
        .expect("promise");
    MemoryStore::new(&data, &data.join("memories"))
        .write(
            NewLine {
                place: Place::Note,
                text: "한빛 견적은 부가세 별도".to_owned(),
                section: None,
                topic: Some("견적".to_owned()),
                source: Source::Owner,
                mutes: None,
                replaces: None,
            },
            &Provenance {
                at: clock.now().to_rfc3339(),
                by: "owner".to_owned(),
                seq: None,
                job: None,
            },
        )
        .expect("note");
    kairos_core::usage::Ledger::new(data.join("usage")).add(0.5).expect("spend");
    fs::create_dir_all(fixture.downloads().join("2026")).expect("sub");
    file(&fixture.downloads(), "견적_대성.pdf", 1_572_864, 1);
    file(&fixture.downloads().join("2026"), "견적_한빛.pdf", 10, 5);
    let spec = json!({
        "sources": {
            "goals": {"kind": "goals"},
            "promises": {"kind": "promises"},
            "spend": {"kind": "spend", "days": 3},
            "files": {"kind": "files", "folder": fixture.downloads().display().to_string(), "pattern": "견적*", "recursive": true},
            "notes": {"kind": "notes", "topic": "견적"},
            "ideas": {"kind": "suggestions"},
            "later": {"kind": "model", "ask": "이번 달 견적 마감일", "fields": ["name", "due"]},
        },
        "blocks": [
            {"type": "list", "source": "goals", "text": "text", "meta": "span"},
            {"type": "table", "source": "promises", "columns": [{"field": "what", "label": "약속"}, {"field": "next", "label": "다음"}, {"field": "every", "label": "반복"}]},
            {"type": "chart", "kind": "bar", "source": "spend", "x": "date", "y": "won"},
            {"type": "table", "source": "files", "columns": [{"field": "name", "label": "파일"}, {"field": "size", "label": "크기"}, {"field": "modified", "label": "바뀐 때"}]},
            {"type": "list", "source": "notes", "text": "text", "meta": "date"},
            {"type": "list", "source": "ideas", "text": "title", "empty": "제안 없음."},
            {"type": "list", "source": "later", "text": "name", "meta": "due"},
        ],
    });
    fixture.desk(vec![build("panel", "견적 한눈에", spec), silent()]);
    fixture.say("견적 한눈에 보는 화면").await;
    let drafts = fixture.drafts().await;
    assert!(!drafts.is_empty(), "{}", fixture.requests().last().cloned().unwrap_or_default());
    let card = &drafts[0]["event"];
    let blocks = card["preview"]["panel"]["blocks"].as_array().cloned().expect("blocks");
    assert_eq!(
        blocks[0]["items"],
        json!([{"text": "견적서 마감", "meta": "이번 주 · 11월 29일까지"}])
    );
    assert_eq!(blocks[1]["rows"], json!([["세무사 답장 확인", "11-26 10:00", "매일 10:00"]]));
    let points = blocks[2]["points"].as_array().expect("points");
    assert_eq!(points.len(), 3);
    assert!(points[2]["y"].as_f64().expect("won") > 0.0, "today's spend in won: {points:?}");
    assert_eq!(blocks[2]["unit"], "원");
    assert_eq!(
        blocks[3]["rows"],
        json!([
            ["견적_대성.pdf", "1.5 MB", "11-24 14:32"],
            ["견적_한빛.pdf", "10 B", "11-20 14:32"],
        ])
    );
    assert_eq!(
        blocks[4]["items"],
        json!([{"text": "한빛 견적은 부가세 별도", "meta": "2026-11-25"}])
    );
    assert_eq!(blocks[5]["empty"], "제안 없음.");
    assert_eq!(blocks[6]["empty"], "새로 고침 전.", "the model is not asked for a preview");
    assert_eq!(card["preview"]["panel"]["refreshable"], true);

    // 새로 고침 asks the model once and keeps its rows.
    assert_eq!(fixture.answer(1, "add").await, StatusCode::NO_CONTENT);
    let before = fixture.requests().len();
    fixture.desk(vec![done(r#"{"later": [{"name": "한빛", "due": "12-15"}]}"#)]);
    let (status, refreshed) = api(&fixture.app, "POST", "/api/extensions/1/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{refreshed}");
    assert_eq!(fixture.requests().len(), before + 1, "one request");
    assert_eq!(refreshed["view"]["blocks"][6]["items"], json!([{"text": "한빛", "meta": "12-15"}]));
    assert!(refreshed["view"]["refreshed_at"].is_string());
}

#[tokio::test]
async fn a_data_directory_from_before_loads_without_extensions() {
    let fixture = Fixture::seeded(|data| {
        fs::write(data.join("followups.json"), r#"{"items": []}"#).expect("old file");
    })
    .await;
    let list = fixture.list().await;
    assert_eq!(
        (list["items"].clone(), list["removed"].clone(), list["max"].as_u64()),
        (json!([]), json!([]), Some(20))
    );
    let (status, panels) = api(&fixture.app, "GET", "/api/extensions/panels", None).await;
    assert_eq!((status, panels), (StatusCode::OK, json!([])));
    assert_eq!(
        api(&fixture.app, "GET", "/api/extensions/7/history", None).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(!fixture.data().join("extensions.json").exists(), "reading writes nothing");
}
