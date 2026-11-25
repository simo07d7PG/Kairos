//! Honest completion and the clock note, against a scripted Messages API: a run is
//! "done" only when the model said so after changing things and the checks agree,
//! every stop reason is mapped, and each request knows today's date without
//! touching the frozen prefix.

use std::{fs, path::PathBuf, time::Duration};

use chrono::{DateTime, FixedOffset};
use kairos_core::{
    DataDirs,
    agent::{
        self, AgentEvent, ApprovalRequest, ConfirmReason, Host, MismatchKind, Outcome,
        ReportStatus, Settings, Task, Transcript,
    },
    clock::Clock,
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    models::{Catalog, EFFORT_LEVELS},
    testing::{MockReply, MockServer, message_stream},
};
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
    toolbox: Toolbox,
}

fn at(text: &str) -> Clock {
    Clock::Fixed(DateTime::<FixedOffset>::parse_from_rfc3339(text).expect("time"))
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("data dirs");
    let settings = Settings {
        model: "claude-opus-5-5".to_owned(),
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
    let toolbox = Toolbox { clock: at("2026-11-25T14:32:10+09:00"), ..testing::toolbox() };
    Fixture { _temp: temp, workdir, dirs, settings, toolbox }
}

fn client(server: &MockServer) -> Client {
    let options = ClientOptions {
        base_url: server.base_url.clone(),
        max_retries: 0,
        initial_backoff: Duration::ZERO,
    };
    Client::new("test-key", options).expect("client")
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn reply(blocks: Vec<Value>, stop: &str) -> MockReply {
    MockReply::Stream(message_stream(blocks, stop))
}

/// A shell call that changes nothing the report could contradict.
fn shell(id: &str) -> Value {
    tool_use(id, "shell", json!({"command": "echo hi"}))
}

fn report_call(id: &str, overrides: Value) -> Value {
    let mut input = json!({
        "status": "done",
        "did": "인사했어요.",
        "evidence": ["출력에 hi가 나왔어요"],
        "not_verified": [],
        "pending": [],
        "files": [],
    });
    for (key, value) in overrides.as_object().cloned().unwrap_or_default() {
        input[key] = value;
    }
    tool_use(id, "report", input)
}

async fn run_with(
    fixture: &Fixture,
    server: &MockServer,
    prompt: &str,
    resume: Option<agent::Resume>,
) -> agent::Report {
    agent::run(
        &client(server),
        &fixture.settings,
        &fixture.toolbox,
        &QuietHost,
        &fixture.dirs,
        Task { id: Some("honest"), resume, ..Task::new(prompt, &fixture.workdir) },
    )
    .await
    .expect("agent run")
}

async fn run(
    fixture: &Fixture,
    replies: Vec<MockReply>,
    prompt: &str,
) -> (MockServer, agent::Report) {
    let server = MockServer::start(replies).await;
    let report = run_with(fixture, &server, prompt, None).await;
    (server, report)
}

fn messages(request: &Value) -> Vec<Value> {
    request["messages"].as_array().cloned().unwrap_or_default()
}

fn is_note(message: &Value) -> bool {
    message["role"] == "system"
        || message["content"].as_array().is_some_and(|blocks| {
            blocks
                .iter()
                .any(|b| b["text"].as_str().is_some_and(|t| t.starts_with("[Kairos clock]")))
        })
}

// ----- honest completion -----

#[tokio::test]
async fn a_done_report_after_work_is_completed_and_kept() {
    let fixture = fixture();
    let (server, report) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![report_call("r1", json!({}))], "tool_use"),
            reply(vec![text("인사했어요.")], "end_turn"),
        ],
        "Say hi",
    )
    .await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "인사했어요.".to_owned() });
    let work = report.work.expect("the report is kept");
    assert_eq!(work.status, ReportStatus::Done);
    assert_eq!(work.evidence, ["출력에 hi가 나왔어요"]);
    assert!(work.mismatches.is_empty());
    assert_eq!(server.requests().len(), 3);
    // The tool is offered, and says the owner sees it as written.
    let tools = &server.requests()[0].body["tools"];
    let tool = tools
        .as_array()
        .expect("tools")
        .iter()
        .find(|t| t["name"] == "report")
        .expect("report tool");
    assert_eq!(
        tool["input_schema"]["required"],
        json!(["status", "did", "evidence", "not_verified", "pending"])
    );
    let result = &messages(&server.requests()[2].body)
        .into_iter()
        .rev()
        .find(|m| m["content"][0]["type"] == "tool_result")
        .expect("report result");
    assert!(result["content"][0]["content"].as_str().expect("text").starts_with("Report recorded"));
}

