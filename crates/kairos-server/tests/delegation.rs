//! Helper agents through the HTTP API: their events reach the log and the live stream, their
//! approvals wait next to each other and say who asks, and stopping the task stops them.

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
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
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
const HELPER_MARK: &str = "# You are a helper";

struct Fixture {
    workdir: PathBuf,
    app: Router,
    _temp: tempfile::TempDir,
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
        compact_at_tokens: 0,
        max_images: 20,
        memory_approval: MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn fixture(server: &MockServer) -> Fixture {
    let base_url = server.base_url.clone();
    let factory: ClientFactory = Arc::new(move || {
        let options = ClientOptions {
            base_url: base_url.clone(),
            max_retries: 0,
            initial_backoff: Duration::ZERO,
        };
        Client::new("test-key", options).map_err(|e| e.to_string())
    });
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
        factory,
        5,
    )
    .with_desktop_support(None);
    let app = router(AppState::new(manager, TOKEN.to_owned()));
    Fixture { workdir, app, _temp: temp }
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

fn is_helper(body: &Value) -> bool {
    body["system"][0]["text"].as_str().unwrap_or_default().contains(HELPER_MARK)
}

fn brief(body: &Value) -> String {
    body["messages"][0]["content"][0]["text"].as_str().unwrap_or_default().to_owned()
}

fn message_count(body: &Value) -> usize {
    kairos_llm::testing::conversation(body).len()
}

fn calls(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

fn end(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

fn delegate_two() -> MockReply {
    calls(vec![
        json!({"type": "tool_use", "id": "toolu_d", "name": "delegate", "input": {"helpers": [
            {"title": "Tidy A", "brief": "tidy-a"}, {"title": "Tidy B", "brief": "tidy-b"},
        ]}}),
    ])
}

fn remove(file: &str) -> Value {
    json!({"type": "tool_use", "id": format!("toolu_rm_{file}"), "name": "shell",
        "input": {"command": format!("rm {file}")}})
}

#[tokio::test]
async fn helper_approvals_wait_together_and_name_the_helper() {
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                delegate_two()
            } else if kairos_llm::testing::conversation(body)
                .iter()
                .any(|m| m["content"].to_string().contains("toolu_report"))
            {
                end("Both tidied.")
            } else {
                kairos_llm::testing::report_reply()
            };
        }
        match (brief(body).as_str(), message_count(body)) {
            ("tidy-a", 1) => calls(vec![remove("a.txt")]),
            ("tidy-b", 1) => calls(vec![remove("b.txt")]),
            (_, _) => end("tidied"),
        }
    })
    .await;
    let fixture = fixture(&server);
    fs::write(fixture.workdir.join("a.txt"), "a").expect("a");
    fs::write(fixture.workdir.join("b.txt"), "b").expect("b");
    let (status, summary) = api(
        &fixture.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "Tidy both", "workdir": fixture.workdir.display().to_string()})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{summary}");
    let id = summary["id"].as_str().expect("id").to_owned();

    // Both helpers ask at the same time; both requests are open.
    let waiting = wait_for(&fixture.app, &id, |s| {
        events_of(s, "approval_requested").len() == 2 && s["task"]["status"] == "waiting_approval"
    })
    .await;
    let requests = events_of(&waiting, "approval_requested");
    let labels: Vec<String> = requests
        .iter()
        .map(|r| {
            format!(
                "{}|{}",
                r["helper"]["title"].as_str().unwrap_or(""),
                r["action"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert!(
        labels.iter().any(|l| l.starts_with("Tidy A|") && l.ends_with("rm a.txt")),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.starts_with("Tidy B|") && l.ends_with("rm b.txt")),
        "{labels:?}"
    );
    let ids: Vec<u64> = requests.iter().filter_map(|r| r["id"].as_u64()).collect();
    assert_ne!(ids[0], ids[1]);
    assert!(fixture.workdir.join("a.txt").exists() && fixture.workdir.join("b.txt").exists());

    // Answering one leaves the task waiting for the other.
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/approvals/{}", ids[0]),
        Some(json!({"approved": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let after_one =
        wait_for(&fixture.app, &id, |s| events_of(s, "approval_resolved").len() == 1).await;
    assert_eq!(after_one["task"]["status"], "waiting_approval");
    // An answer to the same request twice is refused.
    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/approvals/{}", ids[0]),
        Some(json!({"approved": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = api(
        &fixture.app,
        "POST",
        &format!("/api/tasks/{id}/approvals/{}", ids[1]),
        Some(json!({"approved": false})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let done = wait_for(&fixture.app, &id, |s| s["task"]["status"] == "completed").await;

    // One was allowed and one declined, and the log shows the helpers' course.
    let removed =
        [!fixture.workdir.join("a.txt").exists(), !fixture.workdir.join("b.txt").exists()];
    assert_eq!(removed.iter().filter(|r| **r).count(), 1, "{removed:?}");
    assert_eq!(events_of(&done, "helper_started").len(), 2);
    assert_eq!(events_of(&done, "helper_running").len(), 2);
    assert!(events_of(&done, "helper_step").iter().all(|e| e["name"] == "shell"));
    assert_eq!(events_of(&done, "helper_step_finished").len(), 2);
    let finished = events_of(&done, "helper_finished");
    assert_eq!(finished.len(), 2);
    assert!(finished.iter().all(|e| e["status"] == "completed" && e["report"] == "tidied"));
    // The header total covers the parent and both helpers: 2 parent turns + 4 helper turns.
    let total = done["task"]["cost_usd"].as_f64().expect("cost");
    assert!(total > 5.5 * 0.0014, "{total}");
    let helper_sum: f64 = finished.iter().filter_map(|e| e["cost_usd"].as_f64()).sum();
    assert!(total > helper_sum);
    // The helpers' transcripts are in the task directory next to the main one.
    let dir = fixture._temp.path().join("data").join("workspaces").join(&id).join("helpers");
    assert_eq!(fs::read_dir(dir).expect("helpers").count(), 2);
}

#[tokio::test]
async fn stopping_a_task_with_waiting_helpers_ends_them() {
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return delegate_two();
        }
        calls(vec![remove("a.txt")])
    })
    .await;
    let fixture = fixture(&server);
    fs::write(fixture.workdir.join("a.txt"), "a").expect("a");
    let (_, summary) = api(
        &fixture.app,
        "POST",
        "/api/tasks",
        Some(json!({"prompt": "Tidy", "workdir": fixture.workdir.display().to_string()})),
    )
    .await;
    let id = summary["id"].as_str().expect("id").to_owned();
    wait_for(&fixture.app, &id, |s| events_of(s, "approval_requested").len() == 2).await;

    let (status, _) = api(&fixture.app, "POST", &format!("/api/tasks/{id}/stop"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let stopped = wait_for(&fixture.app, &id, |s| s["task"]["status"] == "stopped").await;
    assert!(fixture.workdir.join("a.txt").exists(), "nothing was removed");
    let before = server.requests().len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(server.requests().len(), before, "no helper kept working");
    assert_eq!(events_of(&stopped, "helper_finished").len(), 0);
}
