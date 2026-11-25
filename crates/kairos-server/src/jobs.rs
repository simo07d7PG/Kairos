//! The assistant: the thread, the desk and the job lane, and what they keep on disk.
//!
//! The owner writes in the thread; each message is a wake, and the desk (one consumer, see
//! `desk.rs`) answers it. Longer work goes to the job lane: one job runs at a time on
//! `agent::run`, the next waits in line. A job's questions, approvals and checkpoints are
//! cards on disk; a parked job has ended its run and frees the lane, and his answer puts it
//! back in line with his words. Nothing waits in memory, so a restart loses no message and no
//! card.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak},
    time::{Duration, SystemTime},
};

use chrono::{DateTime, TimeZone, Utc};
use kairos_core::{
    Config, DataDirs,
    agent::{self, Lane, Outcome, Settings, Task, Transcript},
    config::Effort,
    notify::Kind as NoticeKind,
    proactive::{schedule::Due, schedules::ScheduleStore},
    prompt,
    rules::RuleStore,
    security::{self, LogEntry},
    task_lock::TaskLock,
    toolbox::Toolbox,
};
use kairos_desktop::Desktop;
use kairos_llm::Client;
use kairos_tools::trust;
use serde::Serialize;
use tokio::{sync::watch, task::JoinHandle};

use crate::{
    activity::Activity,
    attachments::{self, ATTACHMENTS_DIR, AttachmentInfo, Staging, Upload, UploadError},
    changes,
    desk::Desk,
    events::{
        PlanStep, QueuedMessage, ReportView, Status, TaskError, TaskEvent, TaskKind, TaskSnapshot,
        TaskSummary,
    },
    host::{self, JobHost},
    pending::{self, Answer, Ask, Pending, PendingStore},
    rules_api::Remember,
    store::{self, FollowUp, JobState, TaskEntry},
    thread::{Speaker, ThreadStore},
    wake::{WakeKind, WakeQueue},
};

/// Builds a Claude client, or explains why it cannot.
pub type ClientFactory = Arc<dyn Fn() -> Result<Client, String> + Send + Sync>;

const MAX_MESSAGE_CHARS: usize = 50_000;
/// Words of the owner that may wait for a running job.
const MAX_QUEUED: usize = 10;
/// Thread messages a job opens with.
const JOB_RECENT: usize = 20;
/// How often promises are looked at.
const SCHEDULER_EVERY: Duration = Duration::from_secs(15);

/// The config file and what is in effect: `saved` is the file's content,
/// `running` what this process uses (settings that need a restart differ
/// until then).
#[derive(Debug, Clone)]
pub struct ConfigState {
    pub path: PathBuf,
    pub saved: Config,
    pub running: Config,
}