#[tokio::test]
async fn work_without_a_report_gets_one_nudge_then_needs_confirmation() {
    let fixture = fixture();
    let (server, report) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![text("끝!")], "end_turn"),
            reply(vec![text("정말 끝났어요.")], "end_turn"),
        ],
        "Say hi",
    )
    .await;
    assert_eq!(
        report.outcome,
        Outcome::NeedsConfirmation {
            answer: "정말 끝났어요.".to_owned(),
            reason: ConfirmReason::NoReport
        }
    );
    assert!(report.work.is_none());
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "one nudge, no more");
    let nudge =
        messages(&requests[2].body).into_iter().rev().find(|m| m["role"] == "user").expect("nudge");
    assert!(nudge["content"][0]["text"].as_str().expect("text").contains("call"));
    assert!(nudge["content"][0]["text"].as_str().expect("text").contains("`report`"));
}

#[tokio::test]
async fn the_nudge_can_be_answered_with_a_report() {
    let fixture = fixture();
    let (_, report) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![text("끝!")], "end_turn"),
            reply(vec![report_call("r1", json!({}))], "tool_use"),
            reply(vec![text("끝났어요.")], "end_turn"),
        ],
        "Say hi",
    )
    .await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }), "{:?}", report.outcome);
    assert!(report.work.is_some());
}

#[tokio::test]
async fn partial_and_blocked_reports_are_never_completed() {
    for (status, expect_partial) in [("partial", true), ("blocked", false)] {
        let fixture = fixture();
        let (_, report) = run(
            &fixture,
            vec![
                reply(vec![shell("t1")], "tool_use"),
                reply(
                    vec![report_call(
                        "r1",
                        json!({"status": status, "pending": ["다섯 번째 단계"], "not_verified": ["납기"]}),
                    )],
                    "tool_use",
                ),
                reply(vec![text("다 못 했어요.")], "end_turn"),
            ],
            "Five steps",
        )
        .await;
        let answer = "다 못 했어요.".to_owned();
        let expected =
            if expect_partial { Outcome::Partial { answer } } else { Outcome::Blocked { answer } };
        assert_eq!(report.outcome, expected);
        let work = report.work.expect("report");
        assert_eq!(work.pending, ["다섯 번째 단계"]);
        assert_eq!(work.not_verified, ["납기"]);
    }
}

#[tokio::test]
async fn a_done_report_naming_a_missing_file_needs_confirmation() {
    let fixture = fixture();
    fs::write(fixture.workdir.join("real.txt"), "x").expect("write");
    let (_, report) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![report_call("r1", json!({"files": ["real.txt", "ghost.txt"]}))], "tool_use"),
            reply(vec![text("파일을 만들었어요.")], "end_turn"),
        ],
        "Make files",
    )
    .await;
    assert!(
        matches!(
            report.outcome,
            Outcome::NeedsConfirmation { reason: ConfirmReason::Mismatch, .. }
        ),
        "{:?}",
        report.outcome
    );
    let work = report.work.expect("report");
    let missing: Vec<_> = work
        .mismatches
        .iter()
        .filter(|m| m.kind == MismatchKind::MissingFile)
        .map(|m| m.detail.as_str())
        .collect();
    assert_eq!(missing, ["ghost.txt"]);
}

