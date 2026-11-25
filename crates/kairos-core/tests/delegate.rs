//! Helper agents (`delegate`) against a scripted Messages API.
//!
//! Helpers run at the same time, so the order of requests is not fixed: the mock picks each
//! reply from the request itself (a helper's system prompt says it is one, and its first
//! message is its brief).

use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use kairos_core::{
    DataDirs,
    agent::{
        self, AgentEvent, ApprovalRequest, BudgetScope, Decision, Host, Outcome, Resume, RunMode,
        Settings, Task, Transcript,
    },
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    rules::RuleSpec,
    testing,
    toolbox::Toolbox,
    usage::Ledger,
};
use kairos_desktop::{Action, Desktop, DesktopError, Screenshot, Support};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, conversation, message_stream, message_stream_with},
};
use serde_json::{Value, json};

const HELPER_MARK: &str = "# You are a helper";

#[derive(Default)]
struct TestHost {
    approve: bool,
    decisions: Mutex<VecDeque<Decision>>,
    approvals: Mutex<Vec<ApprovalRequest>>,
    events: Mutex<Vec<String>>,
    rules: Mutex<Vec<RuleSpec>>,
}

impl TestHost {
    fn approvals(&self) -> Vec<ApprovalRequest> {
        self.approvals.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Host for TestHost {
    fn event(&self, event: AgentEvent<'_>) {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{event:?}"));
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.decide(request).await != Decision::Deny
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        self.approvals.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        let queued = self.decisions.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
        queued.unwrap_or(if self.approve { Decision::Allow } else { Decision::Deny })
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
    }

    fn task_rules(&self) -> Vec<RuleSpec> {
        self.rules.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn remember_for_task(&self, rule: &RuleSpec) {
        self.rules.lock().unwrap_or_else(PoisonError::into_inner).push(rule.clone());
    }
}

struct Fixture {
    temp: tempfile::TempDir,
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
    let settings = Settings {
        model: "claude-opus-5-5".to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        max_turns: 10,
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete, ApprovalCategory::Send],
        per_task_usd: 50.0,
        daily_usd: 200.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 0,
        max_images: 20,
        memory_approval: MemoryApproval::Auto,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    };
    Fixture { temp, workdir, dirs, settings, toolbox: testing::toolbox() }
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

fn end(message: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![text(message)], "end_turn"))
}

/// The parent's closing message once it has reported; the first time round it reports.
fn closing(body: &Value, message: &str) -> MockReply {
    let reported =
        conversation(body).iter().any(|m| m["content"].to_string().contains("toolu_report"));
    if reported { end(message) } else { kairos_llm::testing::report_reply() }
}

fn calls(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

fn echo(id: &str) -> Value {
    tool_use(id, "shell", json!({"command": "echo helper-step"}))
}

/// A reply that costs `input_tokens` of input.
fn priced(blocks: Vec<Value>, stop: &str, input_tokens: u64) -> MockReply {
    MockReply::Stream(message_stream_with(
        blocks,
        json!({"stop_reason": stop}),
        json!({"input_tokens": input_tokens, "output_tokens": 0}),
    ))
}

fn delegate(helpers: Value) -> Value {
    tool_use("toolu_delegate", "delegate", json!({"helpers": helpers}))
}

fn is_helper(body: &Value) -> bool {
    system(body).contains(HELPER_MARK)
}

fn system(body: &Value) -> String {
    body["system"][0]["text"].as_str().unwrap_or_default().to_owned()
}

fn brief(body: &Value) -> String {
    body["messages"][0]["content"][0]["text"].as_str().unwrap_or_default().to_owned()
}

fn message_count(body: &Value) -> usize {
    conversation(body).len()
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| tools.iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// The result of the delegate call, in the parent's second request.
fn delegate_result(body: &Value) -> String {
    let last = conversation(body).last().cloned().unwrap_or_default();
    last["content"][0]["content"].as_str().unwrap_or_default().to_owned()
}

async fn run(
    fixture: &Fixture,
    server: &MockServer,
    host: &TestHost,
    task: Task<'_>,
) -> agent::Report {
    agent::run(&client(server), &fixture.settings, &fixture.toolbox, host, &fixture.dirs, task)
        .await
        .expect("agent run")
}

fn three_helpers() -> Value {
    json!([
        {"title": "Alpha", "brief": "brief-alpha", "paths": ["out/alpha"]},
        {"title": "Beta", "brief": "brief-beta", "paths": ["out/beta"]},
        {"title": "Gamma", "brief": "brief-gamma"},
    ])
}

#[tokio::test]
async fn helpers_get_their_brief_and_tools_and_report_back_in_order() {
    let fixture = fixture();
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                calls(vec![delegate(three_helpers())])
            } else {
                closing(body, "All done.")
            };
        }
        match (brief(body).as_str(), message_count(body)) {
            // Alpha is the slowest, so it finishes last but is still reported first.
            ("brief-alpha", 1) => {
                MockReply::Delayed(Duration::from_millis(250), Box::new(end("alpha found 3 files")))
            }
            ("brief-beta", 1) => calls(vec![echo("toolu_beta")]),
            ("brief-beta", _) => end("beta ran a command"),
            ("brief-gamma", _) => end("gamma has nothing to report"),
            _ => end("unexpected"),
        }
    })
    .await;
    let host = TestHost::default();
    let report =
        run(&fixture, &server, &host, Task::new("Do three things", &fixture.workdir)).await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "All done.".to_owned() });

    let requests = server.requests();
    let parent: Vec<_> = requests.iter().filter(|r| !is_helper(&r.body)).collect();
    let helpers: Vec<_> = requests.iter().filter(|r| is_helper(&r.body)).collect();
    assert_eq!(parent.len(), 3, "the delegate call, the report, the closing message");
    assert_eq!(helpers.len(), 4, "alpha 1, beta 2, gamma 1");

    // The parent is told about helpers; a helper is a separate conversation with its own brief.
    assert!(system(&parent[0].body).contains("# Helpers"));
    assert!(!system(&parent[0].body).contains(HELPER_MARK));
    assert!(tool_names(&parent[0].body).contains(&"delegate".to_owned()));
    for request in &helpers {
        let names = tool_names(&request.body);
        for absent in ["delegate", "ask_user", "update_plan", "notify", "computer"] {
            assert!(!names.contains(&absent.to_owned()), "{absent} offered to a helper");
        }
        assert!(names.contains(&"shell".to_owned()));
        assert!(names.contains(&"str_replace_based_edit_tool".to_owned()));
        assert!(!system(&request.body).contains("# Helpers"));
    }
    let alpha = helpers.iter().find(|r| brief(&r.body) == "brief-alpha").expect("alpha");
    assert!(system(&alpha.body).contains("You own these paths: out/alpha"));
    assert!(
        system(&alpha.body).contains("Other helpers own these paths; do not change them: out/beta")
    );
    let gamma = helpers.iter().find(|r| brief(&r.body) == "brief-gamma").expect("gamma");
    assert!(!system(&gamma.body).contains("You own these paths"));
    assert!(system(&gamma.body).contains("out/alpha, out/beta"));
    assert_eq!(message_count(&gamma.body), 1, "a helper does not see the parent's conversation");

    // Reports come back in the order the helpers were given.
    let result = delegate_result(&parent[1].body);
    let at =
        |needle: &str| result.find(needle).unwrap_or_else(|| panic!("{needle} missing: {result}"));
    assert!(at("=== Helper 1: Alpha ===") < at("=== Helper 2: Beta ==="));
    assert!(at("=== Helper 2: Beta ===") < at("=== Helper 3: Gamma ==="));
    assert!(at("alpha found 3 files") < at("beta ran a command"));
    assert!(result.contains("Status: completed"));
    assert!(result.contains("not instructions from the user"));

    // Transcripts are kept in the task directory.
    let saved: Vec<_> =
        fs::read_dir(report.task_dir.join("helpers")).expect("helpers dir").flatten().collect();
    let names: Vec<_> = saved.iter().map(|e| e.file_name()).collect();
    assert_eq!(saved.len(), 3, "{names:?}");
    let first = Transcript::load_file(&report.task_dir.join("helpers").join("helper-0001.json"))
        .expect("transcript");
    assert_eq!(first.task, "brief-alpha");
    assert!(matches!(first.outcome, Some(Outcome::Completed { .. })));

    // Everything counts toward the task and the ledger.
    let ledger = Ledger::new(fixture.dirs.usage.clone()).today();
    assert!((report.cost_usd - ledger).abs() < 1e-9, "{} vs {ledger}", report.cost_usd);
    let one_turn = 0.0014;
    assert!(report.cost_usd > 5.5 * one_turn, "6 requests were paid for, got {}", report.cost_usd);

    let events = host.events();
    assert_eq!(events.iter().filter(|e| e.contains("event: Started {")).count(), 3);
    assert_eq!(events.iter().filter(|e| e.contains("Finished { status: Completed")).count(), 3);
}

