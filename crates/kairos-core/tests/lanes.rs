//! The two lanes of the one loop, against the scripted Messages API: the desk is kept to small
//! work and never waits on the owner, both lanes send the same cached prefix, a desk session
//! is an append-only log, nothing waits in memory for an answer, and a session closes with a
//! handoff note.

use std::{
    fs,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

use kairos_core::{
    DataDirs,
    agent::{
        self, AgentEvent, ApprovalRequest, Asked, ConfirmReason, Decision, Host, Lane, Outcome,
        Resume, Settings, Task,
    },
    config::Config,
    prompt,
    session::{self, Session},
    testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use serde_json::{Value, json};

/// Parks every decision and question, the way the server does.
#[derive(Default)]
struct ParkingHost {
    parked: Mutex<Vec<String>>,
    started: Mutex<Vec<(String, String)>>,
    situation: Vec<String>,
}

impl Host for ParkingHost {
    fn event(&self, _event: AgentEvent<'_>) {}

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        let mut parked = self.parked.lock().unwrap_or_else(PoisonError::into_inner);
        parked.push(request.action.clone());
        Decision::Parked(parked.len() as u64 + 6)
    }

    async fn ask(&self, question: &str) -> Asked {
        self.parked.lock().unwrap_or_else(PoisonError::into_inner).push(question.to_owned());
        Asked::Parked(3)
    }

    fn situation(&self) -> Vec<String> {
        self.situation.clone()
    }

    fn start_job(&self, goal: &str, done_when: &str) -> Result<String, String> {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((goal.to_owned(), done_when.to_owned()));
        Ok("Job J-1 started.".to_owned())
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: PathBuf,
    dirs: DataDirs,
    settings: Settings,
    toolbox: Toolbox,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("data dirs");
    let mut settings = Settings::from_config(&Config::default());
    settings.effort = kairos_core::config::Effort::Low;
    let toolbox = Toolbox { jobs: true, ..testing::toolbox() };
    Fixture { _temp: temp, workdir, dirs, settings, toolbox }
}

fn client(server: &MockServer) -> Client {
    let options = ClientOptions {
        base_url: server.base_url.clone(),
        max_retries: 0,
        initial_backoff: std::time::Duration::ZERO,
    };
    Client::new("test-key", options).expect("client")
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn echo(id: &str) -> Value {
    tool(id, "shell", json!({"command": "echo desk"}))
}

async fn run(
    fixture: &Fixture,
    server: &MockServer,
    host: &ParkingHost,
    task: Task<'_>,
) -> agent::Report {
    agent::run(&client(server), &fixture.settings, &fixture.toolbox, host, &fixture.dirs, task)
        .await
        .expect("run")
}

fn desk<'a>(prompt: &'a str, fixture: &'a Fixture) -> Task<'a> {
    Task { lane: Lane::Desk, ..Task::new(prompt, &fixture.workdir) }
}

fn last_user_texts(body: &Value) -> Vec<String> {
    let messages = kairos_llm::testing::conversation(body);
    messages
        .last()
        .and_then(|m| m["content"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|b| b["text"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn the_desk_is_told_to_hand_off_after_eight_calls_and_ended_after_sixteen() {
    let first = fixture();
    let fixture = &first;
    let eight: Vec<Value> = (0..8).map(|n| echo(&format!("toolu_{n}"))).collect();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(eight, "tool_use")),
        MockReply::Stream(message_stream(vec![text("다 봤어요.")], "end_turn")),
        MockReply::Stream(message_stream(vec![text("보고는 없어요.")], "end_turn")),
    ])
    .await;
    let report = run(fixture, &server, &ParkingHost::default(), desk("폴더 봐줘", fixture)).await;
    // Only commands ran: the desk changed things, so it was asked for a report and gave none.
    assert!(matches!(report.outcome, Outcome::NeedsConfirmation { .. }), "{:?}", report.outcome);
    let requests = server.requests();
    let note = last_user_texts(&requests[1].body);
    assert!(note.iter().any(|t| t.starts_with("[Kairos] Desk limit: 8 tool calls")), "{note:?}");

    let second = self::fixture();
    let fixture = &second;
    let sixteen: Vec<Value> = (0..16).map(|n| echo(&format!("toolu_{n}"))).collect();
    let server =
        MockServer::start(vec![MockReply::Stream(message_stream(sixteen, "tool_use"))]).await;
    let report = run(fixture, &server, &ParkingHost::default(), desk("폴더 봐줘", fixture)).await;
    assert_eq!(
        report.outcome,
        Outcome::NeedsConfirmation { answer: String::new(), reason: ConfirmReason::DeskLimit }
    );
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn the_desk_uses_no_screen_and_waits_for_no_answer_but_hands_work_to_a_job() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                tool("toolu_1", "ask_user", json!({"question": "어느 폴더요?"})),
                tool("toolu_2", "ui_elements", json!({})),
                tool(
                    "toolu_3",
                    "start_job",
                    json!({"goal": "보고서 만들기", "done_when": "파일이 있다"}),
                ),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("어느 폴더 말씀이세요?")], "end_turn")),
    ])
    .await;
    let host = ParkingHost::default();
    let report = run(&fixture, &server, &host, desk("정리해줘", &fixture)).await;
    // On the desk a closing question is how it asks: the next message answers it.
    assert!(matches!(report.outcome, Outcome::Completed { .. }), "{:?}", report.outcome);
    assert!(host.parked.lock().expect("lock").is_empty(), "nothing parked on the desk");
    assert_eq!(
        host.started.lock().expect("lock").as_slice(),
        [("보고서 만들기".to_owned(), "파일이 있다".to_owned())]
    );
    let results = &kairos_llm::testing::conversation(&server.requests()[1].body)[2]["content"];
    assert!(results[0]["content"].as_str().expect("ask").contains("the desk does not wait"));
    assert!(
        results[1]["content"].as_str().expect("ui").contains("the screen is used only in a job")
    );
    assert_eq!(results[2]["content"], "Job J-1 started.");
}

