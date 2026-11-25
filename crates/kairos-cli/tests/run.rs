//! Runs the `kairos` binary against a scripted Messages API.

use std::{ffi::OsStr, fs, path::Path, process::Output};

use kairos_core::secrets;
use kairos_llm::testing::{MockReply, MockServer, message_stream};
use serde_json::json;

/// The credential store switch every run gets, so no test reads or spends the owner's stored key.
const STORE_SWITCH: &str = "1";

fn write_config(dir: &Path, base_url: &str) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    let data = dir.join("data").display().to_string().replace('\\', "\\\\");
    fs::write(
        &path,
        format!("[llm]\nbase_url = \"{base_url}\"\n\n[paths]\ndata_dir = \"{data}\"\n"),
    )
    .expect("config");
    path
}

async fn kairos(config: &Path, workdir: &Path, args: &[&str], api_key: Option<&str>) -> Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_kairos"));
    command.arg("--config").arg(config).arg("run").arg("--dir").arg(workdir).args(args);
    command.env_remove("ANTHROPIC_API_KEY").env_remove("KAIROS_LOG").env("NO_COLOR", "1");
    // Nor the owner's stored key, on a PC that has one.
    command.env(secrets::NO_STORE_ENV, STORE_SWITCH);
    if let Some(key) = api_key {
        command.env("ANTHROPIC_API_KEY", key);
    }
    command.stdin(std::process::Stdio::null()).output().await.expect("run kairos")
}

#[tokio::test]
async fn run_completes_a_task_and_reports() {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "text", "text": "파일을 만들겠습니다."}),
                json!({"type": "tool_use", "id": "toolu_1", "name": "str_replace_based_edit_tool",
                       "input": {"command": "create", "path": "report.md", "file_text": "# 보고서\n"}}),
            ],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "report.md를 만들었습니다."})], "end_turn"))])
    .await;
    let config = write_config(temp.path(), &server.base_url);

    let output =
        kairos(&config, &workdir, &["보고서", "파일을", "만들어줘"], Some("test-key")).await;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert_eq!(fs::read_to_string(workdir.join("report.md")).expect("file"), "# 보고서\n");
    for expected in [
        "파일을 만들겠습니다.",
        "▶ file create report.md",
        "✓ Created",
        "report.md를 만들었습니다.",
        "✓ Done",
        "3 turns",
    ] {
        assert!(stdout.contains(expected), "missing {expected:?} in:\n{stdout}");
    }
    assert!(!stdout.contains('\u{1b}'), "NO_COLOR output must not contain escape codes");

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].header("x-api-key"), Some("test-key"));
    // The first message opens with the environment, then carries the task as it was typed.
    let first = &requests[0].conversation()[0]["content"];
    assert!(first[0]["text"].as_str().expect("opener").starts_with("[Kairos opener] Lane: job."));
    let said =
        first.as_array().expect("blocks").iter().any(|b| b["text"] == "보고서 파일을 만들어줘");
    assert!(said, "{first}");
}

#[tokio::test]
async fn approvals_are_declined_without_a_terminal() {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    fs::write(workdir.join("keep.txt"), "x").expect("write");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![json!({"type": "tool_use", "id": "toolu_1", "name": "shell", "input": {"command": "rm keep.txt"}})],
            "tool_use",
        )),
        kairos_llm::testing::report_reply(),
        MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "Not deleted."})], "end_turn"))])
    .await;
    let config = write_config(temp.path(), &server.base_url);

    let output = kairos(&config, &workdir, &["delete keep.txt"], Some("test-key")).await;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("Approval needed (delete)"), "{stdout}");
    assert!(stdout.contains("declined: no terminal"), "{stdout}");
    assert!(workdir.join("keep.txt").exists());
}

#[tokio::test]
async fn missing_api_key_is_a_clear_error() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config = write_config(temp.path(), "http://127.0.0.1:9");
    let output = kairos(&config, temp.path(), &["anything"], None).await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no API key found") && stderr.contains("ANTHROPIC_API_KEY"),
        "{stderr}"
    );
    // `kairos auth set` is named only where the program can use the store. With the switch on
    // it cannot, so on Windows too the hint is the environment variable alone.
    let store = secrets::store_supported_with(Some(OsStr::new(STORE_SWITCH)));
    assert_eq!(stderr.contains("kairos auth set"), store, "{stderr}");
}