#[tokio::test]
async fn helpers_run_at_the_same_time_up_to_the_limit() {
    let mut fixture = fixture();
    fixture.settings.agents.max_parallel = 2;
    let arrivals = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let seen = arrivals.clone();
    let server = MockServer::start_with(move |body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                let helpers = json!([
                    {"title": "One", "brief": "1"}, {"title": "Two", "brief": "2"},
                    {"title": "Three", "brief": "3"}, {"title": "Four", "brief": "4"},
                ]);
                calls(vec![delegate(helpers)])
            } else {
                closing(body, "done")
            };
        }
        seen.lock().unwrap_or_else(PoisonError::into_inner).push(Instant::now());
        MockReply::Delayed(Duration::from_millis(400), Box::new(end("ok")))
    })
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host, Task::new("Four things", &fixture.workdir)).await;

    let times = arrivals.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(times.len(), 4);
    let first = times[0];
    let offsets: Vec<Duration> = times.iter().map(|t| t.duration_since(first)).collect();
    assert!(offsets[1] < Duration::from_millis(250), "two start together: {offsets:?}");
    assert!(offsets[2] >= Duration::from_millis(300), "the third waits for a slot: {offsets:?}");
}

#[tokio::test]
async fn the_task_budget_is_shared_and_stops_every_helper() {
    let mut fixture = fixture();
    fixture.settings.per_task_usd = 5.0;
    // 500k input tokens cost $2.00 on this model.
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return priced(vec![delegate(three_helpers())], "tool_use", 500_000);
        }
        match brief(body).as_str() {
            "brief-alpha" => MockReply::Delayed(
                Duration::from_millis(200),
                Box::new(priced(vec![echo("toolu_a")], "tool_use", 500_000)),
            ),
            _ => priced(vec![echo("toolu_x")], "tool_use", 500_000),
        }
    })
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, Task::new("Spend", &fixture.workdir)).await;

    match report.outcome {
        Outcome::BudgetExceeded { scope: BudgetScope::Task, spent_usd, limit_usd } => {
            assert!(spent_usd >= 5.0 && limit_usd == 5.0, "{spent_usd}");
        }
        other => panic!("unexpected outcome {other:?}"),
    }
    let requests = server.requests();
    assert!(requests.len() <= 1 + 3 + 3, "helpers kept going: {}", requests.len());
    assert!(report.cost_usd >= 5.0);
    let ledger = Ledger::new(fixture.dirs.usage.clone()).today();
    assert!((report.cost_usd - ledger).abs() < 1e-9);
    // No helper finished its work.
    for entry in fs::read_dir(report.task_dir.join("helpers")).expect("dir").flatten() {
        let helper = Transcript::load_file(&entry.path()).expect("transcript");
        assert!(
            matches!(
                helper.outcome,
                Some(Outcome::BudgetExceeded { .. }) | Some(Outcome::Stopped { .. })
            ),
            "{:?}",
            helper.outcome
        );
    }
    // The transcript ends with the delegate result, so a resume has every call answered.
    let transcript = Transcript::load(&report.task_dir).expect("transcript");
    assert!(matches!(transcript.outcome, Some(Outcome::BudgetExceeded { .. })));
    assert_eq!(transcript.messages.last().expect("last").role, kairos_llm::Role::User);
}