#[tokio::test]
async fn done_with_pending_work_is_partial_and_an_unlisted_change_is_recorded() {
    let fixture = fixture();
    let create = tool_use(
        "e1",
        "str_replace_based_edit_tool",
        json!({"command": "create", "path": "made.txt", "file_text": "x"}),
    );
    let (_, report) = run(
        &fixture,
        vec![
            reply(vec![create], "tool_use"),
            reply(vec![report_call("r1", json!({"pending": ["두 건"]}))], "tool_use"),
            reply(vec![text("거의 다 했어요.")], "end_turn"),
        ],
        "Make a file",
    )
    .await;
    assert!(matches!(report.outcome, Outcome::Partial { .. }), "{:?}", report.outcome);
    let kinds: Vec<_> = report.work.expect("report").mismatches.iter().map(|m| m.kind).collect();
    assert_eq!(kinds, [MismatchKind::UnlistedChange, MismatchKind::PendingWithDone]);
}

#[tokio::test]
async fn done_with_something_unchecked_or_without_evidence_is_partial() {
    for (overrides, kind) in [
        (json!({"not_verified": ["납기는 확인 못 했어요"]}), MismatchKind::UnverifiedWithDone),
        (json!({"evidence": []}), MismatchKind::NoEvidence),
    ] {
        let fixture = fixture();
        let (_, report) = run(
            &fixture,
            vec![
                reply(vec![shell("t1")], "tool_use"),
                reply(vec![report_call("r1", overrides.clone())], "tool_use"),
                reply(vec![text("다 했어요.")], "end_turn"),
            ],
            "Go",
        )
        .await;
        assert_eq!(
            report.outcome,
            Outcome::Partial { answer: "다 했어요.".to_owned() },
            "{overrides}"
        );
        let work = report.work.expect("report");
        assert_eq!(work.status, ReportStatus::Done, "the claim is kept as made");
        assert!(work.mismatches.iter().any(|m| m.kind == kind), "{:?}", work.mismatches);
    }
}

#[tokio::test]
async fn a_done_report_followed_by_a_question_waits_for_the_owner() {
    let fixture = fixture();
    let (_, report) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![report_call("r1", json!({}))], "tool_use"),
            reply(vec![text("끝냈어요. 원본 파일도 지울까요?")], "end_turn"),
        ],
        "Go",
    )
    .await;
    assert_eq!(
        report.outcome,
        Outcome::NeedsConfirmation {
            answer: "끝냈어요. 원본 파일도 지울까요?".to_owned(),
            reason: ConfirmReason::Question
        }
    );
    assert!(report.work.is_some(), "the report stays attached");
}

#[tokio::test]
async fn a_report_goes_stale_when_more_is_changed_after_it() {
    let fixture = fixture();
    let (server, report) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![report_call("r1", json!({}))], "tool_use"),
            reply(vec![shell("t2")], "tool_use"),
            reply(vec![text("끝")], "end_turn"),
            reply(vec![text("끝")], "end_turn"),
        ],
        "Go",
    )
    .await;
    assert!(
        matches!(
            report.outcome,
            Outcome::NeedsConfirmation { reason: ConfirmReason::NoReport, .. }
        ),
        "{:?}",
        report.outcome
    );
    assert_eq!(server.requests().len(), 5);
}

#[tokio::test]
async fn an_invalid_report_is_answered_with_an_error_the_model_can_fix() {
    let fixture = fixture();
    let (server, report) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![report_call("r1", json!({"status": "finished"}))], "tool_use"),
            reply(vec![report_call("r2", json!({}))], "tool_use"),
            reply(vec![text("ok")], "end_turn"),
        ],
        "Go",
    )
    .await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }));
    let second = messages(&server.requests()[2].body);
    let error = second
        .iter()
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .find(|b| b["tool_use_id"] == "r1")
        .expect("result of the bad report");
    assert_eq!(error["is_error"], true);
}

#[tokio::test]
async fn a_chat_reply_or_a_read_needs_no_report() {
    let fixture = fixture();
    let (server, report) =
        run(&fixture, vec![reply(vec![text("안녕하세요.")], "end_turn")], "안녕").await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "안녕하세요.".to_owned() });
    assert_eq!(server.requests().len(), 1);

    fs::write(fixture.workdir.join("a.txt"), "x").expect("write");
    let view =
        tool_use("v1", "str_replace_based_edit_tool", json!({"command": "view", "path": "a.txt"}));
    let (server, report) = run(
        &fixture,
        vec![reply(vec![view], "tool_use"), reply(vec![text("a.txt에는 x가 있어요.")], "end_turn")],
        "read it",
    )
    .await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }));
    assert_eq!(server.requests().len(), 2, "no nudge after a read");
}

