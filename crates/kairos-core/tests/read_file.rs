//! The `read_file` tool inside the agent loop, against a scripted Messages API: the model asks
//! for a document and gets what it can use, in a form its model accepts.

use std::{fs, path::PathBuf, time::Duration};

use kairos_core::{
    DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Host, Settings, Task},
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_tools::fixtures::{self, Cell, PdfFont};
use serde_json::{Value, json};

struct QuietHost;

impl Host for QuietHost {
    fn event(&self, _event: AgentEvent<'_>) {}

    async fn approve(&self, _request: &ApprovalRequest) -> bool {
        true
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: PathBuf,
    dirs: DataDirs,
    settings: Settings,
}

fn fixture(model: &str) -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("data dirs");
    let settings = Settings {
        model: model.to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        max_turns: 10,
        refusal_fallback: true,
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
        memory_approval: MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    };
    Fixture { _temp: temp, workdir, dirs, settings }
}

fn reply(blocks: Vec<Value>, stop: &str) -> MockReply {
    MockReply::Stream(message_stream(blocks, stop))
}

fn read_call(input: Value) -> MockReply {
    reply(
        vec![json!({"type": "tool_use", "id": "toolu_read", "name": "read_file", "input": input})],
        "tool_use",
    )
}

/// Runs a task whose model reads one file, then answers; returns the tool result it was given.
async fn read_through_the_loop(fixture: &Fixture, input: Value) -> Value {
    let server = MockServer::start(vec![
        read_call(input),
        reply(vec![json!({"type": "text", "text": "읽었어요."})], "end_turn"),
    ])
    .await;
    let client = Client::new(
        "test-key",
        ClientOptions {
            base_url: server.base_url.clone(),
            max_retries: 0,
            initial_backoff: Duration::ZERO,
        },
    )
    .expect("client");
    agent::run(
        &client,
        &fixture.settings,
        &Toolbox::default(),
        &QuietHost,
        &fixture.dirs,
        Task::new("파일을 읽어줘", &fixture.workdir),
    )
    .await
    .expect("agent run");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "the file is read in one turn, then the model answers");
    // The tool is offered with its schema.
    let tool = requests[0].body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|t| t["name"] == "read_file")
        .expect("read_file is offered")
        .clone();
    assert_eq!(tool["input_schema"]["required"], json!(["path"]));
    let last = requests[1].conversation().pop().expect("last message");
    last["content"][0].clone()
}

#[tokio::test]
async fn a_cp949_csv_with_a_korean_name_arrives_as_text() {
    let fixture = fixture("claude-opus-5-5");
    fs::write(
        fixture.workdir.join("거래처_매출.csv"),
        fixtures::cp949("거래처,금액\n(주)한빛,120000\n"),
    )
    .expect("write");
    let result = read_through_the_loop(&fixture, json!({"path": "거래처_매출.csv"})).await;
    assert_eq!(result["type"], "tool_result");
    let content = result["content"].as_str().expect("text content");
    assert!(content.contains("CP949") && content.contains("(주)한빛,120000"), "{content}");
    assert!(result.get("is_error").is_none());
}

#[tokio::test]
async fn xlsx_and_docx_arrive_as_text() {
    let fixture = fixture("claude-opus-5-5");
    let xlsx = fixtures::xlsx(&[(
        "11월",
        vec![
            vec![Cell::Text("거래처"), Cell::Text("금액")],
            vec![Cell::Text("한빛상사"), Cell::Number(35000.0)],
        ],
    )]);
    fs::write(fixture.workdir.join("11월_정산.xlsx"), xlsx).expect("write");
    let result = read_through_the_loop(&fixture, json!({"path": "11월_정산.xlsx"})).await;
    assert!(result["content"].as_str().expect("text").contains("한빛상사\t35000"), "{result}");

    let fixture = self::fixture("claude-opus-5-5");
    fs::write(fixture.workdir.join("계약서.docx"), fixtures::docx(&["제9조 (자동갱신)"]))
        .expect("write");
    let result = read_through_the_loop(&fixture, json!({"path": "계약서.docx"})).await;
    assert!(result["content"].as_str().expect("text").contains("제9조 (자동갱신)"));
}