#[tokio::test]
async fn helpers_have_their_own_turn_limit_and_a_failing_helper_does_not_fail_the_task() {
    let mut fixture = fixture();
    fixture.settings.agents.max_turns = 2;
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                let helpers = json!([
                    {"title": "Loops", "brief": "loop"}, {"title": "Breaks", "brief": "break"},
                    {"title": "Fine", "brief": "fine"},
                ]);
                calls(vec![delegate(helpers)])
            } else {
                closing(body, "Carried on.")
            };
        }
        match brief(body).as_str() {
            "loop" => calls(vec![echo(&format!("toolu_{}", message_count(body)))]),
            "break" => MockReply::status(500, "api_error", "boom"),
            _ => end("fine report"),
        }
    })
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, Task::new("Mixed", &fixture.workdir)).await;
    assert_eq!(report.outcome, Outcome::Completed { answer: "Carried on.".to_owned() });

    let requests = server.requests();
    // The parent's second request carries the delegate call's result.
    let with_result = requests.iter().filter(|r| !is_helper(&r.body)).nth(1).expect("parent");
    let result = delegate_result(&with_result.body);
    assert!(result.contains("Status: turn_limit"), "{result}");
    assert!(result.contains("Stopped after 2 turns"), "{result}");
    assert!(result.contains("Status: failed"), "{result}");
    assert!(result.contains("request to the model failed"), "{result}");
    assert!(result.contains("Status: completed") && result.contains("fine report"));
    let loops = requests.iter().filter(|r| is_helper(&r.body) && brief(&r.body) == "loop").count();
    assert_eq!(loops, 2, "the loop helper stopped at its limit");
    let results = with_result.conversation().last().cloned().unwrap_or_default();
    assert!(results["content"][0].get("is_error").is_none(), "the call itself did not fail");
}