#[tokio::test]
async fn a_question_in_plain_text_is_not_completed() {
    let fixture = fixture();
    for question in ["정말 지울까요?", "Which one did you mean?", "어느 쪽으로 할까요."]
    {
        let (_, report) =
            run(&fixture, vec![reply(vec![text(question)], "end_turn")], "지워줘").await;
        assert!(
            matches!(
                report.outcome,
                Outcome::NeedsConfirmation { reason: ConfirmReason::Question, .. }
            ),
            "{question}: {:?}",
            report.outcome
        );
    }
}

#[tokio::test]
async fn every_other_stop_reason_needs_confirmation() {
    let fixture = fixture();
    let (_, report) = run(
        &fixture,
        vec![reply(vec![text("여기까지만")], "model_context_window_exceeded")],
        "long",
    )
    .await;
    assert_eq!(
        report.outcome,
        Outcome::NeedsConfirmation {
            answer: "여기까지만".to_owned(),
            reason: ConfirmReason::ContextWindow
        }
    );
    for stop in ["stop_sequence", "something_new", "tool_use"] {
        let (_, report) = run(&fixture, vec![reply(vec![text("멈춤")], stop)], "x").await;
        assert!(
            matches!(
                &report.outcome,
                Outcome::NeedsConfirmation { reason: ConfirmReason::EarlyStop { stop_reason }, .. } if stop_reason == stop
            ),
            "{stop}: {:?}",
            report.outcome
        );
    }
    let (_, report) = run(&fixture, vec![reply(vec![], "end_turn")], "x").await;
    assert!(matches!(
        report.outcome,
        Outcome::NeedsConfirmation { reason: ConfirmReason::Empty, .. }
    ));
    let (_, report) = run(&fixture, vec![reply(vec![text("no")], "refusal")], "x").await;
    assert!(matches!(report.outcome, Outcome::Refused { .. }));
}

#[tokio::test]
async fn the_outcome_survives_the_transcript_and_old_ones_still_load() {
    let fixture = fixture();
    let (_, report) =
        run(&fixture, vec![reply(vec![text("정말 지울까요?")], "end_turn")], "지워줘").await;
    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    assert_eq!(transcript.outcome, Some(report.outcome.clone()));
    let stored: Value = serde_json::from_str(
        &fs::read_to_string(report.task_dir.join(Transcript::FILE)).expect("file"),
    )
    .expect("json");
    assert_eq!(stored["outcome"]["kind"], "needs_confirmation");
    assert_eq!(stored["outcome"]["reason"]["kind"], "question");

    // A transcript written before these outcomes existed.
    let mut old = stored;
    old["outcome"] = json!({"kind": "completed", "answer": "Done"});
    fs::write(report.task_dir.join(Transcript::FILE), old.to_string()).expect("write");
    assert_eq!(
        Transcript::load(&report.task_dir).expect("loads").outcome,
        Some(Outcome::Completed { answer: "Done".to_owned() })
    );
}

// ----- the clock note -----

fn note_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        other => other.as_array().map_or_else(String::new, |blocks| {
            blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
        }),
    }
}

#[tokio::test]
async fn every_request_carries_the_time_after_the_cached_prefix() {
    let fixture = fixture();
    let (server, _) = run(
        &fixture,
        vec![
            reply(vec![shell("t1")], "tool_use"),
            reply(vec![report_call("r1", json!({}))], "tool_use"),
            reply(vec![text("ok")], "end_turn"),
        ],
        "Say hi",
    )
    .await;
    let requests = server.requests();
    let first = messages(&requests[0].body);
    assert_eq!(first.len(), 2, "the prompt, then the note");
    assert_eq!(first[1]["role"], "system");
    let note = note_text(&first[1]);
    assert!(
        note.starts_with(
            "[Kairos clock] Current local time: 2026-11-25 Wednesday 14:32 (UTC+09:00"
        ),
        "{note}"
    );
    // The system prompt has no date, and every later request extends the earlier one.
    let system = requests[0].body["system"][0]["text"].as_str().expect("system");
    assert!(!system.contains("2026"));
    for pair in requests.windows(2) {
        let (before, after) = (messages(&pair[0].body), messages(&pair[1].body));
        assert_eq!(&after[..before.len()], &before[..], "earlier messages never change");
        assert_eq!(pair[0].body["system"], pair[1].body["system"]);
        assert_eq!(pair[0].body["tools"], pair[1].body["tools"]);
    }
    // Within one minute the note is not repeated.
    let notes = messages(&requests[2].body).iter().filter(|m| m["role"] == "system").count();
    assert_eq!(notes, 1);
}

