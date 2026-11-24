//! Screenshots, the plan checklist and the file preview, over the HTTP API.

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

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
use kairos_server::{AppState, ClientFactory, TaskManager, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const ID: &str = "20261118-090000-0001";

const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0,
    1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
];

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

    fn task_dir(&self, id: &str) -> PathBuf {
        self.data().join("workspaces").join(id)
    }

    /// A fresh server over the same data, as after a restart.
    fn restart(&self) -> Router {
        router(AppState::new(manager(self.temp.path(), self.factory.clone()), TOKEN.to_owned()))
    }

    /// Saves a task and restarts the server so it is loaded.
    fn with_task(mut self, id: &str, events: Value, extra: Value) -> Self {
        self.write_task(id, events, extra);
        self.app = self.restart();
        self
    }

    /// Writes a task snapshot; `extra` adds fields next to `task` and `events`.
    fn write_task(&self, id: &str, events: Value, extra: Value) {
        let dir = self.task_dir(id);
        fs::create_dir_all(&dir).expect("task dir");
        let mut snapshot = json!({
            "task": {
                "id": id,
                "prompt": "look around",
                "workdir": self.workdir.display().to_string(),
                "status": "completed",
                "created_at": "2026-11-18T09:00:00+09:00",
                "turns": 1,
                "cost_usd": 0.1,
                "ask_every_command": false,
            },
            "events": events,
        });
        if let (Some(target), Some(more)) = (snapshot.as_object_mut(), extra.as_object()) {
            target.extend(more.clone());
        }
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
        memory_approval: kairos_core::config::MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn manager(root: &std::path::Path, factory: ClientFactory) -> TaskManager {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    TaskManager::new(settings(), Toolbox::default(), dirs, root.join("default"), factory, 3)
}

fn fixture(server: Option<&MockServer>) -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let base_url = server.map(|s| s.base_url.clone());
    let factory: ClientFactory = Arc::new(move || {
        let base_url = base_url.clone().ok_or_else(|| "no key".to_owned())?;
        let options = ClientOptions { base_url, max_retries: 0, initial_backoff: Duration::ZERO };
        Client::new("test-key", options).map_err(|e| e.to_string())
    });
    let app = router(AppState::new(manager(temp.path(), factory.clone()), TOKEN.to_owned()));
    Fixture { temp, workdir, factory, app }
}

async fn get(
    app: &Router,
    path: &str,
    token: bool,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::get(path);
    if token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    }
    let response =
        app.clone().oneshot(request.body(Body::empty()).expect("request")).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.expect("body").to_bytes().to_vec();
    (status, headers, bytes)
}