/// The job lane, the desk and the cards, as the screens show them.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreadState {
    pub desk: DeskView,
    /// The job at work first, then the ones parked on the owner, then the line.
    pub jobs: Vec<JobView>,
    /// Cards waiting for the owner, oldest first.
    pub pending: Vec<PendingView>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeskView {
    /// The desk is answering.
    pub busy: bool,
    /// Wakes waiting for the desk, the one it handles included.
    #[cfg_attr(test, ts(type = "number"))]
    pub waiting: usize,
    /// The tool it is using, if any.
    #[cfg_attr(test, ts(optional = nullable))]
    pub step: Option<StepView>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepView {
    pub name: String,
    pub summary: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JobView {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub status: Status,
    pub created_at: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub started_at: Option<String>,
    pub plan: Vec<PlanStep>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub step: Option<StepView>,
    /// The newest screenshot, a file name in its screens folder.
    #[cfg_attr(test, ts(optional = nullable))]
    pub screen: Option<String>,
    pub cost_usd: f64,
    /// Words of the owner waiting to reach it.
    pub queued: Vec<QueuedMessage>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PendingView {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    /// `A-7` or `Q-3`.
    pub label: String,
    /// `approval`, `question` or `checkpoint`.
    pub kind: String,
    /// The action, the question, or the checkpoint sentence.
    pub text: String,
    /// The job it belongs to; none for the desk's own.
    #[cfg_attr(test, ts(optional = nullable))]
    pub job: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub job_title: Option<String>,
    pub created_at: String,
}

pub struct TaskManager {
    /// Applied to runs that start later; a run keeps the settings it began with.
    settings: RwLock<Arc<Settings>>,
    toolbox: RwLock<Arc<Toolbox>>,
    /// Screen control, when this PC supports it (whether or not it is on).
    desktop_capable: Option<Arc<dyn Desktop>>,
    /// The WSL distro, when there is one (whether or not the setting is on).
    wsl_capable: Option<kairos_tools::wsl::Wsl>,
    dirs: DataDirs,
    default_workdir: PathBuf,
    client: ClientFactory,
    config: Mutex<Option<ConfigState>>,
    rules: RuleStore,
    staging: Staging,
    tasks: Mutex<Vec<Arc<TaskEntry>>>,
    /// Lets work that ends start what comes next.
    me: OnceLock<Weak<TaskManager>>,
    activity: Arc<Activity>,
    thread: ThreadStore,
    pending: PendingStore,
    wakes: WakeQueue,
    desk: Desk,
    /// Bumped whenever the job lane, the desk or the cards change.
    state: watch::Sender<u64>,
    /// Set once the server starts to close: event streams end and no job starts.
    closing: watch::Sender<bool>,
    /// One pass over the promises at a time, so an occurrence is never handled twice.
    scheduler: Mutex<()>,
    /// One job is started at a time.
    lane: Mutex<()>,
}

impl TaskManager {
    pub fn new(
        settings: Settings,
        toolbox: Toolbox,
        dirs: DataDirs,
        default_workdir: PathBuf,
        client: ClientFactory,
    ) -> Self {
        let activity = Arc::new(Activity::new());
        // Record what the protected files hold now, so a later change can be told from his own.
        security::register(&dirs, None);
        let staging = Staging::new(dirs.root.join("uploads"));
        staging.sweep();
        let desktop_capable = toolbox.desktop.clone().or_else(|| {
            Some(kairos_desktop::current())
                .filter(|d| d.support() == kairos_desktop::Support::Ready)
        });
        let thread = ThreadStore::load(&dirs.root);
        let pending = PendingStore::load(&dirs.root);
        let wakes = WakeQueue::load(&dirs.root);
        let desk = Desk::new(&dirs.root);
        let toolbox = Toolbox { jobs: true, ..toolbox };
        let manager = Self {
            settings: RwLock::new(Arc::new(settings)),
            wsl_capable: toolbox.wsl.clone(),
            toolbox: RwLock::new(Arc::new(toolbox)),
            desktop_capable,
            rules: RuleStore::new(&dirs.root),
            default_workdir,
            client,
            config: Mutex::new(None),
            staging,
            tasks: Mutex::new(Vec::new()),
            me: OnceLock::new(),
            activity,
            thread,
            pending,
            wakes,
            desk,
            state: watch::channel(0).0,
            closing: watch::channel(false).0,
            scheduler: Mutex::new(()),
            lane: Mutex::new(()),
            dirs,
        };
        manager.load();
        manager
    }

    /// Loads the stored runs. A job that was running when the process went away comes back
    /// interrupted, in its log and in the thread; a queued or parked job keeps its place.
    fn load(&self) {
        let mut entries = Vec::new();
        for loaded in store::load_saved(&self.dirs.workspaces) {
            let interrupted = loaded.snapshot.task.kind == TaskKind::Job
                && loaded.snapshot.task.status == Status::Running;
            let entry =
                TaskEntry::new(loaded.snapshot, loaded.job, loaded.dir, self.activity.clone());
            if interrupted {
                let finished = TaskEvent::Finished {
                    status: Status::Interrupted,
                    message: RESTART_MESSAGE.to_owned(),
                    answer: None,
                    transcript: store::transcript_path(&entry.dir),
                    report: None,
                    reason: None,
                };
                let (id, title) = {
                    let mut state = entry.lock();
                    state.summary.status = Status::Interrupted;
                    state.summary.finished_at = Some(chrono::Local::now().to_rfc3339());
                    state.log.push(finished.clone());
                    (state.summary.id.clone(), state.summary.title.clone())
                };
                entry.save();
                self.thread.append(Speaker::Job, Some(&id), finished);
                tracing::info!(%id, %title, "job interrupted by a restart");
            }
            entry.report_status();
            entries.push(entry);
        }
        // Cards of work that is gone or ended cannot be answered usefully.
        for card in self.pending.open() {
            if card.owner == pending::DESK {
                continue;
            }
            let alive = entries.iter().any(|entry| {
                let state = entry.lock();
                state.summary.id == card.owner && state.summary.status.is_active()
            });
            if !alive {
                self.pending.close_for(&card.owner);
            }
        }
        *self.tasks() = entries;
    }

    pub(crate) fn client_factory(&self) -> &ClientFactory {
        &self.client
    }

    /// Events worth telling the owner about, run counts and screen use.
    pub fn activity(&self) -> &Arc<Activity> {
        &self.activity
    }

    pub fn thread(&self) -> &ThreadStore {
        &self.thread
    }

    pub(crate) fn pending(&self) -> &PendingStore {
        &self.pending
    }

    pub(crate) fn wakes(&self) -> &WakeQueue {
        &self.wakes
    }

    pub(crate) fn desk(&self) -> &Desk {
        &self.desk
    }

    /// Bumps the state the screens follow.
    pub(crate) fn state_changed(&self) {
        self.state.send_modify(|version| *version += 1);
    }

    pub(crate) fn state_watch(&self) -> watch::Receiver<u64> {
        self.state.subscribe()
    }

    /// The server is closing: every event stream ends, so the HTTP server's graceful shutdown
    /// is not held open by a page that follows the thread, and no job starts any more.
    pub fn begin_shutdown(&self) {
        if !self.closing.send_replace(true) {
            tracing::info!("server closing");
        }
    }

    pub fn is_closing(&self) -> bool {
        *self.closing.borrow()
    }

    /// Completes once the server is closing (or the manager is gone).
    pub(crate) fn closed(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut closing = self.closing.subscribe();
        async move {
            let _ = closing.wait_for(|closing| *closing).await;
        }
    }

    /// Lets work that ends start what comes next. Called once, where the manager is put in
    /// an `Arc`.
    pub fn bind(self: &Arc<Self>) {
        let _ = self.me.set(Arc::downgrade(self));
    }

    fn me(&self) -> Option<Arc<TaskManager>> {
        self.me.get().and_then(Weak::upgrade)
    }

    /// Starts the desk's consumer, the promise scheduler and the line of jobs. They run
    /// until the handles are aborted.
    pub fn spawn_loops(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        self.bind();
        self.start_next();
        let desk = {
            let manager = self.clone();
            tokio::spawn(async move { manager.desk_loop().await })
        };
        let scheduler = {
            let manager = self.clone();
            tokio::spawn(async move {
                loop {
                    manager.scheduler_tick(Utc::now(), &chrono::Local);
                    tokio::time::sleep(SCHEDULER_EVERY).await;
                }
            })
        };
        vec![desk, scheduler]
    }

    /// Lets the settings screen edit the config file at `path`, which was loaded as `config`.
    #[must_use]
    pub fn with_config(self, config: Config, path: PathBuf) -> Self {
        security::register(&self.dirs, Some(&path));
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(ConfigState { path, saved: config.clone(), running: config });
        self
    }

    /// Sets whether this PC can control the screen, and with what, instead of asking the
    /// platform. Tests use it so they do not depend on the host.
    #[must_use]
    pub fn with_desktop_support(mut self, desktop: Option<Arc<dyn Desktop>>) -> Self {
        self.desktop_capable = desktop;
        self
    }

    /// Sets the WSL distro the PC has, which the `tools.wsl` setting then turns on or off.
    #[must_use]
    pub fn with_wsl_support(mut self, wsl: Option<kairos_tools::wsl::Wsl>) -> Self {
        self.wsl_capable = wsl;
        self
    }

    /// The toolbox new runs start from.
    pub fn toolbox(&self) -> Arc<Toolbox> {
        self.toolbox.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The settings new runs start from.
    pub fn settings(&self) -> Arc<Settings> {
        self.settings.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether this PC can control the screen at all.
    pub fn desktop_supported(&self) -> bool {
        self.desktop_capable.is_some()
    }

    pub fn rules(&self) -> &RuleStore {
        &self.rules
    }

    /// Adds an event to a run's log (and tells its viewers). Returns whether there is such a run.
    pub(crate) fn push_event(&self, id: &str, event: TaskEvent) -> bool {
        match self.find(id) {
            Ok(entry) => {
                entry.push_late(event);
                true
            }
            Err(_) => false,
        }
    }

    pub fn dirs(&self) -> &DataDirs {
        &self.dirs
    }

    /// The config file state, or `None` when settings cannot be edited here.
    pub fn config_state(&self) -> Option<ConfigState> {
        self.config.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Runs `change` on the current state; it writes the file and returns the new content.
    /// The part of it that can apply without a restart then applies to runs that start later.
    pub fn update_config<E>(
        &self,
        change: impl FnOnce(&ConfigState) -> Result<Config, E>,
    ) -> Option<Result<ConfigState, E>> {
        let mut guard = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        let state = guard.as_mut()?;
        let saved = match change(state) {
            Ok(saved) => saved,
            Err(error) => return Some(Err(error)),
        };
        let running = crate::config_api::live_merge(&state.running, &saved);
        *self.settings.write().unwrap_or_else(PoisonError::into_inner) =
            Arc::new(Settings::from_config(&running));
        self.rebuild_toolbox(&running);
        self.activity.set_settings(running.notifications.clone());
        state.saved = saved;
        state.running = running;
        Some(Ok(state.clone()))
    }

    fn rebuild_toolbox(&self, config: &Config) {
        let mut toolbox = (*self.toolbox()).clone();
        toolbox.web = config.tools.web;
        toolbox.memory = config.tools.memory.then(|| self.dirs.memories.clone());
        toolbox.skills = config.tools.skills.then(|| self.dirs.skills.clone());
        toolbox.desktop = config.tools.desktop.then(|| self.desktop_capable.clone()).flatten();
        toolbox.wsl = match config.tools.wsl {
            kairos_core::config::WslMode::Auto => self.wsl_capable.clone(),
            kairos_core::config::WslMode::Off => None,
        };
        // The connected services follow the config without a restart.
        if let Some(connections) = &toolbox.mcp {
            connections.sync(config);
        }
        *self.toolbox.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(toolbox);
    }

    /// The settings of a lane: the desk answers at low effort, a job at the configured one.
    pub(crate) fn settings_for(&self, lane: Lane) -> Settings {
        let mut settings = (*self.settings()).clone();
        if lane == Lane::Desk {
            settings.effort = Effort::Low;
        }
        settings
    }

    pub fn data_dir(&self) -> &Path {
        &self.dirs.root
    }

    pub fn default_workdir(&self) -> &PathBuf {
        &self.default_workdir
    }

    /// Stores one uploaded file until a message carries it into the thread.
    pub fn upload(&self, name: &str, bytes: &[u8]) -> Result<Upload, TaskError> {
        self.staging.stage(name, bytes).map_err(upload_error)
    }

    /// The directory of `id`: a run's, or the thread's for `thread`.
    fn dir_of(&self, id: &str) -> Result<PathBuf, TaskError> {
        if id == THREAD_ID {
            return Ok(self.thread.dir().to_path_buf());
        }
        Ok(self.find(id)?.dir.clone())
    }

    /// An image or file attached in the thread (`thread`) or to an old conversation.
    pub fn attachment_file(&self, id: &str, name: &str) -> Result<PathBuf, TaskError> {
        attachments::attachment_path(&self.dir_of(id)?, name).ok_or(TaskError::NotFound)
    }

    /// A screenshot saved for a job, if `name` is one of its files.
    pub fn screen_file(&self, id: &str, name: &str) -> Result<PathBuf, TaskError> {
        let entry = self.find(id)?;
        screen_path(&entry.dir, name).ok_or(TaskError::NotFound)
    }

    /// The file or folder to open for a run (or the thread). Only places inside its working
    /// folder or its own directory qualify, after links are resolved.
    pub fn open_target(&self, id: &str, path: Option<&str>) -> Result<PathBuf, TaskError> {
        let (workdir, own) = if id == THREAD_ID {
            (self.default_workdir.clone(), self.thread.dir().to_path_buf())
        } else {
            let entry = self.find(id)?;
            let workdir = PathBuf::from(&entry.lock().summary.workdir);
            (workdir, entry.dir.clone())
        };
        let wanted = match path.map(str::trim).filter(|p| !p.is_empty()) {
            Some(path) => workdir.join(path),
            None => workdir.clone(),
        };
        let resolved = wanted.canonicalize().map_err(|_| {
            TaskError::BadRequest(
                "해당 파일이나 폴더가 없어요. 지워졌거나 옮겨졌을 수 있어요.".to_owned(),
            )
        })?;
        let allowed = [workdir.canonicalize().ok(), own.canonicalize().ok()];
        if !allowed.iter().flatten().any(|root| resolved.starts_with(root)) {
            return Err(TaskError::Forbidden(
                "작업 폴더 밖에 있는 파일은 열 수 없어요.".to_owned(),
            ));
        }
        Ok(store::strip_verbatim(resolved))
    }

    /// Whether a client can be built, i.e. an API key is available.
    pub fn client_available(&self) -> bool {
        (self.client)().is_ok()
    }

    fn tasks(&self) -> MutexGuard<'_, Vec<Arc<TaskEntry>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, id: &str) -> Result<Arc<TaskEntry>, TaskError> {
        self.tasks()
            .iter()
            .find(|entry| entry.lock().summary.id == id)
            .cloned()
            .ok_or(TaskError::NotFound)
    }

    /// Every stored run, newest first.
    pub fn list(&self) -> Vec<TaskSummary> {
        self.tasks().iter().rev().map(|entry| entry.lock().summary.clone()).collect()
    }

    /// What 기록 lists: the old conversations and the jobs that ended, newest first.
    pub fn records(&self) -> Vec<TaskSummary> {
        self.list().into_iter().filter(|task| !task.status.is_active()).collect()
    }

    pub fn snapshot(&self, id: &str) -> Result<TaskSnapshot, TaskError> {
        Ok(self.find(id)?.snapshot())
    }

    /// The log so far and a receiver for later events, with nothing lost or repeated.
    pub fn subscribe(
        &self,
        id: &str,
    ) -> Result<(TaskSnapshot, tokio::sync::broadcast::Receiver<TaskEvent>), TaskError> {
        Ok(self.find(id)?.subscribe())
    }

    // ----- the thread ---------------------------------------------------------------------

    /// He writes in the thread: the message is stored with its files, then wakes the desk.
    /// Returns its number in the thread.
    pub fn post_message(&self, text: &str, uploads: &[String]) -> Result<u64, TaskError> {
        let text = checked_message(text)?;
        (self.client)().map_err(TaskError::Unavailable)?;
        let staged = self.staging.find(uploads).map_err(upload_error)?;
        let attached = self
            .staging
            .claim(staged, &self.thread.dir().join(ATTACHMENTS_DIR))
            .map_err(upload_error)?;
        let files: Vec<AttachmentInfo> = attached.iter().map(|file| file.info.clone()).collect();
        let event = TaskEvent::UserMessage {
            text: text.clone(),
            attachments: files.clone(),
            steered: false,
        };
        let seq = self.thread.append(Speaker::Owner, None, event).unwrap_or(0);
        self.wakes.push(WakeKind::Owner { seq, text, attachments: files });
        self.state_changed();
        Ok(seq)
    }

    /// The job lane, the desk and the cards.
    pub fn thread_state(&self) -> ThreadState {
        let mut jobs: Vec<JobView> = self
            .tasks()
            .iter()
            .filter_map(|entry| {
                let state = entry.lock();
                (state.summary.kind == TaskKind::Job && state.summary.status.is_active()).then(
                    || JobView {
                        id: state.summary.id.clone(),
                        title: state.summary.title.clone(),
                        goal: state.summary.prompt.clone(),
                        status: state.summary.status,
                        created_at: state.summary.created_at.clone(),
                        started_at: state.summary.started_at.clone(),
                        plan: state.plan.clone(),
                        step: state
                            .step
                            .clone()
                            .filter(|_| state.summary.status == Status::Running)
                            .map(|(name, summary)| StepView { name, summary }),
                        screen: state.screen.clone(),
                        cost_usd: state.summary.cost_usd,
                        queued: state.queued.clone(),
                    },
                )
            })
            .collect();
        let rank = |status: Status| match status {
            Status::Running => 0,
            Status::WaitingApproval | Status::WaitingAnswer => 1,
            _ => 2,
        };
        jobs.sort_by(|a, b| {
            rank(a.status).cmp(&rank(b.status)).then(a.created_at.cmp(&b.created_at))
        });
        let pending = self
            .pending
            .open()
            .iter()
            .map(|card| {
                let job = (card.owner != pending::DESK).then(|| card.owner.clone());
                let job_title = job
                    .as_ref()
                    .and_then(|id| self.find(id).ok())
                    .map(|entry| entry.lock().summary.title.clone());
                let (kind, text) = match &card.ask {
                    Ask::Approval { action, .. } => ("approval", action.clone()),
                    Ask::Question { question } => ("question", question.clone()),
                    Ask::Checkpoint { won, .. } => ("checkpoint", checkpoint_sentence(*won)),
                };
                PendingView {
                    id: card.id,
                    label: card.label(),
                    kind: kind.to_owned(),
                    text,
                    job,
                    job_title,
                    created_at: card.created_at.clone(),
                }
            })
            .collect();
        ThreadState {
            desk: DeskView {
                busy: self.desk.busy(),
                waiting: self.wakes.waiting(),
                step: self.desk.step().map(|(name, summary)| StepView { name, summary }),
            },
            jobs,
            pending,
        }
    }

    /// What the desk's now-block says after the time: the job lane, the cards, due promises.
    pub(crate) fn situation(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let state = self.thread_state();
        if state.jobs.is_empty() {
            lines.push("Job lane: nothing running or waiting.".to_owned());
        }
        for job in &state.jobs {
            let mut line =
                format!("Job {} \"{}\": {}", job.id, job.title, host::status_word(job.status));
            if let Some(started) = job.started_at.as_deref().and_then(local_time) {
                line.push_str(&format!(" since {started}"));
            }
            let done =
                job.plan.iter().filter(|s| s.status == crate::events::PlanStatus::Done).count();
            if let Some(current) =
                job.plan.iter().find(|s| s.status == crate::events::PlanStatus::InProgress)
            {
                line.push_str(&format!(
                    "; plan step {} of {}: \"{}\"",
                    done + 1,
                    job.plan.len(),
                    current.text
                ));
            }
            if let Some(step) = &job.step {
                line.push_str(&format!("; now using {}: {}", step.name, clip(&step.summary, 160)));
            }
            if !job.queued.is_empty() {
                line.push_str(&format!(
                    "; {} message(s) of the owner waiting for it",
                    job.queued.len()
                ));
            }
            lines.push(format!("{line}."));
        }
        for card in &state.pending {
            let whose = card
                .job_title
                .as_ref()
                .map_or_else(|| "the desk".to_owned(), |t| format!("job \"{t}\""));
            lines.push(format!(
                "Waiting for the owner: {} ({}) of {whose}: {}. He answers on its card; do not repeat it.",
                card.label,
                card.kind,
                clip(&card.text, 200)
            ));
        }
        let now = Utc::now();
        for schedule in ScheduleStore::new(&self.dirs.root).list() {
            if !schedule.enabled {
                continue;
            }
            if let Some(next) = schedule.next_run(&chrono::Local)
                && next - now < chrono::Duration::hours(24)
            {
                lines.push(format!(
                    "Promise due {}: \"{}\".",
                    next.with_timezone(&chrono::Local).format("%m-%d %H:%M"),
                    schedule.name
                ));
            }
        }
        lines
    }

    // ----- jobs ---------------------------------------------------------------------------

    /// Opens a job for `goal` (see [`TaskManager::start_job`]) and says what the desk is told.
    pub fn open_job(&self, goal: &str, done_when: &str) -> Result<String, TaskError> {
        let (summary, ahead) = self.enqueue_job(goal, done_when)?;
        let id = summary.id;
        Ok(if ahead == 0 {
            format!(
                "Job {id} started. It works on its own; its questions and report reach the owner directly."
            )
        } else {
            format!(
                "Job {id} is waiting in line behind {ahead} job(s); it starts when the lane is free."
            )
        })
    }

    /// Opens a job for `goal`: it starts now if the lane is free, or waits in line. The opener
    /// is built from the thread when it starts.
    pub fn start_job(&self, goal: &str, done_when: &str) -> Result<TaskSummary, TaskError> {
        Ok(self.enqueue_job(goal, done_when)?.0)
    }

    fn enqueue_job(&self, goal: &str, done_when: &str) -> Result<(TaskSummary, usize), TaskError> {
        let goal = goal.trim();
        if goal.is_empty() {
            return Err(TaskError::BadRequest("`goal` is empty.".to_owned()));
        }
        fs::create_dir_all(&self.default_workdir).map_err(|error| {
            TaskError::Unavailable(format!(
                "cannot create {}: {error}",
                self.default_workdir.display()
            ))
        })?;
        let workdir = self
            .default_workdir
            .canonicalize()
            .map(store::strip_verbatim)
            .unwrap_or_else(|_| self.default_workdir.clone());
        let now = chrono::Local::now();
        let mut tasks = self.tasks();
        let mut number = tasks.len() + 1;
        let id = loop {
            let id = format!("{}-{number:04}", now.format("%Y%m%d-%H%M%S"));
            let taken = tasks.iter().any(|entry| entry.lock().summary.id == id)
                || self.dirs.workspaces.join(&id).exists();
            if !taken {
                break id;
            }
            number += 1;
        };
        let dir = self.dirs.workspaces.join(&id);
        fs::create_dir_all(&dir).map_err(|error| {
            TaskError::Unavailable(format!("cannot create {}: {error}", dir.display()))
        })?;
        let summary = TaskSummary {
            id: id.clone(),
            kind: TaskKind::Job,
            prompt: goal.to_owned(),
            title: store::default_title(goal),
            workdir: workdir.display().to_string(),
            status: Status::Queued,
            created_at: now.to_rfc3339(),
            turns: 0,
            cost_usd: 0.0,
            attachments: Vec::new(),
            done_when: done_when.trim().to_owned(),
            started_at: None,
            finished_at: None,
        };
        let job =
            JobState { queued_at: Some(now.to_rfc3339()), fresh: true, ..JobState::default() };
        let entry = TaskEntry::new(
            TaskSnapshot {
                task: summary.clone(),
                events: Vec::new(),
                plan: Vec::new(),
                queued: Vec::new(),
            },
            job,
            dir,
            self.activity.clone(),
        );
        entry.save();
        entry.report_status();
        let ahead = tasks
            .iter()
            .filter(|other| {
                let state = other.lock();
                state.summary.kind == TaskKind::Job
                    && matches!(state.summary.status, Status::Running | Status::Queued)
            })
            .count();
        tasks.push(entry);
        drop(tasks);
        self.thread.append(
            Speaker::Job,
            Some(&id),
            TaskEvent::Job {
                job: id.clone(),
                title: summary.title.clone(),
                state: "queued".to_owned(),
            },
        );
        self.state_changed();
        self.start_next();
        tracing::info!(%id, "job opened");
        Ok((summary, ahead))
    }

    /// Passes his words, as they are, to the job at work (or the one parked on him, or the
    /// first in line).
    pub fn tell_job(&self, text: &str, files: &[AttachmentInfo]) -> Result<String, TaskError> {
        let target = self.current_job().ok_or_else(|| {
            TaskError::Conflict("No job is running, waiting or in line.".to_owned())
        })?;
        let (id, title, status) = {
            let state = target.lock();
            (state.summary.id.clone(), state.summary.title.clone(), state.summary.status)
        };
        if status == Status::Running {
            let mut state = target.lock();
            if state.queued.len() >= MAX_QUEUED {
                return Err(TaskError::Conflict(
                    "Too many messages are waiting for the job.".to_owned(),
                ));
            }
            let message = QueuedMessage {
                id: store::next_message_id(&target),
                text: text.to_owned(),
                attachments: files.to_vec(),
            };
            state.queued.push(message);
            let queued = state.queued.clone();
            drop(state);
            target.live(TaskEvent::Queue { messages: queued });
        } else {
            target.lock().job.follow_ups.push(FollowUp {
                text: format!("{}\n\n{text}", host::OWNER_THROUGH_DESK),
                owner: true,
            });
            target.save();
        }
        self.thread.append(
            Speaker::Job,
            Some(&id),
            TaskEvent::Job { job: id.clone(), title, state: "told".to_owned() },
        );
        self.state_changed();
        Ok(match status {
            Status::Running => {
                format!("Passed to job {id}, word for word; it reads it at its next step.")
            }
            _ => format!("Kept for job {id}, word for word; it reads it when it runs again."),
        })
    }

    /// The job his words are for: the one at work, else the one parked on him, else the first
    /// in line.
    fn current_job(&self) -> Option<Arc<TaskEntry>> {
        let tasks = self.tasks();
        let jobs: Vec<&Arc<TaskEntry>> = tasks.iter().filter(|entry| entry.is_job()).collect();
        let with = |wanted: &[Status]| {
            jobs.iter()
                .find(|entry| wanted.contains(&entry.lock().summary.status))
                .map(|e| (*e).clone())
        };
        with(&[Status::Running])
            .or_else(|| with(&[Status::WaitingApproval, Status::WaitingAnswer]))
            .or_else(|| with(&[Status::Queued]))
    }

    /// Starts the first job in line when none is at work.
    pub(crate) fn start_next(&self) {
        let failed = {
            let _one = self.lane.lock().unwrap_or_else(PoisonError::into_inner);
            self.start_first()
        };
        // Ended outside the lock: ending a job starts the next one.
        if let Some((entry, finished)) = failed {
            self.end_job(&entry, finished);
        }
    }

    /// Starts the first job in line; a job that cannot start comes back with its end.
    fn start_first(&self) -> Option<(Arc<TaskEntry>, TaskEvent)> {
        if self.is_closing() {
            return None; // A queued job keeps its place for the next start.
        }
        let next = {
            let tasks = self.tasks();
            if tasks.iter().any(|entry| entry.lock().summary.status == Status::Running) {
                return None;
            }
            let mut queued: Vec<(String, Arc<TaskEntry>)> = tasks
                .iter()
                .filter_map(|entry| {
                    let state = entry.lock();
                    (state.summary.kind == TaskKind::Job && state.summary.status == Status::Queued)
                        .then(|| (state.job.queued_at.clone().unwrap_or_default(), entry.clone()))
                })
                .collect();
            queued.sort_by(|a, b| a.0.cmp(&b.0));
            queued.into_iter().next().map(|(_, entry)| entry)
        };
        let entry = next?;
        let manager = self.me()?;
        let error = manager.run_job(&entry).err()?;
        let message = error_text(&error);
        tracing::warn!(%message, "cannot start a job");
        // `end_job` records only into a run that is going.
        entry.lock().summary.status = Status::Running;
        let finished = TaskEvent::Finished {
            status: Status::Failed,
            message: format!("일을 시작하지 못했어요: {message}"),
            answer: None,
            transcript: None,
            report: None,
            reason: None,
        };
        Some((entry, finished))
    }

    /// Runs a job: from its opener the first time, from its transcript with what waited for
    /// it afterwards.
    fn run_job(self: &Arc<Self>, entry: &Arc<TaskEntry>) -> Result<(), TaskError> {
        let client = (self.client)().map_err(TaskError::Unavailable)?;
        let lock = acquire_lock(&entry.dir)?;
        let (summary, job) = {
            let state = entry.lock();
            (state.summary.clone(), state.job.clone())
        };
        let workdir = PathBuf::from(&summary.workdir);
        let settings = self.settings_for(Lane::Job);
        let toolbox = self.toolbox();
        let transcript = entry.dir.join(Transcript::FILE);
        let (opener, extra, resume) = if job.fresh || !transcript.exists() {
            let (opener, extra) = self.job_opener(&settings, &toolbox, &workdir, &summary);
            (Some(opener), extra, None)
        } else {
            let resume = Transcript::load(&entry.dir)
                .map_err(|error| TaskError::Unavailable(format!("cannot read the job: {error}")))?
                .into_resume();
            let words: Vec<String> = job.follow_ups.iter().map(|f| f.text.clone()).collect();
            let resume =
                if words.is_empty() { resume } else { resume.with_follow_up(words.join("\n\n")) };
            (None, Vec::new(), Some(resume))
        };
        let resumed = resume.is_some();
        let run = {
            let mut state = entry.lock();
            state.run += 1;
            state.run_lock = Some(lock);
            state.summary.status = Status::Running;
            state.summary.started_at = Some(chrono::Local::now().to_rfc3339());
            state.summary.finished_at = None;
            let owner_words: Vec<String> =
                state.job.follow_ups.iter().filter(|f| f.owner).map(|f| f.text.clone()).collect();
            state.job.follow_ups.clear();
            state.job.fresh = false;
            state.step = None;
            drop(state);
            for words in owner_words {
                let text = words
                    .strip_prefix(host::OWNER_THROUGH_DESK)
                    .unwrap_or(&words)
                    .trim()
                    .to_owned();
                entry.push(TaskEvent::UserMessage { text, attachments: Vec::new(), steered: true });
            }
            entry.lock().run
        };
        if resumed {
            entry.push(TaskEvent::Resumed);
        }
        entry.save();
        entry.report_status();
        let id = summary.id.clone();
        self.thread.append(
            Speaker::Job,
            Some(&id),
            TaskEvent::Job {
                job: id.clone(),
                title: summary.title.clone(),
                state: if resumed { "resumed" } else { "started" }.to_owned(),
            },
        );
        self.state_changed();
        let manager = self.clone();
        let task_entry = entry.clone();
        let dirs = self.dirs.clone();
        let earlier = resume.as_ref().map_or(0, |resume| resume.messages.len());
        let started = SystemTime::now();
        let handle = tokio::spawn(async move {
            let host = JobHost { manager: manager.clone(), entry: task_entry.clone() };
            let task = Task {
                id: Some(&id),
                resume,
                opener,
                extra,
                lane: Lane::Job,
                checkpoint_usd: job.checkpoint_usd,
                ..Task::new(JOB_START, &workdir)
            };
            let result = agent::run(&client, &settings, &toolbox, &host, &dirs, task).await;
            if task_entry.lock().run != run {
                return; // Stopped meanwhile.
            }
            task_entry.lock().run_lock = None;
            let dir = task_entry.dir.clone();
            let files = tokio::task::spawn_blocking(move || {
                let edited = Transcript::load(&dir)
                    .map(|t| changes::edited_paths(&t.messages[earlier.min(t.messages.len())..]))
                    .unwrap_or_default();
                changes::collect(&workdir, started, &edited)
            })
            .await
            .unwrap_or_default();
            if task_entry.lock().run != run {
                return;
            }
            if !files.is_empty() {
                task_entry.push(TaskEvent::FilesChanged { files });
            }
            manager.job_ended(&task_entry, result);
        });
        entry.lock().abort = Some(handle.abort_handle());
        Ok(())
    }

    /// The job's opener: the environment, the profile, the last messages of the thread as they
    /// were said, the files attached there, the goal. Images attached there come along.
    fn job_opener(
        &self,
        settings: &Settings,
        toolbox: &Toolbox,
        workdir: &Path,
        summary: &TaskSummary,
    ) -> (String, Vec<kairos_llm::Block>) {
        let env = agent::environment_text(settings, toolbox, workdir);
        let said = self.thread.recent_said(JOB_RECENT);
        let quoted: Vec<prompt::Quoted<'_>> =
            said.iter().map(|s| prompt::Quoted { at: &s.at, who: s.who, text: &s.text }).collect();
        let mut infos: Vec<AttachmentInfo> = Vec::new();
        let (recent, _) = self.thread.window(None, JOB_RECENT * 4);
        for entry in recent {
            if let TaskEvent::UserMessage { attachments, .. } = entry.event {
                infos.extend(attachments);
            }
        }
        let files = attachments::describe(self.thread.dir(), &infos);
        let paths: Vec<String> = files.iter().map(|file| file.path.display().to_string()).collect();
        let profile = fs::read_to_string(self.dirs.root.join(PROFILE_FILE)).ok();
        let skills = agent::trusted_skills(toolbox);
        let opener = prompt::job_opener(&prompt::JobOpener {
            env: &env,
            profile: profile.as_deref(),
            skills: skills.as_deref(),
            recent: &quoted,
            files: &paths,
            goal: &summary.prompt,
            done_when: &summary.done_when,
        });
        let images: Vec<kairos_llm::Block> = attachments::claude_content(&files)
            .into_iter()
            .filter(|block| block.kind() == "image")
            .collect();
        (opener, images)
    }

    /// A job's run ended: its report goes to the thread as it is, a parked job waits for its
    /// cards, a checkpoint asks, and the next job starts.
    fn job_ended(&self, entry: &Arc<TaskEntry>, result: Result<agent::Report, agent::AgentError>) {
        let id = entry.id();
        let won_per_usd = self.settings().won_per_usd;
        if let Ok(report) = &result
            && let Outcome::Checkpoint { spent_usd } = report.outcome
        {
            let won = round_won(spent_usd * won_per_usd);
            let card = self.pending.park(&id, Ask::Checkpoint { spent_usd, won });
            let event = TaskEvent::ApprovalRequested {
                id: card.id,
                action: checkpoint_sentence(won),
                reasons: vec!["checkpoint".to_owned()],
                offer: None,
            };
            self.park_job(entry, event);
            return;
        }
        let open = self.pending.open_for(&id);
        let finished = finished_event(result);
        if !open.is_empty()
            && !matches!(finished, TaskEvent::Finished { status: Status::Failed, .. })
        {
            // Parked on him: the report stays in the job's log until the work ends for real.
            entry.push(finished);
            let status = if open.iter().any(|card| matches!(card.ask, Ask::Approval { .. })) {
                Status::WaitingApproval
            } else {
                Status::WaitingAnswer
            };
            self.set_waiting(entry, status);
            return;
        }
        self.end_job(entry, finished);
    }

    /// Parks a job on a card it did not raise itself (the checkpoint).
    fn park_job(&self, entry: &Arc<TaskEntry>, card: TaskEvent) {
        let (id, title) = {
            let state = entry.lock();
            (state.summary.id.clone(), state.summary.title.clone())
        };
        host::announce_event(&self.activity, &id, &title, &card);
        self.thread.append(Speaker::Job, Some(&id), card.clone());
        entry.push(card);
        self.set_waiting(entry, Status::WaitingAnswer);
    }

    fn set_waiting(&self, entry: &Arc<TaskEntry>, status: Status) {
        let (id, title) = {
            let mut state = entry.lock();
            state.summary.status = status;
            state.step = None;
            (state.summary.id.clone(), state.summary.title.clone())
        };
        entry.save();
        entry.report_status();
        self.thread.append(
            Speaker::Job,
            Some(&id),
            TaskEvent::Job { job: id.clone(), title, state: "waiting".to_owned() },
        );
        self.state_changed();
        self.start_next();
    }

    /// Ends a job: the report goes into its log and, as it is, into the thread; the desk takes
    /// note; the next job starts.
    fn end_job(&self, entry: &Arc<TaskEntry>, finished: TaskEvent) {
        let (id, title) = {
            let mut state = entry.lock();
            state.summary.finished_at = Some(chrono::Local::now().to_rfc3339());
            state.run_lock = None;
            state.abort = None;
            state.step = None;
            (state.summary.id.clone(), state.summary.title.clone())
        };
        let note = wake_note(&id, &title, &finished);
        host::announce_event(&self.activity, &id, &title, &finished);
        entry.push(finished.clone());
        self.thread.append(Speaker::Job, Some(&id), finished);
        self.pending.close_for(&id);
        self.wakes.push(WakeKind::JobReport { job: id, text: note });
        self.state_changed();
        self.start_next();
    }

    /// He approved or declined card `id`.
    pub fn approve(
        &self,
        id: u64,
        approved: bool,
        remember: Option<Remember>,
    ) -> Result<(), TaskError> {
        let card = self.pending.get(id).ok_or(TaskError::NotFound)?;
        if let (Ask::Approval { offer, .. }, Some(wanted)) = (&card.ask, remember) {
            let allowed = match (offer, wanted) {
                (None, _) => false,
                (Some(_), Remember::Task) => true,
                (Some(offer), Remember::Always) => offer.always,
            };
            if !allowed {
                return Err(TaskError::BadRequest(
                    "이 요청은 규칙으로 기억할 수 없어요. 이번 한 번만 허용해 주세요.".to_owned(),
                ));
            }
        }
        if matches!(card.ask, Ask::Question { .. }) {
            return Err(TaskError::Conflict("질문에는 답을 적어 주세요.".to_owned()));
        }
        let answer = if approved { Answer::Approved { remember } } else { Answer::Denied };
        let card = self.pending.resolve(id, answer)?;
        let resolved = TaskEvent::ApprovalResolved { id, approved, remember };
        self.thread.append(Speaker::Owner, owner_job(&card).as_deref(), resolved.clone());
        let words = match &card.ask {
            Ask::Approval { action, .. } if approved => format!(
                "[Kairos] The owner approved {} ({}). It is allowed once: make the same call again now.",
                card.label(),
                clip(action, 300)
            ),
            Ask::Approval { action, .. } => format!(
                "[Kairos] The owner declined {} ({}). Do not try it again; take another way, or report what is blocked.",
                card.label(),
                clip(action, 300)
            ),
            Ask::Checkpoint { won, .. } if approved => format!(
                "[Kairos] The owner said to go on (about ₩{} spent so far). Continue the work.",
                group_won(*won)
            ),
            Ask::Checkpoint { .. } | Ask::Question { .. } => String::new(),
        };
        self.after_answer(
            &card,
            resolved,
            words,
            matches!(card.ask, Ask::Checkpoint { .. }) && !approved,
        );
        Ok(())
    }

    /// He answered question `id` (an empty answer skips it).
    pub fn answer(&self, id: u64, text: &str) -> Result<(), TaskError> {
        let card = self.pending.get(id).ok_or(TaskError::NotFound)?;
        let Ask::Question { question } = &card.ask else {
            return Err(TaskError::Conflict("이 확인은 허용이나 거절로 답해 주세요.".to_owned()));
        };
        let text = Some(text.trim().to_owned()).filter(|t| !t.is_empty());
        let card = self.pending.resolve(id, Answer::Answered { text: text.clone() })?;
        let resolved = TaskEvent::QuestionAnswered { id, answer: text.clone() };
        self.thread.append(Speaker::Owner, owner_job(&card).as_deref(), resolved.clone());
        let words = match &text {
            Some(answer) => format!(
                "[Kairos] The owner answered {} (\"{}\"):\n\n{answer}",
                card.label(),
                clip(question, 300)
            ),
            None => format!(
                "[Kairos] The owner skipped {} (\"{}\"). Decide yourself and say in your report which choice you made.",
                card.label(),
                clip(question, 300)
            ),
        };
        self.after_answer(&card, resolved, words, false);
        Ok(())
    }

    /// A card was answered: a job's answer joins its next run (which starts once nothing else
    /// waits), the desk takes note, and the desk's own card wakes it.
    fn after_answer(&self, card: &Pending, resolved: TaskEvent, words: String, stop: bool) {
        let note = format!("[Kairos event] The owner answered card {}.", card.label());
        if card.owner == pending::DESK {
            let text = match &resolved {
                TaskEvent::ApprovalResolved { approved: true, .. } => format!(
                    "[Kairos event] The owner approved {}. It is allowed once now: make the same call again.",
                    card.label()
                ),
                _ => format!(
                    "[Kairos event] The owner declined {}. Do not try it again.",
                    card.label()
                ),
            };
            self.wakes.push(WakeKind::Decided { id: card.id, owner: card.owner.clone(), text });
            self.state_changed();
            return;
        }
        let Ok(entry) = self.find(&card.owner) else {
            self.state_changed();
            return;
        };
        entry.push_late(resolved);
        if stop {
            let finished = TaskEvent::Finished {
                status: Status::Stopped,
                message: "더 쓰지 말라고 하셔서 멈췄어요.".to_owned(),
                answer: None,
                transcript: store::transcript_path(&entry.dir),
                report: None,
                reason: None,
            };
            self.end_job(&entry, finished);
            return;
        }
        {
            let mut state = entry.lock();
            if !words.is_empty() {
                state.job.follow_ups.push(FollowUp { text: words, owner: false });
            }
            if let Ask::Checkpoint { spent_usd, .. } = card.ask {
                state.job.checkpoint_usd = Some(spent_usd + self.settings().per_task_usd);
            }
        }
        if self.pending.open_for(&card.owner).is_empty() && entry.lock().summary.status.is_waiting()
        {
            let mut state = entry.lock();
            state.summary.status = Status::Queued;
            // Back to the front of the line: it was there first.
            state.job.queued_at = Some(state.summary.created_at.clone());
        }
        entry.save();
        entry.report_status();
        self.wakes.push(WakeKind::Decided { id: card.id, owner: card.owner.clone(), text: note });
        self.state_changed();
        self.start_next();
    }

    /// Continues a job that was interrupted or stopped.
    pub fn resume(&self, id: &str) -> Result<TaskSummary, TaskError> {
        let entry = self.find(id)?;
        {
            let mut state = entry.lock();
            if state.summary.kind != TaskKind::Job {
                return Err(TaskError::Conflict("예전 대화는 기록으로만 볼 수 있어요.".to_owned()));
            }
            if !state.summary.status.is_resumable() {
                return Err(TaskError::Conflict("이어서 할 수 없는 일이에요.".to_owned()));
            }
            state.summary.status = Status::Queued;
            state.job.queued_at = Some(chrono::Local::now().to_rfc3339());
        }
        entry.save();
        entry.report_status();
        self.state_changed();
        self.start_next();
        Ok(entry.lock().summary.clone())
    }

    /// Stops a job: the one at work is killed, a waiting or queued one is ended.
    pub fn stop(&self, id: &str) -> Result<(), TaskError> {
        self.halt(id, Status::Stopped, "말씀대로 멈췄어요.")?;
        tracing::info!(%id, "job stopped");
        Ok(())
    }

    fn halt(&self, id: &str, status: Status, message: &str) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        {
            let mut state = entry.lock();
            if !state.summary.status.is_active() {
                return Err(TaskError::Conflict("이미 끝난 일이에요.".to_owned()));
            }
            if let Some(abort) = state.abort.take() {
                abort.abort();
            }
            state.run += 1;
            state.run_lock = None;
        }
        let finished = TaskEvent::Finished {
            status,
            message: message.to_owned(),
            answer: None,
            transcript: store::transcript_path(&entry.dir),
            report: None,
            reason: None,
        };
        if status == Status::Interrupted {
            // The app is closing: the job keeps its place and comes back interrupted.
            let mut state = entry.lock();
            state.summary.status = Status::Interrupted;
            state.log.push(finished.clone());
            drop(state);
            entry.save();
            self.thread.append(Speaker::Job, Some(id), finished);
            return Ok(());
        }
        self.end_job(&entry, finished);
        Ok(())
    }

    /// Stops the running job when the server shuts down; it comes back interrupted. Queued and
    /// parked jobs keep their place. The thread's open text is written.
    pub fn stop_all(&self) {
        self.begin_shutdown();
        let running: Vec<String> = self
            .tasks()
            .iter()
            .filter_map(|entry| {
                let state = entry.lock();
                (state.summary.status == Status::Running).then(|| state.summary.id.clone())
            })
            .collect();
        for id in running {
            let _ = self.halt(&id, Status::Interrupted, SHUTDOWN_MESSAGE);
        }
        self.thread.flush();
    }

    // ----- promises -----------------------------------------------------------------------

    /// One pass over the schedules: a promise that came due wakes the desk in the thread.
    pub fn scheduler_tick<Tz: TimeZone>(&self, now: DateTime<Utc>, tz: &Tz)
    where
        Tz::Offset: std::fmt::Display,
    {
        let _one_at_a_time = self.scheduler.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.schedules_trusted() {
            return;
        }
        let store = ScheduleStore::new(&self.dirs.root);
        for schedule in store.list() {
            let due = match schedule.due(now, tz) {
                Ok(due) => due,
                Err(error) => {
                    tracing::warn!(%error, id = %schedule.id, "invalid schedule rule");
                    continue;
                }
            };
            let at = match due {
                Due::Idle => continue,
                Due::Skip { at } => {
                    let _ = store.advance(&schedule.id, at, true, now);
                    continue;
                }
                Due::Fire { at, .. } => {
                    // Recorded first: a crash after this never fires the same occurrence again.
                    if store.advance(&schedule.id, at, false, now).is_err() {
                        continue;
                    }
                    at
                }
                Due::Retry => now,
            };
            let due_at = at.with_timezone(tz).format("%Y-%m-%d %H:%M").to_string();
            self.thread.append(
                Speaker::Host,
                None,
                TaskEvent::Notice {
                    title: format!("약속한 시간이에요: {}", schedule.name),
                    body: format!("{due_at} 약속"),
                },
            );
            self.wakes.push(WakeKind::FollowUp {
                schedule: schedule.id.clone(),
                name: schedule.name.clone(),
                prompt: schedule.prompt.clone(),
                due_at,
            });
            let _ = store.record_run(&schedule.id, now, Ok(THREAD_ID));
            self.state_changed();
        }
    }

    /// Whether the schedules file can be acted on: not after a change nobody announced.
    fn schedules_trusted(&self) -> bool {
        let file = self.config_state().map(|c| c.path).or_else(security::config_file);
        let watched = security::register(&self.dirs, file.as_deref());
        for report in trust::scan(&watched) {
            match report {
                trust::Report::Tampered(change) => {
                    security::record(
                        &self.dirs.root,
                        &LogEntry::new("tamper", change.kind, &change.files, None, Some(change.id)),
                    );
                    let text = format!(
                        "Kairos의 보호된 파일({})이 Kairos를 거치지 않고 바뀌었어요. 서랍의 보안에서 확인해 주세요.",
                        crate::security_api::kind_label(change.kind.as_str())
                    );
                    self.activity.emit("~security", "Kairos", NoticeKind::Security, &text);
                }
                trust::Report::Adopted(change) => security::record(
                    &self.dirs.root,
                    &LogEntry::new("edited", change.kind, &change.files, None, None),
                ),
            }
        }
        !trust::is_untrusted(&self.dirs.root.join(kairos_core::proactive::schedules::FILE))
    }
}

/// The id the routes use for the thread itself (its attachments, its working folder).
pub const THREAD_ID: &str = "thread";
/// The owner's profile, written from WP6 on; read into openers when it exists.
pub const PROFILE_FILE: &str = "profile.md";
/// The prompt of a fresh job: its opener says what to do.
const JOB_START: &str = "[Kairos] Begin the job described above.";

const SHUTDOWN_MESSAGE: &str = "앱이 닫혀서 하던 일을 멈췄어요. 다시 열면 이어서 할 수 있어요.";
const RESTART_MESSAGE: &str = "앱이 다시 시작되어 하던 일이 끊겼어요. 이어서 할 수 있어요.";

/// The card's job, when it is not the desk's.
fn owner_job(card: &Pending) -> Option<String> {
    (card.owner != pending::DESK).then(|| card.owner.clone())
}

/// "이 일에 7천 원쯤 썼어요. 계속할까요?"
pub(crate) fn checkpoint_sentence(won: u64) -> String {
    format!("이 일에 {}쯤 썼어요. 계속할까요?", spoken_won(won))
}

/// An amount as it is said: 7천 원, 1만 2천 원, 300원.
pub(crate) fn spoken_won(won: u64) -> String {
    if won < 1000 {
        return format!("{won}원");
    }
    let thousands = won / 1000;
    let (man, cheon) = (thousands / 10, thousands % 10);
    match (man, cheon) {
        (0, c) => format!("{c}천 원"),
        (m, 0) => format!("{m}만 원"),
        (m, c) => format!("{m}만 {c}천 원"),
    }
}

/// Rounded to the thousand, at least one thousand.
fn round_won(won: f64) -> u64 {
    let won = won.max(0.0).round() as u64;
    (won.div_ceil(1000) * 1000).max(1000)
}

fn group_won(won: u64) -> String {
    let digits = won.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What the desk's session takes note of when a job ends.
fn wake_note(id: &str, title: &str, finished: &TaskEvent) -> String {
    match finished {
        TaskEvent::Finished { status, message, report, answer, .. } => {
            let did = report
                .as_ref()
                .map(|report| report.did.clone())
                .or_else(|| answer.clone())
                .unwrap_or_else(|| message.clone());
            format!(
                "[Kairos event] Job {id} \"{title}\" ended: {}. Its report is in the thread as it is: {}",
                host::status_word(*status),
                clip(&did, 600)
            )
        }
        _ => format!("[Kairos event] Job {id} \"{title}\" ended."),
    }
}

fn local_time(rfc3339: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|at| at.with_timezone(&chrono::Local).format("%H:%M").to_string())
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max).collect();
    out.push('…');
    out
}

/// A screenshot inside the job's screens folder: a plain name like `0007.png`.
fn screen_path(task_dir: &Path, name: &str) -> Option<PathBuf> {
    let digits = name.strip_suffix(".png")?;
    if digits.len() < 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let root = task_dir.join(agent::SCREENS_DIR).canonicalize().ok()?;
    let path = root.join(name).canonicalize().ok()?;
    (path.starts_with(&root) && path.is_file()).then_some(path)
}

fn acquire_lock(dir: &Path) -> Result<TaskLock, TaskError> {
    match TaskLock::try_acquire(dir) {
        Ok(Some(lock)) => Ok(lock),
        Ok(None) => Err(TaskError::Conflict(
            "이 일은 다른 곳(예: 터미널의 kairos resume)에서 이미 하고 있어요.".to_owned(),
        )),
        Err(error) => Err(TaskError::Unavailable(format!("cannot lock the job folder: {error}"))),
    }
}

/// The finished event for a run's result.
pub(crate) fn finished_event(result: Result<agent::Report, agent::AgentError>) -> TaskEvent {
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            return TaskEvent::Finished {
                status: Status::Failed,
                message: error.to_string(),
                answer: None,
                transcript: None,
                report: None,
                reason: None,
            };
        }
    };
    let transcript = store::transcript_path(&report.task_dir);
    let mut reason = None;
    let (status, message, answer) = match report.outcome {
        Outcome::Completed { answer } => (Status::Completed, "다 했어요.".to_owned(), Some(answer)),
        Outcome::Partial { answer } => (
            Status::Partial,
            "일부만 했어요. 남은 일은 보고를 봐 주세요.".to_owned(),
            Some(answer).filter(|a| !a.trim().is_empty()),
        ),
        Outcome::Blocked { answer } => (
            Status::Blocked,
            "더 하지 못하고 막혔어요.".to_owned(),
            Some(answer).filter(|a| !a.trim().is_empty()),
        ),
        Outcome::NeedsConfirmation { answer, reason: why } => {
            reason = Some(why.code().to_owned());
            let message = match why {
                agent::ConfirmReason::NoReport => {
                    "일을 했지만 결과 보고가 없어서, 끝났는지 확인이 필요해요.".to_owned()
                }
                agent::ConfirmReason::Mismatch => {
                    "보고한 내용이 실제 파일과 맞지 않아 확인이 필요해요.".to_owned()
                }
                agent::ConfirmReason::Question => "질문을 남겼어요. 답을 기다려요.".to_owned(),
                agent::ConfirmReason::ContextWindow => {
                    "대화가 너무 길어져 멈췄어요. 끝났는지 확인이 필요해요.".to_owned()
                }
                agent::ConfirmReason::EarlyStop { stop_reason } => format!(
                    "예상과 다르게 멈췄어요(사유: {stop_reason}). 끝났는지 확인이 필요해요."
                ),
                agent::ConfirmReason::Empty => "아무 말 없이 끝났어요. 확인이 필요해요.".to_owned(),
                agent::ConfirmReason::DeskLimit => {
                    "여기서 할 수 있는 만큼만 했어요. 일로 넘겨서 이어서 할게요.".to_owned()
                }
            };
            (Status::NeedsConfirmation, message, Some(answer).filter(|a| !a.trim().is_empty()))
        }
        Outcome::Refused { category, answer } => (
            Status::Refused,
            format!(
                "이 일은 하지 않았어요{}.",
                category.map(|c| format!(" (분류: {c})")).unwrap_or_default()
            ),
            Some(answer).filter(|a| !a.is_empty()),
        ),
        Outcome::BudgetExceeded { scope, spent_usd, limit_usd } => {
            let which = match scope {
                agent::BudgetScope::Task => "한 번에 쓸 수 있는",
                agent::BudgetScope::Day => "하루",
            };
            (
                Status::BudgetExceeded,
                format!("{which} 한도 ${limit_usd:.2}에 닿아 멈췄어요 (쓴 돈 약 ${spent_usd:.2})."),
                None,
            )
        }
        Outcome::Checkpoint { spent_usd } => (
            Status::NeedsConfirmation,
            format!("확인할 지점에 닿았어요 (쓴 돈 약 ${spent_usd:.2})."),
            None,
        ),
        Outcome::TurnLimit { turns } => {
            (Status::TurnLimit, format!("한 번에 할 수 있는 만큼({turns}번) 했어요."), None)
        }
        Outcome::Stopped { reason } => {
            let message = if reason.contains("Ctrl+Alt+Esc") {
                "비상 정지 단축키(Ctrl+Alt+Esc)로 멈췄어요.".to_owned()
            } else {
                reason
            };
            (Status::Stopped, message, None)
        }
    };
    let work = report.work.as_ref().map(ReportView::from);
    TaskEvent::Finished { status, message, answer, transcript, report: work, reason }
}

pub(crate) fn upload_error(error: UploadError) -> TaskError {
    match error {
        UploadError::Io(_) => TaskError::Unavailable(error.message()),
        other => TaskError::BadRequest(other.message()),
    }
}

/// A message's text, trimmed, or why it cannot be sent.
fn checked_message(text: &str) -> Result<String, TaskError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(TaskError::BadRequest("메시지를 입력하세요.".to_owned()));
    }
    if text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(TaskError::BadRequest(format!("메시지가 {MAX_MESSAGE_CHARS}자를 넘어요.")));
    }
    Ok(text.to_owned())
}

/// An error as a tool result's text.
pub(crate) fn error_text(error: &TaskError) -> String {
    match error {
        TaskError::NotFound => "not found".to_owned(),
        TaskError::BadRequest(m)
        | TaskError::Forbidden(m)
        | TaskError::Conflict(m)
        | TaskError::Unavailable(m) => m.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_said_the_way_he_says_them() {
        assert_eq!(spoken_won(7000), "7천 원");
        assert_eq!(spoken_won(12_000), "1만 2천 원");
        assert_eq!(spoken_won(20_000), "2만 원");
        assert_eq!(spoken_won(300), "300원");
        assert_eq!(round_won(5.0 * 1400.0), 7000);
        assert_eq!(round_won(0.2), 1000);
        assert_eq!(checkpoint_sentence(7000), "이 일에 7천 원쯤 썼어요. 계속할까요?");
        assert_eq!(group_won(1_234_000), "1,234,000");
    }
}