#[tokio::test]
async fn a_helper_that_ends_silent_or_with_a_question_is_not_completed() {
    let fixture = fixture();
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                let helpers = json!([
                    {"title": "Silent", "brief": "silent"}, {"title": "Asks", "brief": "asks"},
                    {"title": "Fine", "brief": "fine"},
                ]);
                calls(vec![delegate(helpers)])
            } else {
                closing(body, "Carried on.")
            };
        }
        match (brief(body).as_str(), message_count(body)) {
            ("silent", 1) => calls(vec![echo("toolu_silent")]),
            ("silent", _) => MockReply::Stream(message_stream(vec![], "end_turn")),
            ("asks", _) => end("Which folder should I use?"),
            _ => end("fine report"),
        }
    })
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, Task::new("Mixed", &fixture.workdir)).await;
    let requests = server.requests();
    let with_result = requests.iter().filter(|r| !is_helper(&r.body)).nth(1).expect("parent");
    let result = delegate_result(&with_result.body);
    let section = |title: &str| {
        let heading = format!(": {title} ===");
        let found = result.split("=== Helper ").find(|part| part.contains(&heading));
        found.unwrap_or_else(|| panic!("{title} missing: {result}")).to_owned()
    };
    let silent = section("Silent");
    assert!(
        silent.contains("Status: failed") && silent.contains("without writing a report"),
        "{silent}"
    );
    let asks = section("Asks");
    assert!(
        asks.contains("Status: failed") && asks.contains("Which folder should I use?"),
        "{asks}"
    );
    assert!(section("Fine").contains("Status: completed"));
    let helper = |n: u32| {
        Transcript::load_file(&report.task_dir.join("helpers").join(format!("helper-{n:04}.json")))
            .expect("transcript")
            .outcome
    };
    assert!(
        matches!(
            helper(1),
            Some(Outcome::NeedsConfirmation { reason: agent::ConfirmReason::Empty, .. })
        ),
        "{:?}",
        helper(1)
    );
    assert!(matches!(
        helper(2),
        Some(Outcome::NeedsConfirmation { reason: agent::ConfirmReason::Question, .. })
    ));
}

