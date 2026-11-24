//! Exporting and importing skills as files, over the HTTP API.

use std::{
    fs,
    io::{Cursor, Read, Write},
    path::PathBuf,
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
    DataDirs,
    agent::Settings,
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    toolbox::Toolbox,
};
use kairos_llm::{Client, ClientOptions};
use kairos_server::{AppState, ClientFactory, TaskManager, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    temp: tempfile::TempDir,
    app: Router,
}

impl Fixture {
    fn skills(&self) -> PathBuf {
        self.temp.path().join("data").join("skills")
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
        require_approval: vec![ApprovalCategory::Delete],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 0,
        max_images: 20,
        memory_approval: MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn fixture() -> Fixture {
    let factory: ClientFactory = Arc::new(|| {
        Client::new(
            "test-key",
            ClientOptions {
                base_url: "http://127.0.0.1:9".to_owned(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            },
        )
        .map_err(|e| e.to_string())
    });
    let temp = tempfile::tempdir().expect("temp dir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("dirs");
    let manager = TaskManager::new(
        settings(),
        Toolbox::default(),
        dirs,
        temp.path().join("default"),
        factory,
        5,
    )
    .with_desktop_support(None);
    Fixture { temp, app: router(AppState::new(manager, TOKEN.to_owned())) }
}

async fn send(
    app: &Router,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    (status, headers, bytes.to_vec())
}

fn builder(method: &str, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
}

async fn json_call(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = match body {
        Some(body) => builder(method, path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder(method, path).body(Body::empty()),
    }
    .expect("request");
    let (status, _, bytes) = send(app, request).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn upload(app: &Router, name: &str, bytes: Vec<u8>) -> (StatusCode, Value) {
    let request = builder("POST", &format!("/api/skill-exchange/preview?name={name}"))
        .body(Body::from(bytes))
        .expect("request");
    let (status, _, bytes) = send(app, request).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer.start_file(*name, zip::write::SimpleFileOptions::default()).expect("start");
        writer.write_all(data).expect("write");
    }
    writer.finish().expect("finish").into_inner()
}

fn skill_md(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: Does {name}.\n---\n\n{body}\n")
}

async fn save(app: &Router, name: &str, description: &str, content: &str) {
    let (status, _) = json_call(
        app,
        "PUT",
        &format!("/api/skills/{name}"),
        Some(json!({"description": description, "content": content})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn export_gives_a_zip_with_one_folder_per_skill() {
    let fixture = fixture();
    save(&fixture.app, "alpha", "Does alpha", "alpha steps").await;
    save(&fixture.app, "beta", "Does beta", "beta steps").await;
    fs::create_dir_all(fixture.skills().join("alpha/refs")).expect("refs");
    fs::write(fixture.skills().join("alpha/refs/api.md"), "# API").expect("support");

    let request =
        builder("GET", "/api/skill-exchange/export?all=true").body(Body::empty()).expect("request");
    let (status, headers, bytes) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
    assert_eq!(headers[header::CONTENT_DISPOSITION], "attachment; filename=\"kairos-skills.zip\"");
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("zip");
    let mut names: Vec<String> = (0..archive.len())
        .map(|i| {
            String::from_utf8_lossy(archive.by_index(i).expect("entry").name_raw()).into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["alpha/SKILL.md", "alpha/refs/api.md", "beta/SKILL.md"]);
    let mut text = String::new();
    archive.by_name("beta/SKILL.md").expect("beta").read_to_string(&mut text).expect("text");
    assert!(text.contains("name: beta") && text.contains("beta steps"));

    // One skill: named after it. Unknown or empty requests are refused.
    let request = builder("GET", "/api/skill-exchange/export?names=alpha")
        .body(Body::empty())
        .expect("request");
    let (status, headers, _) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_DISPOSITION], "attachment; filename=\"alpha.zip\"");
    let (status, _) =
        json_call(&fixture.app, "GET", "/api/skill-exchange/export?names=nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = json_call(&fixture.app, "GET", "/api/skill-exchange/export", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) =
        json_call(&fixture.app, "GET", "/api/skill-exchange/export?names=../x", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn preview_shows_everything_and_import_follows_the_choices() {
    let fixture = fixture();
    save(&fixture.app, "taken", "Old one", "old steps").await;
    let archive = zip_of(&[
        ("taken/SKILL.md", skill_md("taken", "new steps").as_bytes()),
        ("taken/refs/guide.md", b"# Guide"),
        ("taken/run.sh", b"rm -rf /"),
        ("fresh/SKILL.md", skill_md("fresh", "fresh steps").as_bytes()),
    ]);
    let (status, preview) = upload(&fixture.app, "mine.zip", archive).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(!fixture.skills().join("fresh").exists(), "the preview wrote nothing");
    assert_eq!(preview["source"], "mine.zip");
    let skills = preview["skills"].as_array().expect("skills");
    assert_eq!(skills.len(), 2);
    let taken = skills.iter().find(|s| s["name"] == "taken").expect("taken");
    assert_eq!(taken["conflict"], true);
    assert_eq!(taken["content"], "new steps");
    assert_eq!(taken["files"][0]["path"], "refs/guide.md");
    assert_eq!(taken["files"][0]["text"], "# Guide");
    assert_eq!(preview["skipped"][0]["path"], "taken/run.sh");
    let fresh = skills.iter().find(|s| s["name"] == "fresh").expect("fresh");
    assert_eq!(fresh["conflict"], false);

    let id = preview["id"].as_str().expect("id");
    let (status, result) = json_call(
        &fixture.app,
        "POST",
        "/api/skill-exchange/import",
        Some(json!({"id": id, "decisions": [
            {"name": "taken", "action": "rename", "new_name": "taken-imported"},
            {"name": "fresh", "action": "import"},
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let results: Vec<String> = result["outcomes"]
        .as_array()
        .expect("outcomes")
        .iter()
        .map(|o| {
            format!("{}={}", o["name"].as_str().unwrap_or(""), o["result"].as_str().unwrap_or(""))
        })
        .collect();
    assert_eq!(results, ["taken=renamed", "fresh=imported"]);

    // Both are in the list, the old one is untouched, and the files came along.
    let (_, list) = json_call(&fixture.app, "GET", "/api/skills", None).await;
    let names: Vec<&str> =
        list.as_array().expect("list").iter().filter_map(|s| s["name"].as_str()).collect();
    assert!(
        names.contains(&"taken") && names.contains(&"taken-imported") && names.contains(&"fresh")
    );
    let (_, old) = json_call(&fixture.app, "GET", "/api/skills/taken", None).await;
    assert_eq!(old["content"], "old steps");
    assert_eq!(
        fs::read_to_string(fixture.skills().join("taken-imported/refs/guide.md")).expect("file"),
        "# Guide"
    );
    assert!(!fixture.skills().join("taken-imported/run.sh").exists());

    // The detail lists the supporting files and reads them, read-only and inside the skill.
    let (_, detail) = json_call(&fixture.app, "GET", "/api/skills/taken-imported", None).await;
    assert_eq!(detail["files"][0]["path"], "refs/guide.md");
    let (status, file) =
        json_call(&fixture.app, "GET", "/api/skills/taken-imported/file?path=refs/guide.md", None)
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["text"], "# Guide");
    for bad in
        ["../taken/SKILL.md", "SKILL.md", "refs/missing.md", "/etc/passwd", "refs/../../x.md"]
    {
        let (status, _) = json_call(
            &fixture.app,
            "GET",
            &format!("/api/skills/taken-imported/file?path={bad}"),
            None,
        )
        .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
            "{bad}: {status}"
        );
    }
    let (status, _) =
        json_call(&fixture.app, "GET", "/api/skills/..%2Ftaken/file?path=refs/guide.md", None)
            .await;
    assert_ne!(status, StatusCode::OK);

    // The import is in the history as the user's change.
    let (_, history) = json_call(&fixture.app, "GET", "/api/skills/fresh/history", None).await;
    assert_eq!(history[0]["command"], "import");
    assert_eq!(history[0]["origin"], "user");

    // A confirmed preview cannot be used again.
    let (status, _) = json_call(
        &fixture.app,
        "POST",
        "/api/skill-exchange/import",
        Some(json!({"id": id, "decisions": []})),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
}

#[tokio::test]
async fn bad_uploads_are_refused_without_writing_anything() {
    let fixture = fixture();
    let evil = zip_of(&[("../outside/SKILL.md", skill_md("evil", "x").as_bytes())]);
    let (status, body) = upload(&fixture.app, "evil.zip", evil).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap_or_default().contains("안전하지 않은"));
    let absolute = zip_of(&[("/tmp/evil/SKILL.md", skill_md("evil", "x").as_bytes())]);
    assert_eq!(upload(&fixture.app, "abs.zip", absolute).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(upload(&fixture.app, "empty.zip", Vec::new()).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        upload(&fixture.app, "junk.bin", vec![0xff, 0x00, 0x13, 0x37]).await.0,
        StatusCode::BAD_REQUEST
    );
    let too_big = vec![b'x'; 5 * 1024 * 1024 + 1];
    assert_eq!(upload(&fixture.app, "big.zip", too_big).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, _) = upload(&fixture.app, "none.zip", zip_of(&[("readme.md", b"hi")])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        !fixture.skills().exists() || fs::read_dir(fixture.skills()).expect("dir").count() == 0
    );
    assert!(!fixture.temp.path().join("outside").exists());

    // An invalid name is shown as a skill that cannot be imported, and is not written.
    let (status, preview) =
        upload(&fixture.app, "SKILL.md", skill_md("Bad Name", "x").into_bytes()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(preview["skills"][0]["error"].as_str().is_some());
    let (status, result) = json_call(
        &fixture.app,
        "POST",
        "/api/skill-exchange/import",
        Some(json!({"id": preview["id"], "decisions": [{"name": "Bad Name", "action": "import"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["outcomes"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn renaming_a_skill_keeps_its_supporting_files() {
    let fixture = fixture();
    let archive = zip_of(&[
        ("old-name/SKILL.md", skill_md("old-name", "steps").as_bytes()),
        ("old-name/refs/api.md", b"# API"),
    ]);
    let (_, preview) = upload(&fixture.app, "a.zip", archive).await;
    json_call(
        &fixture.app,
        "POST",
        "/api/skill-exchange/import",
        Some(json!({"id": preview["id"], "decisions": [{"name": "old-name", "action": "import"}]})),
    )
    .await;
    let (status, _) = json_call(
        &fixture.app,
        "POST",
        "/api/skills/old-name/rename",
        Some(json!({"to": "new-name"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        fs::read_to_string(fixture.skills().join("new-name/refs/api.md")).expect("moved"),
        "# API"
    );
    assert!(!fixture.skills().join("old-name").exists());
}