#[tokio::test]
async fn a_continued_conversation_sees_the_new_date_and_keeps_its_prefix() {
    let mut fixture = fixture();
    let (server, report) =
        run(&fixture, vec![reply(vec![text("안녕하세요.")], "end_turn")], "안녕").await;
    let system_before = server.requests()[0].body["system"].clone();

    // A week later the same conversation continues.
    fixture.toolbox.clock = at("2026-12-02T09:05:00+09:00");
    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    let resume = transcript.into_resume().with_follow_up("오늘 며칠이야?");
    let server = MockServer::start(vec![reply(vec![text("12월 2일이에요.")], "end_turn")]).await;
    let report = run_with(&fixture, &server, "안녕", Some(resume)).await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }));

    let request = &server.requests()[0].body;
    assert_eq!(request["system"], system_before, "the frozen prompt is reused as it was");
    let sent = messages(request);
    let notes: Vec<String> = sent.iter().filter(|m| m["role"] == "system").map(note_text).collect();
    assert_eq!(notes.len(), 2);
    assert!(notes[0].contains("2026-11-25 Wednesday 14:32"));
    assert!(notes[1].contains("2026-12-02 Wednesday 09:05"), "{}", notes[1]);
    assert_eq!(sent.last().expect("last")["role"], "system");
    let follow_up = &sent[sent.len() - 2];
    assert_eq!(follow_up["content"][0]["text"], "오늘 며칠이야?");
}

#[tokio::test]
async fn the_system_prompt_is_the_same_on_every_day() {
    let mut fixture = fixture();
    let mut systems = Vec::new();
    for day in ["2026-11-25T08:00:00+09:00", "2027-03-02T23:59:00-05:00"] {
        fixture.toolbox.clock = at(day);
        let (server, _) = run(&fixture, vec![reply(vec![text("안녕")], "end_turn")], "안녕").await;
        systems.push(server.requests()[0].body["system"].clone());
    }
    assert_eq!(systems[0], systems[1]);
}

#[tokio::test]
async fn a_model_without_system_messages_gets_the_note_in_the_user_message() {
    let mut fixture = fixture();
    fixture.settings.model = "claude-sonnet-5".to_owned();
    let (server, _) = run(&fixture, vec![reply(vec![text("안녕")], "end_turn")], "안녕").await;
    let sent = messages(&server.requests()[0].body);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["role"], "user");
    assert_eq!(sent[0]["content"][0]["text"], "안녕");
    assert!(sent[0]["content"][1]["text"].as_str().expect("note").starts_with("[Kairos clock]"));
    assert!(is_note(&sent[0]));
}

#[tokio::test]
async fn a_conversation_moved_to_a_model_without_system_messages_sends_none() {
    // Started on Opus 5.5, whose notes are system messages.
    let mut fixture = fixture();
    let (_, report) =
        run(&fixture, vec![reply(vec![text("안녕하세요.")], "end_turn")], "안녕").await;
    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    assert!(transcript.messages.iter().any(|m| m.role == kairos_llm::Role::System));

    // Continued a day later on a model that answers 400 to `role: "system"`.
    fixture.settings.model = "claude-sonnet-5".to_owned();
    fixture.toolbox.clock = at("2026-11-26T10:00:00+09:00");
    let resume = transcript.into_resume().with_follow_up("오늘 며칠이야?");
    let server = MockServer::start(vec![reply(vec![text("26일이에요.")], "end_turn")]).await;
    let report = run_with(&fixture, &server, "안녕", Some(resume)).await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }), "{:?}", report.outcome);
    let sent = messages(&server.requests()[0].body);
    assert!(sent.iter().all(|m| m["role"] != "system"), "{sent:?}");
    // Both notes still reach the model, as text in the user turns they followed.
    let all = sent.iter().map(note_text).collect::<Vec<_>>().join("\n");
    assert!(
        all.contains("2026-11-25 Wednesday 14:32") && all.contains("2026-11-26 Thursday 10:00")
    );
    // The stored conversation keeps the earlier note as it was written.
    let stored = Transcript::load(&report.task_dir).expect("transcript");
    assert_eq!(stored.messages[1].role, kairos_llm::Role::System);
}

