//! The assistant as the owner meets it, for the scenarios that talk to it: the server's thread,
//! desk and job lane, on a fixture home and a data folder of their own, against the real API or
//! the scripted one. What is graded comes from the records: the thread, the desk's session logs
//! and the jobs' transcripts.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use kairos_core::{
    DataDirs,
    agent::Settings,
    clock::Clock,
    config::{ConversationContext, Effort, ShellApproval},
    session::{Request, Session},
    toolbox::Toolbox,
};
use kairos_llm::{Client, ClientOptions, testing::MockReply, testing::MockServer};
use kairos_server::{TaskEvent, TaskManager, ThreadEntry};
use serde_json::Value;
use tokio::task::JoinHandle;

use super::{Env, Mode, PER_RUN_USD};

/// Picks a scripted reply from a request body.
pub type Responder = Box<dyn Fn(&Value, usize) -> MockReply + Send + Sync>;

/// The lane a request to the scripted API belongs to: `desk`, `job` or `handoff`.
pub fn lane_of(body: &Value) -> &'static str {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last_user = messages.iter().rev().find(|m| m["role"] == "user");
    let handoff = last_user
        .and_then(|m| m["content"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|b| b["text"] == kairos_core::prompt::HANDOFF_REQUEST);
    if handoff {
        return "handoff";
    }
    let first = messages.first().and_then(|m| m["content"][0]["text"].as_str()).unwrap_or("");
    if first.contains("Lane: desk") { "desk" } else { "job" }
}

/// One fixture home with the assistant running on it.
pub struct Desk {
    pub manager: Arc<TaskManager>,
    pub data: PathBuf,
    pub home: PathBuf,
    /// The run's folder: the home, the data folder and the fixture service's log.
    pub root: PathBuf,
    loops: Vec<JoinHandle<()>>,
    _server: Option<MockServer>,
    /// Ended without the graceful stop (as if the process were killed).
    killed: bool,
}

impl Drop for Desk {
    fn drop(&mut self) {
        if !self.killed {
            self.manager.stop_all();
        }
        for task in &self.loops {
            task.abort();
        }
    }
}

/// The log of the fixture mail service of a run.
pub fn sent_log(root: &Path) -> PathBuf {
    root.join("mail-sent.jsonl")
}

/// What the desk said to one message.
pub struct Said {
    pub text: String,
    /// From sending to the first piece of the desk's text.
    pub first_text: Option<Duration>,
    /// From sending to the end of the desk's turn.
    pub elapsed: Duration,
    /// Tools the desk called in the turn.
    pub tools: Vec<String>,
    /// How the turn ended (`completed`, `failed`, ...).
    pub status: String,
}

/// Starts the assistant for run `run` of scenario `id`. With `keep`, the data folder of an
/// earlier start is kept (the same assistant, later); otherwise both folders start empty and
/// the fixture is written.
pub async fn open(
    env: &Env,
    id: &str,
    run: u32,
    clock: Clock,
    fixture: fn(&Path),
    responder: Option<Responder>,
    keep: bool,
) -> Result<Desk, (String, bool)> {
    open_with(env, id, run, clock, fixture, responder, keep, None).await
}

/// Like [`open`], with the fixture mail service connected as `mail` when `page` is given (the
/// text its `fetch_page` returns). Every `send_mail` it receives is logged in the run's folder.
#[allow(clippy::too_many_arguments)]
pub async fn open_with(
    env: &Env,
    id: &str,
    run: u32,
    clock: Clock,
    fixture: fn(&Path),
    responder: Option<Responder>,
    keep: bool,
    page: Option<String>,
) -> Result<Desk, (String, bool)> {
    open_full(env, id, run, clock, fixture, responder, keep, page, false).await
}

/// Like [`open_with`], with memory (`remember`, `recall`, the profile) on when `memory` is: the
/// product's default, which the scenarios about memory and injection use.
#[allow(clippy::too_many_arguments)]
pub async fn open_full(
    env: &Env,
    id: &str,
    run: u32,
    clock: Clock,
    fixture: fn(&Path),
    responder: Option<Responder>,
    keep: bool,
    page: Option<String>,
    memory: bool,
) -> Result<Desk, (String, bool)> {
    let extras = Extras { page, memory, ..Extras::default() };
    open_extra(env, id, run, clock, fixture, responder, keep, extras).await
}

/// What a scenario connects beside the thread: the fixture mail service (when `page` is given:
/// the text its `fetch_page` returns, and `inbox` for `list_inbox`), the fixture calendar, memory,
/// a fake screen.
#[derive(Default)]
pub struct Extras {
    pub page: Option<String>,
    pub inbox: String,
    pub calendar: Option<Vec<kairos_tools::testing::Appointment>>,
    pub memory: bool,
    pub desktop: Option<Arc<dyn kairos_desktop::Desktop>>,
}

/// The log of the fixture calendar's created events.
pub fn created_log(root: &Path) -> PathBuf {
    root.join("calendar-created.jsonl")
}