async fn api(app: &Router, method: &str, path: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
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

fn encode(path: &str) -> String {
    path.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'-' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn file_url(id: &str, path: &str) -> String {
    format!("/api/tasks/{id}/file?path={}", encode(path))
}

#[tokio::test]
async fn screens_are_served_only_from_the_task_screens_folder() {
    let fixture = fixture(None).with_task(ID, json!([]), json!({}));
    let screens = fixture.task_dir(ID).join("screens");
    fs::create_dir_all(&screens).expect("screens");
    fs::write(screens.join("0001.png"), PNG).expect("png");
    fs::write(screens.join("0002.png"), b"not a png").expect("fake");
    fs::write(fixture.task_dir(ID).join("secret.png"), PNG).expect("secret");
    fs::write(fixture.task_dir(ID).join("0001.png"), PNG).expect("outside");
    fs::write(screens.join("notes.txt"), "x").expect("notes");

    let (status, headers, body) =
        get(&fixture.app, &format!("/api/tasks/{ID}/screens/0001.png"), true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(body, PNG);

    for bad in [
        "0002.png", // not really a PNG
        "..%2F0001.png",
        "..%5C0001.png",
        "..",
        "secret.png",
        "notes.txt",
        "0003.png",
        "1.png",
        "0001.png%00",
    ] {
        let (status, _, _) =
            get(&fixture.app, &format!("/api/tasks/{ID}/screens/{bad}"), true).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
    }
    let (status, _, _) = get(&fixture.app, "/api/tasks/nope/screens/0001.png", true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) =
        get(&fixture.app, &format!("/api/tasks/{ID}/screens/0001.png"), false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[cfg(unix)]
#[tokio::test]
async fn a_screens_link_out_of_the_folder_is_not_served() {
    let fixture = fixture(None).with_task(ID, json!([]), json!({}));
    let screens = fixture.task_dir(ID).join("screens");
    fs::create_dir_all(&screens).expect("screens");
    let outside = fixture.temp.path().join("outside.png");
    fs::write(&outside, PNG).expect("outside");
    std::os::unix::fs::symlink(&outside, screens.join("0001.png")).expect("link");
    let (status, _, _) =
        get(&fixture.app, &format!("/api/tasks/{ID}/screens/0001.png"), true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_file_endpoint_serves_a_short_list_of_types_from_the_bytes() {
    let fixture = fixture(None).with_task(ID, json!([]), json!({}));
    let work = &fixture.workdir;
    fs::create_dir_all(work.join("out")).expect("out");
    fs::write(work.join("out/notes.md"), "# Title\n").expect("md");
    fs::write(work.join("page.html"), "<script>alert(1)</script>").expect("html");
    fs::write(work.join("pic.svg"), "<svg onload=alert(1)/>").expect("svg");
    fs::write(work.join("shot.png"), PNG).expect("png");
    fs::write(work.join("doc.pdf"), b"%PDF-1.4\n%%EOF").expect("pdf");
    fs::write(work.join("fake.png"), "<html>").expect("fake png");
    fs::write(work.join("pack.zip"), b"PK\x03\x04\0\0\0\0").expect("zip");
    fs::write(work.join("empty.txt"), "").expect("empty");
    fs::write(work.join("한글 파일.txt"), "안녕").expect("korean");

    let expect = |path: &str, content_type: &str| {
        let url = file_url(ID, path);
        let content_type = content_type.to_owned();
        let app = fixture.app.clone();
        let path = path.to_owned();
        async move {
            let (status, headers, body) = get(&app, &url, true).await;
            assert_eq!(status, StatusCode::OK, "{path}: {}", String::from_utf8_lossy(&body));
            assert_eq!(headers[header::CONTENT_TYPE], content_type.as_str(), "{path}");
            assert_eq!(headers["x-content-type-options"], "nosniff", "{path}");
            assert!(
                headers[header::CONTENT_SECURITY_POLICY].to_str().expect("csp").contains("sandbox")
            );
            (headers, body)
        }
    };
    let (_, body) = expect("out/notes.md", "text/plain; charset=utf-8").await;
    assert_eq!(body, b"# Title\n");
    // Pages and vector images are text; the client shows them as source or in a sandbox.
    expect("page.html", "text/plain; charset=utf-8").await;
    expect("pic.svg", "text/plain; charset=utf-8").await;
    expect("shot.png", "image/png").await;
    expect("doc.pdf", "application/pdf").await;
    expect("fake.png", "text/plain; charset=utf-8").await;
    expect("empty.txt", "text/plain; charset=utf-8").await;
    expect("한글 파일.txt", "text/plain; charset=utf-8").await;
    let (headers, _) = expect("pack.zip", "application/octet-stream").await;
    assert_eq!(headers[header::CONTENT_DISPOSITION], "attachment");

    // An absolute path inside the folder works as well.
    let absolute = work.join("out").join("notes.md");
    expect(&absolute.display().to_string(), "text/plain; charset=utf-8").await;
    // So does a file in the task's own folder.
    let task_file = fixture.task_dir(ID).join("task.json");
    expect(&task_file.display().to_string(), "text/plain; charset=utf-8").await;
}

#[tokio::test]
async fn the_file_endpoint_refuses_what_open_refuses() {
    let fixture = fixture(None).with_task(ID, json!([]), json!({}));
    fs::write(fixture.workdir.join("a.txt"), "a").expect("a");
    fs::create_dir_all(fixture.workdir.join("dir")).expect("dir");
    let outside = fixture.temp.path().join("outside.txt");
    fs::write(&outside, "x").expect("outside");

    for path in [
        outside.display().to_string(),
        "../outside.txt".to_owned(),
        fixture.data().display().to_string(),
        fixture.temp.path().join("data/config.toml").display().to_string(),
    ] {
        let (status, _, body) = get(&fixture.app, &file_url(ID, &path), true).await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::BAD_REQUEST,
            "{path}: {status} {}",
            String::from_utf8_lossy(&body)
        );
        assert_ne!(body, b"x", "{path}");
    }
    let (status, _, _) = get(&fixture.app, &file_url(ID, "../outside.txt"), true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = get(&fixture.app, &file_url(ID, "missing.txt"), true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = get(&fixture.app, &file_url(ID, "dir"), true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "folders are not previewed");
    let (status, _, _) = get(&fixture.app, &file_url(ID, ""), true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = get(&fixture.app, &format!("/api/tasks/{ID}/file"), true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = get(&fixture.app, &file_url("nope", "a.txt"), true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = get(&fixture.app, &file_url(ID, "a.txt"), false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_cannot_lead_the_preview_out_of_the_folder() {
    let fixture = fixture(None).with_task(ID, json!([]), json!({}));
    let outside = fixture.temp.path().join("secret.txt");
    fs::write(&outside, "top secret").expect("secret");
    std::os::unix::fs::symlink(&outside, fixture.workdir.join("link.txt")).expect("link");
    std::os::unix::fs::symlink(fixture.temp.path(), fixture.workdir.join("up")).expect("dir link");
    for path in ["link.txt", "up/secret.txt"] {
        let (status, _, body) = get(&fixture.app, &file_url(ID, path), true).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert!(!String::from_utf8_lossy(&body).contains("top secret"));
    }
}

#[tokio::test]
async fn files_over_the_size_cap_answer_with_their_size_only() {
    let fixture = fixture(None).with_task(ID, json!([]), json!({}));
    let big = fs::File::create(fixture.workdir.join("big.csv")).expect("create");
    big.set_len(10 * 1024 * 1024 + 1).expect("len");
    let (status, _, body) = get(&fixture.app, &file_url(ID, "big.csv"), true).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let body: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(body["size"], 10 * 1024 * 1024 + 1);
    assert!(body["error"].as_str().expect("message").contains("10MB"));

    fs::write(fixture.workdir.join("ok.csv"), "a,b\n1,2\n").expect("ok");
    let (status, _, _) = get(&fixture.app, &file_url(ID, "ok.csv"), true).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn attachments_can_be_previewed_by_name_only() {
    let fixture = fixture(None).with_task(ID, json!([]), json!({}));
    let attachments = fixture.task_dir(ID).join("attachments");
    fs::create_dir_all(&attachments).expect("attachments");
    fs::write(attachments.join("data.csv"), "a,b\n1,2\n").expect("csv");
    fs::write(attachments.join("page.html"), "<b>x</b>").expect("html");
    fs::write(fixture.task_dir(ID).join("secret.txt"), "s").expect("secret");
    let url = |name: &str| format!("/api/tasks/{ID}/file?from=attachments&path={}", encode(name));

    let (status, headers, body) = get(&fixture.app, &url("data.csv"), true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    assert_eq!(body, b"a,b\n1,2\n");
    let (_, headers, _) = get(&fixture.app, &url("page.html"), true).await;
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    for bad in ["../secret.txt", "secret.txt", "..", "sub/data.csv", "missing.csv"] {
        let (status, _, _) = get(&fixture.app, &url(bad), true).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
    }
}

#[tokio::test]
async fn plan_updates_are_kept_once_in_the_log_and_survive_a_restart() {
    let plan = |id: &str, steps: Value| json!({"type": "tool_use", "id": id, "name": "update_plan", "input": {"steps": steps}});
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![plan(
                "p1",
                json!([
                    {"text": "Collect files", "status": "in_progress"},
                    {"text": "Write summary", "status": "pending"},
                ]),
            )],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![plan(
                "p2",
                json!([
                    {"text": "Collect files", "status": "done"},
                    {"text": "Write summary", "status": "in_progress"},
                ]),
            )],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![json!({"type": "text", "text": "Finished."})],
            "end_turn",
        )),
    ])
    .await;
    let fixture = fixture(Some(&server));
    let body = json!({"prompt": "summarize", "workdir": fixture.workdir.display().to_string()});
    let request = Request::post("/api/tasks")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = fixture.app.clone().oneshot(request).await.expect("response");
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    let id = serde_json::from_slice::<Value>(&bytes).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_owned();

    let snapshot = loop {
        let (_, snapshot) = api(&fixture.app, "GET", &format!("/api/tasks/{id}")).await;
        if snapshot["task"]["status"] == "completed" {
            break snapshot;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let plans = events_of(&snapshot, "plan");
    assert_eq!(plans.len(), 1, "one entry however often the plan changed");
    assert_eq!(plans[0]["steps"][0]["status"], "done");
    assert_eq!(snapshot["plan"][1], json!({"text": "Write summary", "status": "in_progress"}));
    // The tool's own calls are still logged as steps; the UI hides them.
    assert_eq!(events_of(&snapshot, "tool_started").len(), 2);

    let app = fixture.restart();
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{id}")).await;
    assert_eq!(loaded["plan"], snapshot["plan"]);
    assert_eq!(events_of(&loaded, "plan"), plans);
    let on_disk: Value = serde_json::from_str(
        &fs::read_to_string(fixture.task_dir(&id).join("task.json")).expect("task.json"),
    )
    .expect("json");
    assert_eq!(on_disk["plan"], snapshot["plan"]);
}

#[tokio::test]
async fn screenshot_events_and_old_snapshots_load_and_delete_removes_the_screens() {
    let fixture = fixture(None);
    // Written before plans and screenshots existed: no `plan` field.
    fixture.write_task(
        "20261118-080000-0001",
        json!([{"type": "finished", "status": "completed", "message": "ok", "answer": "ok", "transcript": null}]),
        json!({}),
    );
    fixture.write_task(
        ID,
        json!([
            {"type": "tool_started", "name": "computer", "summary": "screenshot"},
            {"type": "screenshot", "file": "0001.png"},
            {"type": "tool_finished", "ok": true, "output": "[image]"},
            {"type": "screens_dropped", "count": 3},
            {"type": "plan", "steps": [{"text": "Look", "status": "done"}]},
        ]),
        json!({"plan": [{"text": "Look", "status": "done"}]}),
    );
    let screens = fixture.task_dir(ID).join("screens");
    fs::create_dir_all(&screens).expect("screens");
    fs::write(screens.join("0001.png"), PNG).expect("png");

    let app = fixture.restart();
    let (status, old) = api(&app, "GET", "/api/tasks/20261118-080000-0001").await;
    assert_eq!(status, StatusCode::OK, "{old}");
    assert_eq!(old["plan"], json!([]));
    let (_, loaded) = api(&app, "GET", &format!("/api/tasks/{ID}")).await;
    assert_eq!(events_of(&loaded, "screenshot")[0]["file"], "0001.png");
    assert_eq!(events_of(&loaded, "screens_dropped")[0]["count"], 3);
    assert_eq!(loaded["plan"][0]["status"], "done");

    let (status, _, _) = get(&app, &format!("/api/tasks/{ID}/screens/0001.png"), true).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = api(&app, "DELETE", &format!("/api/tasks/{ID}")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!screens.exists());
    let (status, _, _) = get(&app, &format!("/api/tasks/{ID}/screens/0001.png"), true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
