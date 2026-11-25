//! Attachments, the folder dialog and opening results, over the HTTP API.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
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
    config::{ApprovalCategory, DesktopApproval, Effort, McpApproval, ShellApproval},
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, ClientFactory, FolderPicker, Opener, TaskManager, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// Header of a 1x1 PNG; enough for the size and type checks.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0,
    1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
];

#[derive(Default)]
struct FakeOpener {
    calls: Mutex<Vec<(String, PathBuf)>>,
}

impl FakeOpener {
    fn calls(&self) -> Vec<(String, PathBuf)> {
        self.calls.lock().expect("lock").clone()
    }
}

impl Opener for FakeOpener {
    fn open(&self, path: &Path) -> Result<(), String> {
        self.calls.lock().expect("lock").push(("open".to_owned(), path.to_owned()));
        Ok(())
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        self.calls.lock().expect("lock").push(("reveal".to_owned(), path.to_owned()));
        Ok(())
    }
}

struct FakePicker {
    answer: Option<PathBuf>,
    /// Tells the test the dialog is open, then waits to be released.
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    starts: Mutex<Vec<Option<PathBuf>>>,
}

impl FakePicker {
    fn answering(answer: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self { answer, gate: Mutex::new(None), starts: Mutex::default() })
    }
}

impl FolderPicker for FakePicker {
    fn available(&self) -> bool {
        true
    }