#[tokio::test]
async fn in_a_job_questions_and_approvals_are_parked_and_the_call_returns_at_once() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(
            vec![
                tool(
                    "toolu_1",
                    "ask_user",
                    json!({"question": "한빛상사와 (주)한빛이 같은 회사인가요?"}),
                ),
                tool("toolu_2", "shell", json!({"command": "git push origin main"})),
                tool("toolu_3", "start_job", json!({"goal": "x", "done_when": "y"})),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(vec![text("기다릴게요.")], "end_turn")),
        MockReply::Stream(message_stream(vec![text("기다릴게요.")], "end_turn")),
    ])
    .await;
    let host = ParkingHost::default();
    run(&fixture, &server, &host, Task::new("보고서", &fixture.workdir)).await;
    let parked = host.parked.lock().expect("lock").clone();
    assert_eq!(parked.len(), 2, "{parked:?}");
    let results = &kairos_llm::testing::conversation(&server.requests()[1].body)[2]["content"];
    assert!(results[0]["content"].as_str().expect("ask").starts_with("Parked as Q-3"));
    let approval = results[1]["content"].as_str().expect("approval");
    assert!(approval.starts_with("Parked as D-8; not done."), "{approval}");
    assert!(approval.contains("Kairos runs this exact call once"), "{approval}");
    assert_eq!(results[1]["is_error"], true);
    // A job cannot open another job.
    assert!(results[2]["content"].as_str().expect("job").contains("only the desk"));
}

#[tokio::test]
async fn both_lanes_send_one_prefix_sorted_tools_and_the_frozen_prompt() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![text("네.")], "end_turn")),
        MockReply::Stream(message_stream(vec![text("네.")], "end_turn")),
    ])
    .await;
    run(&fixture, &server, &ParkingHost::default(), desk("안녕", &fixture)).await;
    run(&fixture, &server, &ParkingHost::default(), Task::new("안녕", &fixture.workdir)).await;
    let requests = server.requests();
    let (desk, job) = (&requests[0].body, &requests[1].body);
    assert_eq!(desk["tools"], job["tools"]);
    assert_eq!(desk["system"], job["system"]);
    assert_eq!(desk["system"][0]["text"], prompt::system_prompt().as_str());
    let names: Vec<&str> = desk["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().unwrap_or(""))
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
    assert!(names.contains(&"start_job") && names.contains(&"tell_job"));
    // The desk is cheap and never compacts; the job thinks harder and may compact.
    assert!(desk.get("context_management").is_none());
    assert!(job.get("context_management").is_some());
}