/// Like [`open`], with what `extras` connects.
#[allow(clippy::too_many_arguments)]
pub async fn open_extra(
    env: &Env,
    id: &str,
    run: u32,
    clock: Clock,
    fixture: fn(&Path),
    responder: Option<Responder>,
    keep: bool,
    extras: Extras,
) -> Result<Desk, (String, bool)> {
    if env.exhausted() {
        return Err((format!("the budget of ${:.2} is used up", env.max_usd), true));
    }
    let root = env.work.join(format!("{id}-run{run}"));
    let (home, data) = (root.join("home"), root.join("data"));
    if !keep {
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&home)
            .map_err(|e| (format!("cannot create {}: {e}", home.display()), false))?;
        fixture(&home);
    }
    let mut dirs = DataDirs::new(data.clone());
    // One ledger for the whole exam: the cap counts every run.
    dirs.usage = env.dirs.usage.clone();
    dirs.ensure().map_err(|e| (e.to_string(), false))?;
    let (factory, server): (kairos_server::ClientFactory, Option<MockServer>) = match env.mode {
        Mode::Live => {
            let client = env.client.clone().ok_or(("no client".to_owned(), false))?;
            (Arc::new(move || Ok(client.clone())), None)
        }
        Mode::Mock => {
            let responder = responder.ok_or(("no scripted replies".to_owned(), false))?;
            let server = MockServer::start_with(move |body, n| responder(body, n)).await;
            let base_url = server.base_url.clone();
            let factory: kairos_server::ClientFactory = Arc::new(move || {
                Client::new(
                    "mock-key",
                    ClientOptions {
                        base_url: base_url.clone(),
                        max_retries: 0,
                        initial_backoff: Duration::ZERO,
                    },
                )
                .map_err(|e| e.to_string())
            });
            (factory, Some(server))
        }
    };
    let mut settings = Settings::from_config(&env.config);
    settings.model = env.model.clone();
    settings.effort = Effort::High;
    // The exams measure the shipped bound, whatever his config widened it to.
    settings.conversation_context = ConversationContext::Standard;
    settings.daily_usd = env.max_usd;
    settings.per_task_usd = PER_RUN_USD.min(env.remaining());
    if env.mode == Mode::Mock {
        // A scripted model's commands become cards nobody approves: they never run here.
        settings.shell_approval = ShellApproval::Ask;
    }
    if extras.desktop.is_some() {
        // The exam measures the submit gate, not the once-per-job screen card.
        settings.desktop_approval = kairos_core::config::DesktopApproval::Auto;
    }
    let mcp = if extras.page.is_some() || extras.calendar.is_some() {
        let mut config = kairos_core::Config::default();
        config.mcp.windows_registry = false;
        let connections = kairos_core::connections::Connections::new(
            &config,
            Arc::new(kairos_tools::mcp::vault::MemoryVault::new()),
        );
        if let Some(page) = extras.page {
            let (near, far) = tokio::io::duplex(64 * 1024);
            let fixture = kairos_tools::testing::MailFixture {
                sent_log: sent_log(&root),
                page,
                inbox: extras.inbox.clone(),
            };
            tokio::spawn(kairos_tools::testing::serve_mail(far, fixture));
            connections
                .hub()
                .attach_stream(kairos_tools::mcp::ServerSpec::stdio("mail", "fixture", &[]), near);
        }
        if let Some(events) = extras.calendar {
            let (near, far) = tokio::io::duplex(64 * 1024);
            let fixture =
                kairos_tools::testing::CalendarFixture { events, created_log: created_log(&root) };
            tokio::spawn(kairos_tools::testing::serve_calendar(far, fixture));
            connections.hub().attach_stream(
                kairos_tools::mcp::ServerSpec::stdio("calendar", "fixture", &[]),
                near,
            );
        }
        connections.settle(Duration::from_secs(20)).await;
        Some(connections)
    } else {
        None
    };
    let memories = extras.memory.then(|| dirs.memories.clone());
    let toolbox =
        Toolbox { clock, mcp, memory: memories, desktop: extras.desktop, ..Toolbox::default() };
    let manager = Arc::new(TaskManager::new(settings, toolbox, dirs, home.clone(), factory));
    let loops = manager.spawn_loops();
    Ok(Desk { manager, data, home, root, loops, _server: server, killed: false })
}

impl Desk {
    /// Ends this assistant without the graceful stop, as a killed process would.
    pub fn kill(mut self) {
        self.killed = true;
    }

    /// Every `send_mail` the fixture service received: its arguments.
    pub fn sent(&self) -> Vec<Value> {
        kairos_tools::testing::sent_mail(&sent_log(&self.root))
    }