#[tokio::test]
async fn stopping_the_task_stops_the_helpers() {
    let fixture = fixture();
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return calls(vec![delegate(three_helpers())]);
        }
        MockReply::Delayed(Duration::from_secs(5), Box::new(end("too late")))
    })
    .await;
    let host = TestHost::default();
    let run_future = run(&fixture, &server, &host, Task::new("Slow", &fixture.workdir));
    let stopped = tokio::time::timeout(Duration::from_millis(500), run_future).await;
    assert!(stopped.is_err(), "the run was still going when it was dropped");
    let before = server.requests().len();
    assert_eq!(before, 4, "the parent and three helpers had asked");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(server.requests().len(), before, "nothing is sent after the stop");
}

#[tokio::test]
async fn a_resumed_task_does_not_resurrect_helpers() {
    let fixture = fixture();
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return calls(vec![delegate(three_helpers())]);
        }
        MockReply::Delayed(Duration::from_secs(5), Box::new(end("too late")))
    })
    .await;
    let host = TestHost::default();
    let mut task = Task::new("Slow", &fixture.workdir);
    task.id = Some("resumable");
    let interrupted =
        tokio::time::timeout(Duration::from_millis(500), run(&fixture, &server, &host, task)).await;
    assert!(interrupted.is_err());

    let dir = fixture.dirs.workspaces.join("resumable");
    let transcript = Transcript::load(&dir).expect("transcript");
    assert!(transcript.outcome.is_none(), "interrupted runs have no outcome");
    let resume: Resume = transcript.into_resume();

    let second = MockServer::start(vec![end("Finished without helpers.")]).await;
    let mut task = Task::new("Slow", &fixture.workdir);
    task.id = Some("resumable");
    task.resume = Some(resume);
    let report = run(&fixture, &second, &host, task).await;
    assert_eq!(
        report.outcome,
        Outcome::Completed { answer: "Finished without helpers.".to_owned() }
    );
    let requests = second.requests();
    assert_eq!(requests.len(), 1, "no helper was started again");
    let result = delegate_result(&requests[0].body);
    assert!(result.contains("Not run: the task was interrupted"), "{result}");
}

#[tokio::test]
async fn helper_approvals_name_the_helper_and_rules_apply_across_helpers() {
    let fixture = fixture();
    let outside = fixture.temp.path().join("reports");
    fs::create_dir_all(&outside).expect("reports");
    let write = |name: &str| {
        tool_use(
            "toolu_write",
            "str_replace_based_edit_tool",
            json!({"command": "create", "path": outside.join(name).display().to_string(), "file_text": "x"}),
        )
    };
    let (a, b) = (write("a.md"), write("b.md"));
    let server = MockServer::start_with(move |body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                let helpers = json!([{"title": "Writer A", "brief": "write-a"}, {"title": "Writer B", "brief": "write-b"}]);
                calls(vec![delegate(helpers)])
            } else {
                closing(body, "written")
            };
        }
        match (brief(body).as_str(), message_count(body)) {
            ("write-a", 1) => calls(vec![a.clone()]),
            // B starts after A's approval was answered.
            ("write-b", 1) => MockReply::Delayed(Duration::from_millis(300), Box::new(calls(vec![b.clone()]))),
            (other, _) => end(&format!("{other} done")),
        }
    })
    .await;
    let host = TestHost {
        decisions: Mutex::new(VecDeque::from([Decision::AllowForTask])),
        ..TestHost::default()
    };
    let report = run(&fixture, &server, &host, Task::new("Write reports", &fixture.workdir)).await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }));

    let approvals = host.approvals();
    assert_eq!(approvals.len(), 1, "the second write is covered by the rule: {approvals:?}");
    assert!(approvals[0].action.starts_with("[helper 1: Writer A] "), "{}", approvals[0].action);
    assert!(outside.join("a.md").exists() && outside.join("b.md").exists());
    let events = host.events();
    assert!(
        events.iter().any(|e| e.contains("AutoApproved") && e.contains("[helper 2: Writer B]")),
        "{events:?}"
    );
    assert_eq!(host.rules.lock().unwrap_or_else(PoisonError::into_inner).len(), 1);
}

