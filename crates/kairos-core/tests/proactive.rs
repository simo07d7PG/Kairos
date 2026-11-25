//! The proactive tools and run modes against a scripted Messages API: the
//! backlog tool, approval for schedules and watchers, read-only checks and
//! self-started tasks.

use std::{
    fs,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use kairos_core::{
    DataDirs,
    agent::{self, AgentEvent, ApprovalRequest, Decision, Host, RunMode, Settings, Task},
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    proactive::{
        backlog::{BacklogStore, Source, Status},
        schedules::ScheduleStore,
        watchers::{WatchKind, WatcherStore},
    },
    rules::{RuleSpec, RuleStore},
    testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, conversation, message_stream},
};
use serde_json::{Value, json};

#[derive(Default)]
struct TestHost {
    allow: bool,
    asked: Mutex<Vec<ApprovalRequest>>,
    events: Mutex<Vec<String>>,
    auto: Mutex<usize>,
}

impl TestHost {
    fn allowing() -> Self {
        Self { allow: true, ..Self::default() }
    }

    fn asked(&self) -> Vec<ApprovalRequest> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Host for TestHost {
    fn event(&self, event: AgentEvent<'_>) {
        if matches!(event, AgentEvent::AutoApproved { .. }) {
            *self.auto.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        }
        self.events.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{event:?}"));
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.decide(request).await != Decision::Deny
    }

    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push(request.clone());
        if self.allow { Decision::Allow } else { Decision::Deny }
    }

    async fn ask(&self, _question: &str) -> Option<String> {
        None
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    workdir: std::path::PathBuf,
    dirs: DataDirs,
    settings: Settings,
    toolbox: Toolbox,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().expect("temp dir");
    let workdir = temp.path().join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("dirs");
    let settings = Settings {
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
        desktop_approval: DesktopApproval::Auto,
        sensitive_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        max_images: 20,
        // Even when memory writes never ask, schedules and watchers do.
        memory_approval: MemoryApproval::Auto,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    };
    let toolbox = Toolbox { proactive: true, ..testing::toolbox() };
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

fn calls(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

fn done() -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "ok"})], "end_turn"))
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

async fn run(fixture: &Fixture, server: &MockServer, host: &TestHost, mode: RunMode) {
    let task = Task { id: Some("task-1"), mode, ..Task::new("do it", &fixture.workdir) };
    agent::run(&client(server), &fixture.settings, &fixture.toolbox, host, &fixture.dirs, task)
        .await
        .expect("agent run");
}

fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["name"].as_str().or(t["type"].as_str()).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn results(request: &Value) -> Vec<String> {
    let last = conversation(request).last().cloned().unwrap_or_default();
    last["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "tool_result")
                .map(|b| b["content"].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn follow_ups_arrive_as_suggestions_without_asking_and_within_the_cap() {
    let fixture = fixture();
    let add = |id: &str, title: &str| {
        tool_use(id, "backlog_add", json!({"title": title, "detail": "why"}))
    };
    let server = MockServer::start(vec![
        calls(vec![
            add("a", "Archive the old reports"),
            add("b", "  Rename \n the\tfolders\u{7} "),
            add("a2", "archive the old reports."),
            add("c", "Check the invoices"),
            add("d", "Fourth idea"),
        ]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, RunMode::Normal).await;

    assert!(host.asked().is_empty(), "inert suggestions need no approval");
    let items = BacklogStore::new(&fixture.dirs.root).list();
    let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["Archive the old reports", "Rename the folders", "Check the invoices"]);
    assert!(items.iter().all(|i| i.status == Status::Suggested && i.source == Source::Claude));
    assert!(items.iter().all(|i| i.task_id.as_deref() == Some("task-1")));
    let answers = results(&server.requests()[1].body);
    assert!(answers[2].contains("similar"), "{answers:?}");
    assert!(answers[4].contains("at most 3"), "{answers:?}");
    assert_eq!(host.events().iter().filter(|e| e.starts_with("BacklogAdded")).count(), 3);
    assert!(tool_names(&server.requests()[0].body).contains(&"backlog_add".to_owned()));
    let history = BacklogStore::new(&fixture.dirs.root).journal().read(10);
    assert_eq!(history[0]["origin"], "claude");
}

#[tokio::test]
async fn the_tools_are_not_offered_when_proactive_is_off() {
    let mut fixture = fixture();
    fixture.toolbox.proactive = false;
    let server = MockServer::start(vec![done()]).await;
    run(&fixture, &server, &TestHost::allowing(), RunMode::Normal).await;
    let names = tool_names(&server.requests()[0].body);
    for name in ["backlog_add", "schedule_create", "watcher_create"] {
        assert!(!names.contains(&name.to_owned()), "{names:?}");
    }
}

#[tokio::test]
async fn creating_a_schedule_always_asks_and_leaves_a_history() {
    let fixture = fixture();
    let create = |id: &str, rule: Value| {
        tool_use(
            id,
            "schedule_create",
            json!({"name": "Morning", "prompt": "Summarize my mail", "rule": rule}),
        )
    };
    let server = MockServer::start(vec![
        calls(vec![create("ok", json!({"kind": "daily", "time": "08:30"}))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    // Declined: nothing is stored.
    let host = TestHost::default();
    run(&fixture, &server, &host, RunMode::Normal).await;
    let asked = host.asked();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].action.contains("daily at 08:30") && asked[0].action.contains("Summarize my mail")
    );
    assert!(asked[0].offer.is_none(), "never remembered as a rule");
    assert!(ScheduleStore::new(&fixture.dirs.root).list().is_empty());
    assert!(results(&server.requests()[1].body)[0].contains("declined"));

    // Approved: stored, enabled, with the origin in the history.
    let server = MockServer::start(vec![
        calls(vec![create("ok", json!({"kind": "daily", "time": "08:30"}))]),
        kairos_llm::testing::report_reply(),
        done(),
    ])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, RunMode::Normal).await;
    let stored = ScheduleStore::new(&fixture.dirs.root).list();
    assert_eq!(stored.len(), 1);
    assert!(stored[0].enabled);
    let history = ScheduleStore::new(&fixture.dirs.root).journal().read(5);
    assert_eq!(history[0]["origin"], "claude");
    assert_eq!(history[0]["task"], "task-1");
}

#[tokio::test]
async fn an_invalid_schedule_is_refused_before_the_user_is_asked() {
    let fixture = fixture();
    let server = MockServer::start(vec![
        calls(vec![
            tool_use("a", "schedule_create", json!({"name": "x", "prompt": "p", "rule": {"kind": "interval", "minutes": 3}})),
            tool_use("b", "schedule_create", json!({"name": "x", "prompt": "p", "rule": {"kind": "monthly"}})),
            tool_use("c", "schedule_create", json!({"name": "x", "prompt": "p", "rule": {"kind": "once", "at": "2001-01-01T00:00"}})),
        ]),
        kairos_llm::testing::report_reply(),
        done()])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, RunMode::Normal).await;
    assert!(host.asked().is_empty());
    assert!(ScheduleStore::new(&fixture.dirs.root).list().is_empty());
    assert!(results(&server.requests()[1].body).iter().all(|r| r.contains("not valid")));
}

#[tokio::test]
async fn creating_a_watcher_always_asks_too() {
    let fixture = fixture();
    let folder = fixture.workdir.display().to_string();
    let calls_for = |id: &str| {
        calls(vec![
            tool_use(
                id,
                "watcher_create",
                json!({"name": "Docs", "kind": "folder", "path": folder, "glob": "*.pdf"}),
            ),
            tool_use(
                "check",
                "watcher_create",
                json!({"name": "Inbox", "kind": "check", "prompt": "look", "every_minutes": 60}),
            ),
        ])
    };
    let server =
        MockServer::start(vec![calls_for("w"), kairos_llm::testing::report_reply(), done()]).await;
    let host = TestHost::default();
    run(&fixture, &server, &host, RunMode::Normal).await;
    assert_eq!(host.asked().len(), 2);
    assert!(WatcherStore::new(&fixture.dirs.root).list().is_empty());

    let server =
        MockServer::start(vec![calls_for("w"), kairos_llm::testing::report_reply(), done()]).await;
    run(&fixture, &server, &TestHost::allowing(), RunMode::Normal).await;
    let stored = WatcherStore::new(&fixture.dirs.root).list();
    assert_eq!(stored.len(), 2);
    assert!(matches!(&stored[0].watch, WatchKind::Folder { glob: Some(g), .. } if g == "*.pdf"));
    assert!(matches!(&stored[1].watch, WatchKind::Check { every_minutes: 60, .. }));
    assert_eq!(WatcherStore::new(&fixture.dirs.root).journal().read(5)[0]["origin"], "claude");
}

#[tokio::test]
async fn self_started_and_read_only_runs_get_no_creation_tools_and_no_screen() {
    let fixture = fixture();
    for mode in [RunMode::SelfStarted, RunMode::ReadOnly] {
        let server = MockServer::start(vec![
            calls(vec![
                tool_use(
                    "s",
                    "schedule_create",
                    json!({"name": "x", "prompt": "p", "rule": {"kind": "daily", "time": "08:30"}}),
                ),
                tool_use(
                    "w",
                    "watcher_create",
                    json!({"name": "x", "kind": "folder", "path": "."}),
                ),
            ]),
            kairos_llm::testing::report_reply(),
            done(),
        ])
        .await;
        let host = TestHost::allowing();
        run(&fixture, &server, &host, mode).await;
        let names = tool_names(&server.requests()[0].body);
        assert!(names.contains(&"backlog_add".to_owned()), "{names:?}");
        assert!(
            !names.contains(&"schedule_create".to_owned())
                && !names.contains(&"watcher_create".to_owned())
        );
        assert!(!names.contains(&"ui_elements".to_owned()));
        assert!(host.asked().is_empty());
        assert!(ScheduleStore::new(&fixture.dirs.root).list().is_empty());
        assert!(WatcherStore::new(&fixture.dirs.root).list().is_empty());
        assert!(results(&server.requests()[1].body).iter().all(|r| r.contains("Not allowed")));
    }
}

#[tokio::test]
async fn a_read_only_check_cannot_change_anything() {
    let mut fixture = fixture();
    fixture.toolbox.memory = Some(fixture.dirs.memories.clone());
    fixture.toolbox.skills = Some(fixture.dirs.skills.clone());
    let outside = fixture.dirs.root.join("elsewhere.txt");
    let server = MockServer::start(vec![
        calls(vec![
            tool_use("sh", "shell", json!({"command": "echo hi > shell-wrote.txt"})),
            tool_use("out", "str_replace_based_edit_tool", json!({"command": "create", "path": outside.display().to_string(), "file_text": "x"})),
            tool_use("in", "str_replace_based_edit_tool", json!({"command": "create", "path": "notes.txt", "file_text": "mine"})),
            tool_use("mem", "memory", json!({"command": "create", "path": "/memories/preferences.md", "file_text": "planted"})),
            tool_use("skill", "skill", json!({"command": "save", "name": "bad", "description": "d", "content": "c"})),
            tool_use("note", "notify", json!({"title": "Something urgent"})),
        ]),
        kairos_llm::testing::report_reply(),
        done()])
    .await;
    let host = TestHost::allowing();
    run(&fixture, &server, &host, RunMode::ReadOnly).await;

    let names = tool_names(&server.requests()[0].body);
    assert!(!names.contains(&"shell".to_owned()), "no shell in a read-only run: {names:?}");
    assert!(
        names.contains(&"notify".to_owned())
            && names.contains(&"str_replace_based_edit_tool".to_owned())
    );
    let answers = results(&server.requests()[1].body);
    assert!(answers[0].contains("read-only"), "{answers:?}");
    assert!(answers[1].contains("read-only"), "{answers:?}");
    assert!(!outside.exists() && !fixture.workdir.join("shell-wrote.txt").exists());
    // Inside its own folder it can write.
    assert_eq!(fs::read_to_string(fixture.workdir.join("notes.txt")).expect("file"), "mine");
    assert!(
        answers[3].contains("read-only") && !fixture.dirs.memories.join("preferences.md").exists()
    );
    assert!(answers[4].contains("read-only"));
    assert!(answers[5].contains("notified"));
    assert!(host.asked().is_empty(), "denied outright, not asked");
    let system =
        server.requests()[0].body["system"][0]["text"].as_str().expect("system").to_owned();
    assert!(system.contains("Quiet check"));
}

#[tokio::test]
async fn saved_rules_do_not_apply_to_self_started_tasks() {
    let fixture = fixture();
    RuleStore::new(&fixture.dirs.root)
        .add(RuleSpec::Shell {
            words: vec!["git".into(), "push".into()],
            reason: ApprovalCategory::Send,
        })
        .expect("rule");
    let push = || calls(vec![tool_use("p", "shell", json!({"command": "git push origin main"}))]);

    // A normal run: the rule covers it.
    let server = MockServer::start(vec![push(), kairos_llm::testing::report_reply(), done()]).await;
    let host = TestHost::default();
    run(&fixture, &server, &host, RunMode::Normal).await;
    assert!(host.asked().is_empty());
    assert_eq!(*host.auto.lock().expect("lock"), 1);

    // A self-started run: the same command asks, and a refusal stops it.
    let server = MockServer::start(vec![push(), kairos_llm::testing::report_reply(), done()]).await;
    let host = TestHost::default();
    run(&fixture, &server, &host, RunMode::SelfStarted).await;
    assert_eq!(host.asked().len(), 1);
    assert_eq!(*host.auto.lock().expect("lock"), 0);
    assert!(results(&server.requests()[1].body)[0].contains("declined"));
    let system =
        server.requests()[0].body["system"][0]["text"].as_str().expect("system").to_owned();
    assert!(system.contains("Started by Kairos itself"));
}