#[tokio::test]
async fn rewinding_finds_the_owners_text_not_the_notes_or_the_nudge() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        reply(vec![shell("t1")], "tool_use"),
        reply(vec![text("끝")], "end_turn"),
        reply(vec![report_call("r1", json!({}))], "tool_use"),
        reply(vec![text("끝났어요")], "end_turn"),
    ])
    .await;
    let first = run_with(&fixture, &server, "Say hi", None).await;
    let transcript = Transcript::load(&first.task_dir).expect("transcript");
    let rewound = transcript.rewind_last_turn(None).expect("rewound");
    assert_eq!(rewound.text, "Say hi");
    assert!(rewound.first);
}

// ----- request shape per model -----

#[tokio::test]
async fn a_request_matches_the_model_table_for_every_model() {
    let catalog = Catalog::builtin();
    for id in catalog.offered() {
        let model = catalog.find(&id);
        for effort in [Effort::Low, Effort::Xhigh, Effort::Max] {
            let mut fixture = fixture();
            fixture.settings.model = id.clone();
            fixture.settings.effort = effort;
            let (server, report) =
                run(&fixture, vec![reply(vec![text("안녕")], "end_turn")], "안녕").await;
            assert!(matches!(report.outcome, Outcome::Completed { .. }), "{id}");
            let body = &server.requests()[0].body;
            let raw = body.to_string();
            assert!(!raw.contains("budget_tokens") && body.get("temperature").is_none(), "{id}");
            assert_eq!(body["thinking"]["type"], "adaptive", "{id}");
            let level = body["output_config"]["effort"].as_str().expect("effort");
            assert!(model.efforts.contains(&level), "{id} sent effort {level}");
            assert_eq!(model.effort_for(effort.as_str()), Some(level), "{id}");
            assert_eq!(body.get("fallbacks").is_some(), model.fallbacks, "{id}");
            assert_eq!(body.get("context_management").is_some(), model.compaction, "{id}");
            let sent = messages(body);
            assert_eq!(sent.iter().any(|m| m["role"] == "system"), model.system_messages, "{id}");
            // Only tools the model takes: no tool search type, no computer toolset.
            assert!(!raw.contains("computer_toolset_20260801"), "{id}");
            assert!(EFFORT_LEVELS.contains(&level));
        }
    }
}

#[tokio::test]
async fn a_model_the_builder_cannot_serve_is_refused_before_any_request() {
    let mut fixture = fixture();
    fixture.settings.model = "claude-haiku-4-5".to_owned();
    let server = MockServer::start(Vec::new()).await;
    let result = agent::run(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &QuietHost,
        &fixture.dirs,
        Task::new("hi", &fixture.workdir),
    )
    .await;
    assert!(matches!(result, Err(agent::AgentError::UnsupportedModel(_))), "{result:?}");
    assert!(server.requests().is_empty());
    assert!(!Catalog::builtin().offered().contains(&"claude-haiku-4-5".to_owned()));
}

#[tokio::test]
async fn the_4_6_models_never_get_xhigh() {
    for id in ["claude-opus-4-6", "claude-sonnet-4-6"] {
        let mut fixture = fixture();
        fixture.settings.model = id.to_owned();
        fixture.settings.effort = Effort::Xhigh;
        let (server, _) = run(&fixture, vec![reply(vec![text("안녕")], "end_turn")], "안녕").await;
        assert_eq!(server.requests()[0].body["output_config"]["effort"], "high", "{id}");
    }
}