#[tokio::test]
async fn a_desk_session_is_an_append_only_log_with_a_pinned_opener_and_the_now_block() {
    let fixture = fixture();
    let path = fixture.dirs.root.join("sessions").join("1.jsonl");
    session::append(
        &path,
        &[
            session::Line::Header {
                n: 1,
                started_at: "t".to_owned(),
                model: "m".to_owned(),
                thread_from: 0,
            },
            session::Line::Message {
                message: kairos_llm::Message::user_text("[Kairos opener] Lane: desk."),
            },
        ],
    )
    .expect("opener");
    let server = MockServer::start(vec![
        MockReply::Stream(message_stream(vec![text("안녕하세요.")], "end_turn")),
        MockReply::Stream(message_stream(vec![text("세 시 반이에요.")], "end_turn")),
    ])
    .await;
    let host =
        ParkingHost { situation: vec!["Job lane: idle.".to_owned()], ..ParkingHost::default() };
    for words in ["안녕", "지금 몇 시야?"] {
        let loaded = Session::load(&path).expect("session");
        let task = Task {
            lane: Lane::Desk,
            session: Some(path.clone()),
            dir: Some(fixture.dirs.root.join("sessions").join("desk")),
            pin: Some((0, 0)),
            resume: Some(Resume {
                messages: loaded.messages,
                turns: 0,
                cost_usd: 0.0,
                started_at: None,
                follow_up: Some(words.to_owned()),
                follow_up_content: Vec::new(),
            }),
            ..Task::new(words, &fixture.workdir)
        };
        run(&fixture, &server, &host, task).await;
    }
    let session = Session::load(&path).expect("session");
    // Opener with the first words, the reply; the second words, the reply (now-blocks between).
    let users: Vec<&kairos_llm::Message> =
        session.messages.iter().filter(|m| m.role == kairos_llm::Role::User).collect();
    assert_eq!(users[0].content[1].as_text(), Some("안녕"));
    assert_eq!(users[1].content[0].as_text(), Some("지금 몇 시야?"));
    assert_eq!(session.requests.len(), 2);
    let hash = agent::sha256_hex(&prompt::system_prompt());
    assert!(session.requests.iter().all(|r| r.system_sha256 == hash));
    assert!(!path.parent().expect("dir").join("desk").join("transcript.json").exists());

    let requests = server.requests();
    let second = &requests[1].body;
    let pinned = &second["messages"][0]["content"][0]["cache_control"];
    assert_eq!(pinned["type"], "ephemeral", "{second}");
    let notes: Vec<String> = second["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|m| m["role"] == "system")
        .map(|m| m["content"].as_str().unwrap_or("").to_owned())
        .collect();
    assert!(
        notes.iter().all(|n| n.starts_with("[Kairos clock]") && n.ends_with("Job lane: idle."))
    );
    // Earlier turns are sent back as they were: the second request starts with the first.
    let first = &requests[0].body["messages"].as_array().expect("messages").clone();
    let mut first_without_pin = first[0].clone();
    first_without_pin["content"][0].as_object_mut().expect("block").remove("cache_control");
    let mut second_first = second["messages"][0].clone();
    second_first["content"][0].as_object_mut().expect("block").remove("cache_control");
    assert_eq!(first_without_pin, second_first);
}

#[tokio::test]
async fn a_session_closes_with_a_handoff_note_on_the_same_prefix() {
    let fixture = fixture();
    let server = MockServer::start(vec![MockReply::Stream(message_stream(
        vec![text("He drives 12가 3456.")],
        "end_turn",
    ))])
    .await;
    let messages = vec![
        kairos_llm::Message::user_text("[Kairos opener] Lane: desk.\n\n내 차 번호는 12가 3456이야"),
        kairos_llm::Message::assistant(vec![kairos_llm::Block::text("기억해 둘게요.")]),
    ];
    let (note, cost) = agent::handoff(
        &client(&server),
        &fixture.settings,
        &fixture.toolbox,
        &fixture.dirs,
        messages,
        Some((0, 0)),
    )
    .await
    .expect("handoff");
    assert_eq!(note, "He drives 12가 3456.");
    assert!(cost > 0.0);
    let body = &server.requests()[0].body;
    assert_eq!(body["system"][0]["text"], prompt::system_prompt().as_str());
    assert_eq!(last_user_texts(body), [prompt::HANDOFF_REQUEST]);
}