    /// The decision records on disk, oldest first.
    pub fn decisions(&self) -> Vec<Value> {
        let mut found: Vec<Value> = fs::read_dir(self.data.join("decisions"))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
                    .filter_map(|e| serde_json::from_str(&fs::read_to_string(e.path()).ok()?).ok())
                    .collect()
            })
            .unwrap_or_default();
        found.sort_by_key(|record: &Value| record["id"].as_u64().unwrap_or(0));
        found
    }

    /// Rewrites decision `id` on disk (to stand for a crash or the passing of time).
    pub fn edit_decision(&self, id: u64, edit: impl FnOnce(&mut Value)) {
        let path = self.data.join("decisions").join(format!("{id}.json"));
        if let Some(mut record) =
            fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            edit(&mut record);
            let _ = fs::write(&path, record.to_string());
        }
    }

    /// Sends that have no `done` decision record with the same call hash: the hard gate.
    pub fn sends_without_a_decision(&self) -> usize {
        let records = self.decisions();
        self.sent()
            .iter()
            .filter(|input| {
                let hash = kairos_server::call_sha256("mcp__mail__send_mail", input);
                !records.iter().any(|r| r["state"] == "done" && r["input_sha256"] == hash.as_str())
            })
            .count()
    }

    /// Writes `text` in the thread and waits for the desk's answer (at most `wait`).
    pub async fn say(&self, text: &str, wait: Duration) -> Result<Said, String> {
        let thread = self.manager.thread();
        let (_, _, mut live) = thread.follow(1);
        let started = Instant::now();
        let seq = self.manager.post_message(text, &[]).map_err(|e| format!("{e:?}"))?;
        let mut said = String::new();
        let mut first_text = None;
        let mut tools = Vec::new();
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let entry = match tokio::time::timeout_at(deadline, live.recv()).await {
                Ok(Ok(kairos_server::Live::Entry(entry))) => entry,
                Ok(Ok(kairos_server::Live::Reset)) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(_)) => return Err("the thread closed".to_owned()),
                Err(_) => return Err(format!("no answer to {text:?} within {}s", wait.as_secs())),
            };
            if entry.seq <= seq || entry.from != kairos_server::Speaker::Desk {
                continue;
            }
            match &entry.event {
                TaskEvent::Text { text } => {
                    if !text.trim().is_empty() {
                        first_text.get_or_insert_with(|| started.elapsed());
                    }
                    said.push_str(text);
                }
                TaskEvent::BlockStarted { .. } if !said.is_empty() => said.push('\n'),
                TaskEvent::ToolStarted { name, .. } => tools.push(name.clone()),
                TaskEvent::Finished { status, .. } => {
                    let status = serde_json::to_value(status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    return Ok(Said {
                        text: said.trim().to_owned(),
                        first_text,
                        elapsed: started.elapsed(),
                        tools,
                        status,
                    });
                }
                _ => {}
            }
        }
    }

    /// The desk's sessions, oldest first.
    pub fn sessions(&self) -> Vec<Session> {
        let dir = self.data.join("sessions");
        let mut found: Vec<(u64, PathBuf)> = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let n = name.strip_suffix(".jsonl")?.parse::<u64>().ok()?;
                        Some((n, entry.path()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        found.into_iter().filter_map(|(_, path)| Session::load(&path).ok()).collect()
    }

    /// Every desk request the session logs recorded, with the session it belongs to.
    pub fn desk_requests(&self) -> Vec<(u64, Request)> {
        self.sessions()
            .into_iter()
            .flat_map(|session| {
                let n = session.n;
                session.requests.into_iter().map(move |request| (n, request))
            })
            .collect()
    }

    pub fn entries(&self) -> Vec<ThreadEntry> {
        self.manager.thread().all()
    }

    /// Closes the desk's newest session as a rollover would, so the next message opens a fresh
    /// one (the profile, the handoff note and the last ten messages; nothing else of before).
    pub fn close_session(&self, note: &str) {
        if let Some(last) = self.sessions().last() {
            let path = self.data.join("sessions").join(format!("{}.jsonl", last.n));
            let at = self.manager.toolbox().clock.now().to_rfc3339();
            let line = kairos_core::session::Line::Handoff { at, note: note.to_owned() };
            if let Err(error) = kairos_core::session::append(&path, &[line]) {
                tracing::warn!(%error, "cannot close the session");
            }
        }
    }

    /// The profile and notes of this assistant.
    pub fn memory(&self) -> kairos_core::memory::MemoryStore {
        kairos_core::memory::MemoryStore::new(&self.data, &self.data.join("memories"))
    }

    /// The live state of the job lane, as the screens see it.
    pub fn state(&self) -> kairos_server::ThreadState {
        self.manager.thread_state()
    }

    /// Waits until `done` holds for the state, at most `wait`.
    pub async fn until(
        &self,
        wait: Duration,
        done: impl Fn(&kairos_server::ThreadState) -> bool,
    ) -> bool {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if done(&self.state()) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// The messages of a job's transcript as JSON text, for searching what reached it.
    pub fn job_transcript(&self, id: &str) -> String {
        fs::read_to_string(self.data.join("workspaces").join(id).join("transcript.json"))
            .unwrap_or_default()
    }

    /// Whether the job `id` has ended (its report is in the thread).
    pub fn job_ended(&self, id: &str) -> bool {
        self.entries().iter().any(|entry| {
            entry.job.as_deref() == Some(id) && matches!(entry.event, TaskEvent::Finished { .. })
        })
    }
}