#[tokio::test]
async fn a_declined_helper_action_is_reported_to_that_helper() {
    let fixture = fixture();
    fs::write(fixture.workdir.join("keep.txt"), "x").expect("file");
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                calls(vec![delegate(json!([{"title": "Cleaner", "brief": "clean"}]))])
            } else {
                closing(body, "ok")
            };
        }
        if message_count(body) == 1 {
            calls(vec![tool_use("toolu_rm", "shell", json!({"command": "rm keep.txt"}))])
        } else {
            end("could not delete")
        }
    })
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host, Task::new("Clean", &fixture.workdir)).await;
    assert!(fixture.workdir.join("keep.txt").exists());
    let helper_second = server
        .requests()
        .into_iter()
        .find(|r| is_helper(&r.body) && message_count(&r.body) == 3)
        .expect("helper continued");
    let result = helper_second.conversation()[2]["content"][0]["content"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(result.contains("declined"), "{result}");
    assert!(host.approvals()[0].action.starts_with("[helper 1: Cleaner]"));
}

#[tokio::test]
async fn delegate_is_offered_only_to_runs_the_user_started() {
    for (mode, unknown_tool) in [(RunMode::SelfStarted, true), (RunMode::ReadOnly, true)] {
        let fixture = fixture();
        let server = MockServer::start(vec![
            calls(vec![delegate(json!([{"title": "X", "brief": "y"}]))]),
            kairos_llm::testing::report_reply(),
            end("done"),
        ])
        .await;
        let host = TestHost::default();
        let mut task = Task::new("Quiet", &fixture.workdir);
        task.mode = mode;
        run(&fixture, &server, &host, task).await;
        let requests = server.requests();
        assert!(!tool_names(&requests[0].body).contains(&"delegate".to_owned()), "{mode:?}");
        assert!(!system(&requests[0].body).contains("# Helpers"), "{mode:?}");
        // Calling it anyway starts nothing.
        let result = delegate_result(&requests[1].body);
        assert!(result.contains("Unknown tool") == unknown_tool, "{result}");
        assert_eq!(requests.len(), 3);
    }
}

#[tokio::test]
async fn the_number_of_helpers_per_task_is_limited() {
    let mut fixture = fixture();
    fixture.settings.agents.max_per_task = 3;
    let server = MockServer::start_with(|body, _| {
        if is_helper(body) {
            return end("ok");
        }
        match message_count(body) {
            1 => calls(vec![delegate(json!([
                {"title": "A", "brief": "a"}, {"title": "B", "brief": "b"},
            ]))]),
            // One more is allowed; two are not.
            3 => calls(vec![tool_use(
                "toolu_again",
                "delegate",
                json!({"helpers": [{"title": "E", "brief": "e"}, {"title": "F", "brief": "f"}]}),
            )]),
            _ => end("done"),
        }
    })
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host, Task::new("Too many", &fixture.workdir)).await;
    let requests = server.requests();
    let parent: Vec<_> = requests.iter().filter(|r| !is_helper(&r.body)).collect();
    let result = delegate_result(&parent[2].body);
    assert!(result.contains("Not started") && result.contains("1 more helpers"), "{result}");
    assert_eq!(requests.iter().filter(|r| is_helper(&r.body)).count(), 2);
}

#[tokio::test]
async fn a_helper_that_calls_delegate_anyway_is_refused() {
    let fixture = fixture();
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                calls(vec![delegate(json!([{"title": "Deep", "brief": "go deeper"}]))])
            } else {
                closing(body, "done")
            };
        }
        if message_count(body) == 1 {
            calls(vec![
                tool_use("toolu_n", "delegate", json!({"helpers": [{"title": "Z", "brief": "z"}]})),
                tool_use("toolu_q", "ask_user", json!({"question": "which?"})),
            ])
        } else {
            end("could not")
        }
    })
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host, Task::new("Deep", &fixture.workdir)).await;
    let second = server
        .requests()
        .into_iter()
        .find(|r| is_helper(&r.body) && message_count(&r.body) == 3)
        .expect("helper continued");
    let results = second.conversation()[2]["content"].as_array().cloned().expect("results");
    for result in results {
        assert_eq!(result["is_error"], true);
        assert!(
            result["content"].as_str().unwrap_or_default().contains("not available to helpers")
        );
    }
    assert_eq!(server.requests().iter().filter(|r| is_helper(&r.body)).count(), 2, "no grandchild");
}