#[tokio::test]
async fn a_pdf_is_a_document_block_inside_the_tool_result() {
    let fixture = fixture("claude-opus-5-5");
    let pages: Vec<Vec<String>> = (1..=14).map(|n| vec![format!("Clause {n}")]).collect();
    fs::write(fixture.workdir.join("계약서.pdf"), fixtures::pdf(&pages, PdfFont::Latin))
        .expect("write");
    let result = read_through_the_loop(&fixture, json!({"path": "계약서.pdf", "pages": "7"})).await;
    let blocks = result["content"].as_array().expect("blocks");
    assert_eq!(blocks[0]["type"], "text");
    assert!(blocks[0]["text"].as_str().expect("note").contains("14 pages"));
    assert_eq!(blocks[1]["type"], "document");
    assert_eq!(blocks[1]["source"]["media_type"], "application/pdf");
}

#[tokio::test]
async fn a_model_without_document_blocks_gets_the_extracted_text() {
    // A model nobody described gets the plainest request, and no document blocks.
    let fixture = fixture("claude-future-9");
    let pages = vec![vec!["Auto renewal in 30 days".to_owned()]];
    fs::write(fixture.workdir.join("c.pdf"), fixtures::pdf(&pages, PdfFont::Latin)).expect("write");
    let result = read_through_the_loop(&fixture, json!({"path": "c.pdf"})).await;
    let content = result["content"].as_str().expect("text only");
    assert!(content.contains("Auto renewal in 30 days"), "{content}");
}

#[tokio::test]
async fn a_binary_hwp_is_an_error_the_model_must_pass_on() {
    let fixture = fixture("claude-opus-5-5");
    fs::write(fixture.workdir.join("사업계획서.hwp"), fixtures::hwp_stub()).expect("write");
    let result = read_through_the_loop(&fixture, json!({"path": "사업계획서.hwp"})).await;
    assert_eq!(result["is_error"], true);
    let content = result["content"].as_str().expect("text");
    assert!(content.contains("Cannot read this format") && content.contains(".hwp"), "{content}");
}

#[tokio::test]
async fn the_editor_points_to_read_file_for_documents() {
    let fixture = fixture("claude-opus-5-5");
    fs::write(fixture.workdir.join("거래처.csv"), fixtures::cp949("가나다\n")).expect("write");
    let server = MockServer::start(vec![
        reply(
            vec![json!({"type": "tool_use", "id": "t1", "name": "str_replace_based_edit_tool",
                "input": {"command": "view", "path": "거래처.csv"}})],
            "tool_use",
        ),
        reply(vec![json!({"type": "text", "text": "알겠어요."})], "end_turn"),
    ])
    .await;
    let client = Client::new(
        "k",
        ClientOptions {
            base_url: server.base_url.clone(),
            max_retries: 0,
            initial_backoff: Duration::ZERO,
        },
    )
    .expect("client");
    agent::run(
        &client,
        &fixture.settings,
        &Toolbox::default(),
        &QuietHost,
        &fixture.dirs,
        Task::new("보여줘", &fixture.workdir),
    )
    .await
    .expect("run");
    let last = server.requests()[1].conversation().pop().expect("message");
    let content = last["content"][0]["content"].as_str().expect("text").to_owned();
    assert!(content.contains("read_file"), "{content}");
}

#[tokio::test]
async fn documents_past_the_budget_of_a_run_come_as_text() {
    let fixture = fixture("claude-opus-5-5");
    let page = || vec![vec!["Clause one".to_owned()]];
    // Each file is under the limit for one document; together they are over what one run holds.
    for name in ["a.pdf", "b.pdf"] {
        let pdf = fixtures::pdf_padded(&page(), PdfFont::Latin, 9_000_000);
        fs::write(fixture.workdir.join(name), pdf).expect("write");
    }
    let server = MockServer::start(vec![
        read_call(json!({"path": "a.pdf"})),
        read_call(json!({"path": "b.pdf"})),
        reply(vec![json!({"type": "text", "text": "읽었어요."})], "end_turn"),
    ])
    .await;
    let client = Client::new(
        "k",
        ClientOptions {
            base_url: server.base_url.clone(),
            max_retries: 0,
            initial_backoff: Duration::ZERO,
        },
    )
    .expect("client");
    agent::run(
        &client,
        &fixture.settings,
        &Toolbox::default(),
        &QuietHost,
        &fixture.dirs,
        Task::new("둘 다 읽어줘", &fixture.workdir),
    )
    .await
    .expect("run");
    let requests = server.requests();
    let result = |request: usize| {
        requests[request].conversation().pop().expect("message")["content"][0].clone()
    };
    assert_eq!(result(1)["content"][1]["type"], "document", "the first one fits");
    let second = result(2);
    let content = second["content"].as_str().expect("the second comes as text");
    assert!(
        content.contains("already holds 8 MB of documents") && content.contains("Clause one"),
        "{content}"
    );
}