    fn pick(&self, start: Option<&Path>) -> Result<Option<PathBuf>, String> {
        self.starts.lock().expect("lock").push(start.map(Path::to_owned));
        if let Some((opened, release)) = self.gate.lock().expect("lock").take() {
            opened.send(()).expect("signal");
            release.recv().expect("release");
        }
        Ok(self.answer.clone())
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    workdir: PathBuf,
    app: Router,
    opener: Arc<FakeOpener>,
}

impl Fixture {
    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn task_dir(&self, id: &str) -> PathBuf {
        self.data().join("workspaces").join(id)
    }
}

/// Removes the `\\?\` prefix `canonicalize` adds on Windows.
fn plain(path: PathBuf) -> PathBuf {
    match path.to_string_lossy().strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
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
        memory_approval: kairos_core::config::MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn factory(server: Option<&MockServer>) -> ClientFactory {
    let base_url = server.map(|s| s.base_url.clone());
    Arc::new(move || {
        let base_url = base_url.clone().ok_or_else(|| "no key".to_owned())?;
        let options = ClientOptions { base_url, max_retries: 0, initial_backoff: Duration::ZERO };
        Client::new("test-key", options).map_err(|e| e.to_string())
    })
}

fn fixture(server: Option<&MockServer>, picker: Option<Arc<FakePicker>>) -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("dirs");
    let manager = TaskManager::new(
        settings(),
        Toolbox::default(),
        dirs,
        temp.path().join("default"),
        factory(server),
        3,
    );
    let opener = Arc::new(FakeOpener::default());
    let mut state = AppState::new(manager, TOKEN.to_owned()).with_opener(opener.clone());
    if let Some(picker) = picker {
        state = state.with_folder_picker(picker);
    }
    Fixture { temp, workdir, app: router(state), opener }
}

async fn request(
    app: &Router,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.expect("body").to_bytes().to_vec();
    (status, headers, bytes)
}

async fn api(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    let req = match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .expect("request");
    let (status, _, bytes) = request(app, req).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Uploads raw bytes under `name`, the way the page does.
async fn upload(app: &Router, name: &str, bytes: &[u8]) -> (StatusCode, Value) {
    let encoded: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'.' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let req = Request::post(format!("/api/uploads?name={encoded}"))
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(bytes.to_vec()))
        .expect("request");
    let (status, _, body) = request(app, req).await;
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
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

fn events_of(snapshot: &Value, kind: &str) -> Vec<Value> {
    snapshot["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == kind)
        .cloned()
        .collect()
}

fn completed(count: usize) -> impl Fn(&Value) -> bool {
    move |s| s["task"]["status"] == "completed" && events_of(s, "finished").len() == count
}

fn done_reply(answer: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": answer})], "end_turn"))
}

async fn start_with(fixture: &Fixture, prompt: &str, uploads: &[&str]) -> (StatusCode, Value) {
    let body = json!({
        "prompt": prompt,
        "workdir": fixture.workdir.display().to_string(),
        "uploads": uploads,
    });
    api(&fixture.app, "POST", "/api/tasks", Some(body)).await
}

fn id_of(upload: &Value) -> String {
    upload["id"].as_str().expect("upload id").to_owned()
}

#[tokio::test]
async fn uploads_are_described_by_their_bytes_and_need_the_token() {
    let fixture = fixture(None, None);
    let (status, image) = upload(&fixture.app, "../../shot.txt", PNG).await;
    assert_eq!(status, StatusCode::CREATED, "{image}");
    assert_eq!(image["name"], "shot.txt", "folders are dropped from the name");
    assert_eq!(image["kind"], "image", "the bytes decide, not the name or content type");
    assert_eq!(image["size"], PNG.len());
    assert_eq!(image["id"].as_str().expect("id").len(), 32);

    let (_, text) = upload(&fixture.app, "메모.txt", "안녕하세요".as_bytes()).await;
    assert_eq!(text["name"], "메모.txt");
    assert_eq!(text["kind"], "text");
    let (_, other) = upload(&fixture.app, "CON", b"MZ\x00\x01binary").await;
    assert_eq!(other["name"], "_CON");
    assert_eq!(other["kind"], "other");

    // Everything is staged inside the data directory.
    let staged = fs::read_dir(fixture.data().join("uploads")).expect("uploads").count();
    assert_eq!(staged, 3);

    let req = Request::post("/api/uploads?name=a.txt").body(Body::from("x")).expect("request");
    assert_eq!(request(&fixture.app, req).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn uploads_over_the_limits_are_refused() {
    let fixture = fixture(None, None);
    let (status, body) = upload(&fixture.app, "empty.txt", b"").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().expect("error").contains("빈 파일"));

    let big = vec![b'x'; 25 * 1024 * 1024 + 1];
    let (status, body) = upload(&fixture.app, "big.txt", &big).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().expect("error").contains("25MB"));
    let just_fits = vec![b'x'; 25 * 1024 * 1024];
    assert_eq!(upload(&fixture.app, "fits.txt", &just_fits).await.0, StatusCode::CREATED);
    assert_eq!(
        fs::read_dir(fixture.data().join("uploads")).expect("uploads").count(),
        1,
        "the refused ones left nothing behind"
    );
}

#[tokio::test]
async fn unknown_duplicate_and_too_many_upload_ids_are_refused() {
    let server = MockServer::start(vec![done_reply("ok")]).await;
    let fixture = fixture(Some(&server), None);
    let (_, one) = upload(&fixture.app, "a.txt", b"a").await;
    let id = id_of(&one);

    for bad in ["nope", "../uploads", "../../etc/passwd", &"0".repeat(32)] {
        let (status, body) = start_with(&fixture, "go", &[bad]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (status, _) = start_with(&fixture, "go", &[&id, &id]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the same upload twice");
    let eleven: Vec<String> = (0..11).map(|_| id.clone()).collect();
    let refs: Vec<&str> = eleven.iter().map(String::as_str).collect();
    let (status, body) = start_with(&fixture, "go", &refs).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().expect("error").contains("10개"));

    // None of that used the upload up, and no task was created.
    let (_, list) = api(&fixture.app, "GET", "/api/tasks", None).await;
    assert_eq!(list, json!([]));
    assert_eq!(start_with(&fixture, "go", &[&id]).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn a_task_starts_with_attachments_in_its_folder_and_in_the_request() {
    let server = MockServer::start(vec![done_reply("seen")]).await;
    let fixture = fixture(Some(&server), None);
    let (_, image) = upload(&fixture.app, "shot.png", PNG).await;
    let (_, note) = upload(&fixture.app, "notes.txt", b"hello").await;
    // Looks like an image but is far over what the API accepts inline.
    let mut huge = PNG.to_vec();
    huge.resize(3_600_000, 0);
    let (_, big) = upload(&fixture.app, "huge.png", &huge).await;
    let ids = [id_of(&image), id_of(&note), id_of(&big)];
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();

    let (status, summary) = start_with(&fixture, "Describe these", &ids).await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    let id = summary["id"].as_str().expect("id").to_owned();
    assert_eq!(
        summary["attachments"][0],
        json!({"name": "shot.png", "size": PNG.len(), "kind": "image"})
    );
    let snapshot = wait_for(&fixture.app, &id, completed(1)).await;
    assert_eq!(snapshot["task"]["attachments"].as_array().expect("list").len(), 3);

    let folder = fixture.task_dir(&id).join("attachments");
    assert_eq!(fs::read(folder.join("shot.png")).expect("png"), PNG);
    assert_eq!(fs::read_to_string(folder.join("notes.txt")).expect("txt"), "hello");
    assert_eq!(fs::read_dir(fixture.data().join("uploads")).expect("uploads").count(), 0);

    let content = server.requests()[0].conversation()[0]["content"].clone();
    let content = content.as_array().expect("content");
    assert_eq!(content[0]["text"], "Describe these");
    let listing = content[1]["text"].as_str().expect("note");
    for name in ["shot.png", "notes.txt", "huge.png"] {
        assert!(listing.contains(&folder.join(name).display().to_string()), "{listing}");
    }
    let huge_line = listing.lines().find(|l| l.contains("huge.png")).expect("huge line");
    assert!(huge_line.contains("open it by path"), "{huge_line}");
    let images: Vec<&Value> = content.iter().filter(|b| b["type"] == "image").collect();
    assert_eq!(images.len(), 1, "only the small image is sent as an image");
    assert_eq!(images[0]["source"]["media_type"], "image/png");

    // The upload id is spent.
    assert_eq!(start_with(&fixture, "again", &[ids[0]]).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn follow_ups_carry_attachments_and_names_stay_unique() {
    let server = MockServer::start(vec![done_reply("first"), done_reply("second")]).await;
    let fixture = fixture(Some(&server), None);
    let (_, first) = upload(&fixture.app, "data.csv", b"a,b\n1,2\n").await;
    let (_, summary) = start_with(&fixture, "Look", &[&id_of(&first)]).await;
    let id = summary["id"].as_str().expect("id").to_owned();
    wait_for(&fixture.app, &id, completed(1)).await;

    let (_, again) = upload(&fixture.app, "data.csv", b"c,d\n").await;
    let (_, picture) = upload(&fixture.app, "again.png", PNG).await;
    let body = json!({"text": "Now this", "uploads": [id_of(&again), id_of(&picture)]});
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/tasks/{id}/messages"), Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    let snapshot = wait_for(&fixture.app, &id, completed(2)).await;

    let message = &events_of(&snapshot, "user_message")[0];
    assert_eq!(message["attachments"][0]["name"], "data (2).csv");
    assert_eq!(message["attachments"][1]["kind"], "image");
    let folder = fixture.task_dir(&id).join("attachments");
    assert_eq!(fs::read_to_string(folder.join("data.csv")).expect("old"), "a,b\n1,2\n");
    assert_eq!(fs::read_to_string(folder.join("data (2).csv")).expect("new"), "c,d\n");

    let last = server.requests()[1].conversation()[2]["content"].clone();
    assert_eq!(last[0]["text"], "Now this");
    assert!(last[1]["text"].as_str().expect("note").contains("data (2).csv"));
    assert_eq!(last[2]["type"], "image");

    // A refused message does not consume its uploads.
    let (_, spare) = upload(&fixture.app, "spare.txt", b"s").await;
    let body = json!({"text": "   ", "uploads": [id_of(&spare)]});
    let (status, _) =
        api(&fixture.app, "POST", &format!("/api/tasks/{id}/messages"), Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(fs::read_dir(fixture.data().join("uploads")).expect("uploads").count(), 1);
}

#[tokio::test]
async fn attachment_files_are_served_only_from_the_task_folder() {
    let server = MockServer::start(vec![done_reply("ok")]).await;
    let fixture = fixture(Some(&server), None);
    let (_, image) = upload(&fixture.app, "shot.png", PNG).await;
    let (_, note) = upload(&fixture.app, "n.html", b"<script>alert(1)</script>").await;
    let (_, summary) = start_with(&fixture, "Go", &[&id_of(&image), &id_of(&note)]).await;
    let id = summary["id"].as_str().expect("id").to_owned();
    fs::write(fixture.task_dir(&id).join("secret.txt"), "secret").expect("secret");

    let get = |path: String, token: bool| {
        let mut req = Request::get(path);
        if token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        }
        req.body(Body::empty()).expect("request")
    };
    let (status, headers, body) =
        request(&fixture.app, get(format!("/api/tasks/{id}/attachments/shot.png"), true)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(body, PNG);

    let (status, headers, _) =
        request(&fixture.app, get(format!("/api/tasks/{id}/attachments/n.html"), true)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream", "never rendered");
    assert_eq!(headers[header::CONTENT_DISPOSITION], "attachment");

    for bad in ["..%2Fsecret.txt", "..%5Csecret.txt", "..", "secret.txt", "missing.png"] {
        let (status, _, body) =
            request(&fixture.app, get(format!("/api/tasks/{id}/attachments/{bad}"), true)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}: {}", String::from_utf8_lossy(&body));
    }
    let (status, _, _) =
        request(&fixture.app, get("/api/tasks/nope/attachments/shot.png".into(), true)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) =
        request(&fixture.app, get(format!("/api/tasks/{id}/attachments/shot.png"), false)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_folder_dialog_returns_the_choice_or_null() {
    let chosen = std::env::temp_dir().join("chosen folder");
    let picker = FakePicker::answering(Some(chosen.clone()));
    let fixture = fixture(None, Some(picker.clone()));
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["folder_dialog"], true);

    let (status, body) =
        api(&fixture.app, "POST", "/api/dialogs/folder", Some(json!({"start": "/x"}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["path"], chosen.display().to_string());
    assert_eq!(picker.starts.lock().expect("lock")[0], Some(PathBuf::from("/x")));
    // The start folder is optional.
    let (status, _) = api(&fixture.app, "POST", "/api/dialogs/folder", None).await;
    assert_eq!(status, StatusCode::OK);

    let cancelled = fixture_with_picker(FakePicker::answering(None));
    let (status, body) = api(&cancelled.app, "POST", "/api/dialogs/folder", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"path": null}));
}

fn fixture_with_picker(picker: Arc<FakePicker>) -> Fixture {
    fixture(None, Some(picker))
}

#[cfg(not(windows))]
#[tokio::test]
async fn without_a_dialog_the_endpoint_says_so() {
    let fixture = fixture(None, None);
    let (_, info) = api(&fixture.app, "GET", "/api/info", None).await;
    assert_eq!(info["folder_dialog"], false);
    let (status, body) = api(&fixture.app, "POST", "/api/dialogs/folder", None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(body["error"].as_str().expect("error").contains("직접 입력"));
}

#[tokio::test]
async fn a_second_dialog_while_one_is_open_is_a_conflict() {
    let picker = FakePicker::answering(Some(PathBuf::from("/chosen")));
    let (opened_tx, opened_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *picker.gate.lock().expect("lock") = Some((opened_tx, release_rx));
    let fixture = fixture_with_picker(picker);

    let app = fixture.app.clone();
    let first = tokio::spawn(async move { api(&app, "POST", "/api/dialogs/folder", None).await });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("join")
        .expect("the dialog opened");

    let (status, body) = api(&fixture.app, "POST", "/api/dialogs/folder", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    release_tx.send(()).expect("release");
    let (status, body) = first.await.expect("first request");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["path"], "/chosen");

    // Once closed, it can be opened again.
    let (status, _) = api(&fixture.app, "POST", "/api/dialogs/folder", None).await;
    assert_eq!(status, StatusCode::OK);
}

/// A finished task whose working folder is `fixture.workdir`, with a file in it.
async fn finished_task(fixture: &Fixture) -> String {
    let (status, summary) = start_with(fixture, "make files", &[]).await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    let id = summary["id"].as_str().expect("id").to_owned();
    wait_for(&fixture.app, &id, completed(1)).await;
    id
}

async fn open(fixture: &Fixture, id: &str, body: Value) -> (StatusCode, Value) {
    api(&fixture.app, "POST", &format!("/api/tasks/{id}/open"), Some(body)).await
}

#[tokio::test]
async fn results_open_only_inside_the_working_or_task_folder() {
    let server = MockServer::start(vec![done_reply("done")]).await;
    let fixture = fixture(Some(&server), None);
    let id = finished_task(&fixture).await;
    fs::create_dir_all(fixture.workdir.join("out")).expect("out");
    fs::write(fixture.workdir.join("out").join("report.pdf"), "x").expect("report");
    fs::write(fixture.workdir.join("run.bat"), "echo").expect("bat");
    let outside = fixture.temp.path().join("outside.txt");
    fs::write(&outside, "x").expect("outside");
    // The server hands the opener paths without the `\\?\` prefix Windows adds.
    let root = plain(fixture.workdir.canonicalize().expect("canonical"));

    // Relative and absolute paths both work and reach the opener unchanged.
    let (status, _) = open(&fixture, &id, json!({"path": "out/report.pdf"})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let absolute = root.join("out").join("report.pdf");
    let (status, _) =
        open(&fixture, &id, json!({"path": absolute.display().to_string(), "reveal": true})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = open(&fixture, &id, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "no path: the working folder");
    assert_eq!(
        fixture.opener.calls(),
        [
            ("open".to_owned(), absolute.clone()),
            ("reveal".to_owned(), absolute),
            ("open".to_owned(), root.clone()),
        ]
    );

    // The task's own folder is allowed too.
    let transcript = fixture.task_dir(&id).join("task.json");
    let (status, _) = open(&fixture, &id, json!({"path": transcript.display().to_string()})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Everything else is refused, and nothing reaches the opener.
    let before = fixture.opener.calls().len();
    for path in [
        outside.display().to_string(),
        "../outside.txt".to_owned(),
        fixture.temp.path().display().to_string(),
        fixture.data().display().to_string(),
    ] {
        let (status, body) = open(&fixture, &id, json!({"path": path})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
    }
    let (status, body) = open(&fixture, &id, json!({"path": "missing.txt"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = open(&fixture, "nope", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Programs are shown in their folder, never launched.
    let (status, body) = open(&fixture, &id, json!({"path": "run.bat"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(fixture.opener.calls().len(), before);
    let (status, _) = open(&fixture, &id, json!({"path": "run.bat", "reveal": true})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_out_of_the_folder_is_refused() {
    let server = MockServer::start(vec![done_reply("done")]).await;
    let fixture = fixture(Some(&server), None);
    let id = finished_task(&fixture).await;
    let outside = fixture.temp.path().join("secret.txt");
    fs::write(&outside, "x").expect("secret");
    std::os::unix::fs::symlink(&outside, fixture.workdir.join("link.txt")).expect("link");
    std::os::unix::fs::symlink(fixture.temp.path(), fixture.workdir.join("up")).expect("dir link");
    for path in ["link.txt", "up", "up/secret.txt"] {
        let (status, body) = open(&fixture, &id, json!({"path": path})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
    }
    assert!(fixture.opener.calls().is_empty());
}

#[tokio::test]
async fn the_files_a_run_changed_are_listed_before_it_finishes() {
    let create = json!({
        "type": "tool_use", "id": "toolu_e", "name": "str_replace_based_edit_tool",
        "input": {"command": "create", "path": "report.md", "file_text": "# Report\n"},
    });
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![create], "tool_use")),
        kairos_llm::testing::report_reply(),
        done_reply("Wrote report.md."),
    ])
    .await;
    let fixture = fixture(Some(&server), None);
    fs::write(fixture.workdir.join("old.txt"), "old").expect("old");
    let old = fs::File::options().write(true).open(fixture.workdir.join("old.txt")).expect("open");
    old.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).expect("mtime");
    fs::create_dir_all(fixture.workdir.join("node_modules")).expect("modules");
    fs::write(fixture.workdir.join("node_modules").join("x.js"), "x").expect("dep");

    let (_, summary) = start_with(&fixture, "write a report", &[]).await;
    let id = summary["id"].as_str().expect("id").to_owned();
    let snapshot = wait_for(&fixture.app, &id, completed(1)).await;
    let events = snapshot["events"].as_array().expect("events");
    let changed = events.iter().position(|e| e["type"] == "files_changed").expect("files_changed");
    let finished = events.iter().position(|e| e["type"] == "finished").expect("finished");
    assert!(changed < finished);
    let files = events[changed]["files"].as_array().expect("files");
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0]["relative"], "report.md");
    assert_eq!(files[0]["size"], 9);
    assert!(Path::new(files[0]["path"].as_str().expect("path")).is_absolute());

    // A run that changes nothing reports no list.
    let none = fixture_quiet().await;
    assert!(events_of(&none, "files_changed").is_empty());
}

async fn fixture_quiet() -> Value {
    let server = MockServer::start(vec![done_reply("nothing to do")]).await;
    let fixture = fixture(Some(&server), None);
    let (_, summary) = start_with(&fixture, "think", &[]).await;
    let id = summary["id"].as_str().expect("id").to_owned();
    wait_for(&fixture.app, &id, completed(1)).await
}

#[tokio::test]
async fn tasks_saved_before_attachments_still_load() {
    let fixture = fixture(None, None);
    let dir = fixture.task_dir("20261118-090000-0001");
    fs::create_dir_all(&dir).expect("task dir");
    let snapshot = json!({
        "task": {
            "id": "20261118-090000-0001",
            "prompt": "tidy up",
            "workdir": fixture.workdir.display().to_string(),
            "status": "completed",
            "created_at": "2026-11-18T09:00:00+09:00",
            "turns": 1,
            "cost_usd": 0.1,
            "ask_every_command": false,
        },
        "events": [
            {"type": "user_message", "text": "and more"},
            {"type": "finished", "status": "completed", "message": "ok", "answer": "ok", "transcript": null},
        ],
    });
    fs::write(dir.join("task.json"), snapshot.to_string()).expect("write");
    let dirs = DataDirs::new(fixture.data());
    let manager = TaskManager::new(
        settings(),
        Toolbox::default(),
        dirs,
        fixture.temp.path().join("default"),
        factory(None),
        3,
    );
    let app = router(AppState::new(manager, TOKEN.to_owned()));
    let (status, loaded) = api(&app, "GET", "/api/tasks/20261118-090000-0001", None).await;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(loaded["task"]["attachments"], json!([]));
    assert_eq!(events_of(&loaded, "user_message")[0]["attachments"], json!([]));
}