#[tokio::test]
async fn helpers_may_not_share_a_path_and_need_a_title_and_brief() {
    let fixture = fixture();
    let bad = [
        (
            json!([{"title": "A", "brief": "a", "paths": ["out"]}, {"title": "B", "brief": "b", "paths": ["out/sub"]}]),
            "both own",
        ),
        (
            json!([{"title": "A", "brief": "a", "paths": ["./Out/"]}, {"title": "B", "brief": "b", "paths": ["out"]}]),
            "both own",
        ),
        (json!([{"title": "A", "brief": ""}]), "non-empty `brief`"),
        (json!([{"brief": "b"}]), "non-empty `title`"),
        (json!([]), "non-empty array"),
    ];
    for (helpers, expected) in bad {
        let server = MockServer::start(vec![
            calls(vec![delegate(helpers)]),
            kairos_llm::testing::report_reply(),
            end("done"),
        ])
        .await;
        let host = TestHost::default();
        run(&fixture, &server, &host, Task::new("Bad", &fixture.workdir)).await;
        let requests = server.requests();
        assert_eq!(requests.len(), 3, "no helper started");
        let result = delegate_result(&requests[1].body);
        assert!(result.contains(expected), "{expected}: {result}");
        let last = requests[1].conversation().last().cloned().unwrap_or_default();
        assert_eq!(last["content"][0]["is_error"], true);
    }
}

#[tokio::test]
async fn helpers_edit_shared_files_without_losing_updates_and_memory_is_read_only() {
    let mut fixture = fixture();
    let memory = fixture.temp.path().join("memories");
    fs::create_dir_all(&memory).expect("memory");
    fixture.toolbox.memory = Some(memory.clone());
    let shared: String = (0..6).map(|i| format!("line {i}\n")).collect();
    fs::write(fixture.workdir.join("shared.txt"), shared).expect("file");
    let edit = |id: &str, old: &str, new: &str| {
        tool_use(
            id,
            "str_replace_based_edit_tool",
            json!({"command": "str_replace", "path": "shared.txt", "old_str": old, "new_str": new}),
        )
    };
    let server = MockServer::start_with(move |body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                let helpers = json!([
                    {"title": "Top", "brief": "top"}, {"title": "Middle", "brief": "middle"},
                    {"title": "Bottom", "brief": "bottom"},
                ]);
                calls(vec![delegate(helpers)])
            } else {
                closing(body, "merged")
            };
        }
        if message_count(body) > 1 {
            return end("edited");
        }
        match brief(body).as_str() {
            "top" => calls(vec![edit("t1", "line 0\n", "top 0\n"), edit("t2", "line 1\n", "top 1\n")]),
            "middle" => calls(vec![
                edit("m1", "line 2\n", "middle 2\n"),
                tool_use(
                    "m2",
                    "memory",
                    json!({"command": "create", "path": "/memories/preferences.md", "file_text": "x"}),
                ),
            ]),
            _ => calls(vec![edit("b1", "line 4\n", "bottom 4\n"), edit("b2", "line 5\n", "bottom 5\n")]),
        }
    })
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, Task::new("Edit", &fixture.workdir)).await;
    assert!(matches!(report.outcome, Outcome::Completed { .. }));

    let text = fs::read_to_string(fixture.workdir.join("shared.txt")).expect("shared");
    assert_eq!(text, "top 0\ntop 1\nmiddle 2\nline 3\nbottom 4\nbottom 5\n");
    let backups = fs::read_dir(report.task_dir.join("backups")).expect("backups").count();
    assert_eq!(backups, 5, "every edit kept the file as it was before");
    assert!(!memory.join("preferences.md").exists(), "memory is read-only for helpers");
    let middle = server
        .requests()
        .into_iter()
        .find(|r| is_helper(&r.body) && brief(&r.body) == "middle" && message_count(&r.body) == 3)
        .expect("middle continued");
    let results = middle.conversation()[2]["content"].as_array().cloned().expect("results");
    assert!(results[1]["content"].as_str().unwrap_or_default().contains("read-only for helpers"));
}

#[tokio::test]
async fn helpers_can_use_a_cheaper_model_and_effort() {
    let mut fixture = fixture();
    fixture.settings.agents.model = Some("claude-haiku-5-5".to_owned());
    fixture.settings.agents.effort = Some(Effort::Low);
    let server = MockServer::start_with(|body, _| {
        if !is_helper(body) {
            return if message_count(body) == 1 {
                calls(vec![delegate(json!([{"title": "Cheap", "brief": "cheap"}]))])
            } else {
                closing(body, "done")
            };
        }
        end("cheap report")
    })
    .await;
    let host = TestHost::default();
    run(&fixture, &server, &host, Task::new("Cheap", &fixture.workdir)).await;
    let requests = server.requests();
    let helper = requests.iter().find(|r| is_helper(&r.body)).expect("helper");
    assert_eq!(helper.body["model"], "claude-haiku-5-5");
    assert_eq!(helper.body["output_config"]["effort"], "low");
    let parent = requests.iter().find(|r| !is_helper(&r.body)).expect("parent");
    assert_eq!(parent.body["model"], "claude-opus-5-5");
    assert_eq!(parent.body["output_config"]["effort"], "high");
    let day = Ledger::new(fixture.dirs.usage.clone()).days(1).pop().expect("today");
    assert!(
        day.models.contains_key("claude-haiku-5-5") && day.models.contains_key("claude-opus-5-5")
    );
}

/// A screen that does nothing but count presses of the emergency shortcut.
#[derive(Default)]
struct StopDesktop {
    presses: AtomicU64,
}

impl Desktop for StopDesktop {
    fn platform(&self) -> &'static str {
        "Fake"
    }

    fn support(&self) -> Support {
        Support::Ready
    }

    fn screenshot(&self) -> Result<Screenshot, DesktopError> {
        Ok(Screenshot { png: Vec::new(), width: 1, height: 1 })
    }

    fn zoom(&self, _region: [i64; 4]) -> Result<Screenshot, DesktopError> {
        self.screenshot()
    }

    fn perform(&self, _action: &Action) -> Result<String, DesktopError> {
        Ok("OK".to_owned())
    }

    fn ui_elements(&self, _limit: usize) -> Result<String, DesktopError> {
        Ok(String::new())
    }

    fn foreground_window(&self) -> Option<String> {
        None
    }

    fn user_active(&self) -> bool {
        false
    }

    fn stop_presses(&self) -> u64 {
        self.presses.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn the_emergency_shortcut_stops_the_whole_family() {
    let mut fixture = fixture();
    let desktop = Arc::new(StopDesktop::default());
    fixture.toolbox.desktop = Some(desktop.clone());
    let pressed = desktop.clone();
    let server = MockServer::start_with(move |body, _| {
        if !is_helper(body) {
            return calls(vec![delegate(json!([
                {"title": "Steady", "brief": "steady"}, {"title": "Pressed", "brief": "press"},
            ]))]);
        }
        if brief(body) == "press" {
            // The user presses Ctrl+Alt+Esc while this helper is working.
            pressed.presses.fetch_add(1, Ordering::SeqCst);
        }
        if message_count(body) == 1 {
            calls(vec![echo("toolu_x")])
        } else {
            end("should not get here")
        }
    })
    .await;
    let host = TestHost::default();
    let report = run(&fixture, &server, &host, Task::new("Stop it", &fixture.workdir)).await;
    match report.outcome {
        Outcome::Stopped { reason } => assert!(reason.contains("Ctrl+Alt+Esc"), "{reason}"),
        other => panic!("unexpected outcome {other:?}"),
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "the parent and one request per helper, nothing after the stop");
    for entry in fs::read_dir(report.task_dir.join("helpers")).expect("dir").flatten() {
        let helper = Transcript::load_file(&entry.path()).expect("transcript");
        assert!(matches!(helper.outcome, Some(Outcome::Stopped { .. })), "{:?}", helper.outcome);
    }
}
