//! The assistant: the thread, the desk and the job lane, and what they keep on disk.
//!
//! The owner writes in the thread; each message is a wake, and the desk (one consumer, see
//! `desk.rs`) answers it. Longer work goes to the job lane: one job runs at a time on
//! `agent::run`, the next waits in line. A job's questions, acts that need his yes and
//! checkpoints are decision records on disk; a parked job has ended its run and frees the
//! lane, and his answer puts it back in line with his words (or with the result of the act,
//! which the host runs once). Nothing waits in memory, so a restart loses no message and no
//! card.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak},
    time::{Duration, SystemTime},
};

use chrono::DateTime;
use kairos_core::{
    Config, DataDirs,
    agent::{self, Lane, Outcome, Settings, Task, Transcript},
    config::Effort,
    grants::{self, GrantStore},
    prompt, security,
    task_lock::TaskLock,
    toolbox::Toolbox,
};
use kairos_desktop::Desktop;
use kairos_llm::Client;
use kairos_tools::{
    held::HeldStore,
    undo::{self, Change, Journal},
};
use serde::Serialize;
use tokio::{sync::watch, task::JoinHandle};

use crate::{
    activity::Activity,
    attachments::{self, ATTACHMENTS_DIR, AttachmentInfo, Staging, Upload, UploadError},
    changes,
    decisions::{self, Ask, DecisionStore, Record, State},
    desk::Desk,
    events::{
        PlanStep, QueuedMessage, ReportView, Status, TaskError, TaskEvent, TaskKind, TaskSnapshot,
        TaskSummary, UndoRef, UndoView,
    },
    host::{self, JobHost},
    reach::{IdleProbe, Reach},
    rules_api::{Remember, RuleOfferView},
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
    /// The model the conversation uses.
    pub model: DeskModelView,
    /// How much of the conversation the model reads now.
    pub context: ContextView,
}

/// The conversation's model: the one he picked in the conversation, or the settings'.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeskModelView {
    /// The model the next answer and the next job use.
    pub id: String,
    /// Its name, e.g. `Claude Opus 5.5`.
    pub name: String,
    /// The settings' model (모델과 예산), which applies unless he picked another.
    pub default_id: String,
    pub default_name: String,
    /// He picked `id` in the conversation.
    pub chosen: bool,
}

/// What the desk's session carries against where it rolls over.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContextView {
    /// Input tokens of the desk's latest request, cache included: what the model reads of the
    /// conversation now. 0 before the session's first request.
    #[cfg_attr(test, ts(type = "number"))]
    pub used: u64,
    /// At this many the desk closes the session with a handoff note, after the answer, and the
    /// next session opens from that note and the latest messages.
    #[cfg_attr(test, ts(type = "number"))]
    pub limit: u64,
    /// The model's context window, when known.
    pub window: Option<u32>,
    /// A session past this many also rolls over when he writes again after `idle_minutes`
    /// (its cache has gone by then).
    #[cfg_attr(test, ts(type = "number"))]
    pub cold_limit: u64,
    pub idle_minutes: u32,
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
    /// He asked it to pause; it stops at its next step.
    pub pausing: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PendingView {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    /// `D-7` or `Q-3`.
    pub label: String,
    /// `approval`, `question` or `checkpoint`.
    pub kind: String,
    /// The act's line, the question, or the checkpoint sentence.
    pub text: String,
    /// The job it belongs to; none for the desk's own.
    #[cfg_attr(test, ts(optional = nullable))]
    pub job: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub job_title: Option<String>,
    pub created_at: String,
    /// An act: what it does to the world (`outward`, `irreversible`, ...).
    #[cfg_attr(test, ts(optional = nullable))]
    pub effect: Option<String>,
    /// An act: the exact call.
    #[cfg_attr(test, ts(optional = nullable))]
    pub tool: Option<String>,
    #[cfg_attr(test, ts(optional = nullable, type = "unknown"))]
    pub input: Option<serde_json::Value>,
    pub reasons: Vec<String>,
    /// What a recognisable act is about to do (`메일 발송 요청`).
    #[cfg_attr(test, ts(optional = nullable))]
    pub headline: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub offer: Option<RuleOfferView>,
    /// A grant may cover this kind of act ("이런 건 앞으로 묻지 말고").
    pub grantable: bool,
    #[cfg_attr(test, ts(optional = nullable))]
    pub expires_at: Option<String>,
    /// He may answer it with a short yes in the thread: it is the only card and the last item.
    pub typed: bool,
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
    grants: GrantStore,
    held: HeldStore,
    staging: Staging,
    tasks: Mutex<Vec<Arc<TaskEntry>>>,
    /// Lets work that ends start what comes next.
    me: OnceLock<Weak<TaskManager>>,
    activity: Arc<Activity>,
    thread: ThreadStore,
    decisions: DecisionStore,
    wakes: WakeQueue,
    desk: Desk,
    /// Bumped whenever the job lane, the desk or the cards change.
    state: watch::Sender<u64>,
    /// Set once the server starts to close: event streams end and no job starts.
    closing: watch::Sender<bool>,
    /// One pass over the promises at a time, so an occurrence is never handled twice.
    scheduler: tokio::sync::Mutex<()>,
    /// What may interrupt the owner, and how often it did today.
    reach: Reach,
    /// Plan reviews: their settings and what they did today.
    pub(crate) initiative: crate::initiative::Initiative,
    /// One job is started at a time.
    lane: Mutex<()>,
    /// One consolidation at a time.
    consolidation: tokio::sync::Mutex<()>,
    /// One step of the first run at a time.
    onboarding: Mutex<()>,
    /// His Desktop, Documents and Downloads, when set instead of the system's (tests, exams).
    folders: RwLock<Option<kairos_core::config::UserFolders>>,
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
        let thread = ThreadStore::load(&dirs.root, toolbox.clock.clone());
        // What an earlier version kept as files becomes profile lines and notes, once.
        kairos_core::memory::MemoryStore::new(&dirs.root, &dirs.memories)
            .migrate(&toolbox.clock.now().to_rfc3339());
        let decisions = DecisionStore::load(&dirs.root);
        let wakes = WakeQueue::load(&dirs.root);
        let desk = Desk::new(&dirs.root);
        // The stored schedules of earlier versions become promises, once.
        let promises = kairos_core::proactive::followups::FollowUpStore::new(&dirs.root);
        promises.migrate(toolbox.clock.now_utc(), &toolbox.clock.zone());
        let reach = Reach::new(&dirs.root);
        let initiative = crate::initiative::Initiative::new(&dirs.root);
        let toolbox = Toolbox { jobs: true, followups: true, ..toolbox };
        let manager = Self {
            settings: RwLock::new(Arc::new(settings)),
            wsl_capable: toolbox.wsl.clone(),
            toolbox: RwLock::new(Arc::new(toolbox)),
            desktop_capable,
            grants: GrantStore::open(&dirs.root),
            held: HeldStore::new(&dirs.root),
            default_workdir,
            client,
            config: Mutex::new(None),
            staging,
            tasks: Mutex::new(Vec::new()),
            me: OnceLock::new(),
            activity,
            thread,
            decisions,
            wakes,
            desk,
            state: watch::channel(0).0,
            closing: watch::channel(false).0,
            scheduler: tokio::sync::Mutex::new(()),
            reach,
            initiative,
            lane: Mutex::new(()),
            consolidation: tokio::sync::Mutex::new(()),
            onboarding: Mutex::new(()),
            folders: RwLock::new(None),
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
                    undo: None,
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
        for card in self.decisions.open() {
            if card.owner == decisions::DESK {
                continue;
            }
            let alive = entries.iter().any(|entry| {
                let state = entry.lock();
                state.summary.id == card.owner && state.summary.status.is_active()
            });
            if !alive {
                self.decisions.close_for(&card.owner);
            }
        }
        *self.tasks() = entries;
        // An act that was running when the process went away: whether it happened is not
        // known, and it is never run again. The work it belongs to is told so.
        for id in self.decisions.turned_unknown() {
            let Some(card) = self.decisions.get(id) else { continue };
            self.draw_decision(&card);
            let words = format!(
                "[Kairos] {} ({}) was running when the app closed. Whether it happened is not known, and \
                 Kairos will not run it again. Check whether it happened if you can, and tell the owner \
                 plainly; do not make the call again.",
                card.label(),
                clip(&action_label(&card), 300)
            );
            self.deliver(&card, words, false);
        }
        self.expire_due();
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

    pub(crate) fn decisions(&self) -> &DecisionStore {
        &self.decisions
    }

    pub fn grants(&self) -> &GrantStore {
        &self.grants
    }

    pub fn held(&self) -> &HeldStore {
        &self.held
    }

    pub(crate) fn wakes(&self) -> &WakeQueue {
        &self.wakes
    }

    pub(crate) fn desk(&self) -> &Desk {
        &self.desk
    }

    pub(crate) fn reach(&self) -> &Reach {
        &self.reach
    }

    pub(crate) fn scheduler_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.scheduler
    }

    pub(crate) fn consolidation_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.consolidation
    }

    pub(crate) fn onboarding_lock(&self) -> MutexGuard<'_, ()> {
        self.onboarding.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn folders_override(&self) -> Option<kairos_core::config::UserFolders> {
        self.folders.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Looks at these folders as his Desktop, Documents and Downloads instead of the system's.
    #[must_use]
    pub fn with_user_folders(self, folders: kairos_core::config::UserFolders) -> Self {
        *self.folders.write().unwrap_or_else(PoisonError::into_inner) = Some(folders);
        self
    }

    /// Replaces how long the PC has been idle, for telling whether the owner is away.
    #[must_use]
    pub fn with_idle_probe(self, probe: IdleProbe) -> Self {
        self.reach.set_idle_probe(probe);
        self
    }

    /// Like [`TaskManager::with_idle_probe`], on a running manager.
    pub fn set_idle_probe(&self, probe: IdleProbe) {
        self.reach.set_idle_probe(probe);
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

    pub(crate) fn me_arc(&self) -> Option<Arc<TaskManager>> {
        self.me()
    }

    /// Starts the desk's consumer, the promise scheduler and the line of jobs. They run until
    /// the handles are aborted (the scheduler also ends when the server starts to close).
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
                let closed = manager.closed();
                tokio::pin!(closed);
                loop {
                    let now = manager.toolbox().clock.now_utc();
                    manager.followup_tick(now).await;
                    tokio::select! {
                        () = &mut closed => break,
                        () = tokio::time::sleep(SCHEDULER_EVERY) => {}
                    }
                }
            })
        };
        vec![desk, scheduler]
    }

    /// Lets the settings screen edit the config file at `path`, which was loaded as `config`.
    #[must_use]
    pub fn with_config(self, config: Config, path: PathBuf) -> Self {
        security::register(&self.dirs, Some(&path));
        self.initiative.set_config(config.initiative.clone());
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
        let model_changed = running.llm.model != state.running.llm.model;
        *self.settings.write().unwrap_or_else(PoisonError::into_inner) =
            Arc::new(Settings::from_config(&running));
        self.rebuild_toolbox(&running);
        self.activity.set_settings(running.notifications.clone());
        self.initiative.set_config(running.initiative.clone());
        state.saved = saved;
        state.running = running;
        if model_changed {
            // A new model in the settings is his latest word: the conversation takes it too.
            let at = self.toolbox().clock.now().to_rfc3339();
            if let Err(error) = self.desk.choose_model(None, &at) {
                tracing::warn!(%error, "cannot clear the conversation's model");
            }
            self.state_changed();
        }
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

    /// The settings of a lane: the conversation's model; the desk answers at low effort, a job
    /// at the configured one.
    pub(crate) fn settings_for(&self, lane: Lane) -> Settings {
        let mut settings = (*self.settings()).clone();
        settings.model = self.thread_model();
        if lane == Lane::Desk {
            settings.effort = Effort::Low;
        }
        settings
    }

    /// The model the conversation uses: the one he picked there, or the settings'.
    pub fn thread_model(&self) -> String {
        self.desk
            .chosen_model()
            .filter(|model| kairos_llm::models::find(model).serves())
            .unwrap_or_else(|| self.settings().model.clone())
    }

    /// The conversation's model as the composer shows it.
    pub(crate) fn desk_model_view(&self) -> DeskModelView {
        let name = |id: &str| kairos_llm::models::find(id).name;
        let id = self.thread_model();
        let default_id = self.settings().model.clone();
        DeskModelView {
            name: name(&id),
            default_name: name(&default_id),
            chosen: self.desk.chosen_model().is_some() && id != default_id,
            id,
            default_id,
        }
    }

    /// What the desk's session carries, against the conversation's model and the bound he
    /// chose: the same model and bound the desk rolls over at (`settings_for(Lane::Desk)`).
    fn context_view(&self) -> ContextView {
        let model = kairos_llm::models::find(&self.thread_model());
        let limit = crate::desk::roll_at(self.settings().conversation_context, &model);
        ContextView {
            used: self.desk.context_used(),
            limit,
            window: model.max_input,
            cold_limit: crate::desk::COLD_ROLL_AT.min(limit),
            idle_minutes: if model.cache_1h { 60 } else { 5 },
        }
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
                "해당 파일이나 폴더 없음. 지워졌거나 옮겨졌을 수 있음.".to_owned(),
            )
        })?;
        let allowed = [workdir.canonicalize().ok(), own.canonicalize().ok()];
        if !allowed.iter().flatten().any(|root| resolved.starts_with(root)) {
            return Err(TaskError::Forbidden("작업 폴더 밖의 파일은 열기 불가.".to_owned()));
        }
        Ok(store::strip_verbatim(resolved))
    }

    /// Whether a client can be built, i.e. an API key is available.
    pub fn client_available(&self) -> bool {
        (self.client)().is_ok()
    }

    pub(crate) fn tasks(&self) -> MutexGuard<'_, Vec<Arc<TaskEntry>>> {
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
        // A short yes right after the only card answers that card: the harness takes it, not
        // the model.
        let typed = (files.is_empty()).then(|| self.typed_card(&text)).flatten();
        let seq = self.thread.append(Speaker::Owner, None, event).unwrap_or(0);
        if let Some(id) = typed {
            match self.decide(id, true, false, None, "typed") {
                Ok(()) => {
                    self.state_changed();
                    return Ok(seq);
                }
                Err(error) => tracing::info!(id, ?error, "a typed yes did not decide the card"),
            }
        }
        self.wakes.push(WakeKind::Owner { seq, text, attachments: files });
        self.state_changed();
        Ok(seq)
    }

    /// The card a typed message approves: only when the whole message is a short yes, exactly
    /// one card waits, it is not a question, and it is the last thing in the thread.
    fn typed_card(&self, text: &str) -> Option<u64> {
        if !is_typed_yes(text) {
            return None;
        }
        let [card] = self.decisions.open().try_into().ok()?;
        if card.is_question() || self.thread.last_card() != Some(card.id) {
            return None;
        }
        Some(card.id)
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
                        pausing: state.pause,
                    },
                )
            })
            .collect();
        let rank = |status: Status| match status {
            Status::Running => 0,
            Status::WaitingApproval | Status::WaitingAnswer => 1,
            Status::Paused => 2,
            _ => 3,
        };
        let line_order = |id: &str| {
            self.find(id)
                .ok()
                .and_then(|entry| entry.lock().job.queued_at.clone())
                .unwrap_or_default()
        };
        jobs.sort_by(|a, b| {
            rank(a.status)
                .cmp(&rank(b.status))
                .then_with(|| line_order(&a.id).cmp(&line_order(&b.id)))
                .then(a.created_at.cmp(&b.created_at))
        });
        let open = self.decisions.open();
        let last = self.thread.last_card();
        let pending = open
            .iter()
            .map(|card| {
                let job = (card.owner != decisions::DESK).then(|| card.owner.clone());
                let job_title = job
                    .as_ref()
                    .and_then(|id| self.find(id).ok())
                    .map(|entry| entry.lock().summary.title.clone());
                let mut view = PendingView {
                    id: card.id,
                    label: card.label(),
                    kind: String::new(),
                    text: String::new(),
                    job,
                    job_title,
                    created_at: card.created_at.clone(),
                    effect: None,
                    tool: None,
                    input: None,
                    reasons: Vec::new(),
                    headline: None,
                    offer: None,
                    grantable: false,
                    expires_at: card.expires_at.clone(),
                    typed: open.len() == 1 && !card.is_question() && last == Some(card.id),
                };
                match &card.ask {
                    Ask::Action { tool, input, effect, label, reasons, offer, .. } => {
                        view.kind = "approval".to_owned();
                        view.text = label.clone();
                        view.effect = Some(effect.as_str().to_owned());
                        view.headline =
                            decisions::headline(tool, input, *effect).map(|(sentence, _)| sentence);
                        view.tool = Some(tool.clone());
                        view.input = Some(input.clone());
                        view.reasons = reasons.clone();
                        view.offer = offer.as_ref().map(RuleOfferView::from);
                        view.grantable =
                            offer.as_ref().is_some_and(|o| o.always && grants::grantable(&o.spec));
                    }
                    Ask::Question { question } => {
                        view.kind = "question".to_owned();
                        view.text = question.clone();
                    }
                    Ask::Checkpoint { won, .. } => {
                        view.kind = "checkpoint".to_owned();
                        view.text = checkpoint_sentence(*won);
                    }
                }
                view
            })
            .collect();
        ThreadState {
            desk: DeskView {
                busy: self.desk.busy(),
                waiting: self.wakes.waiting(),
                step: self.desk.step().map(|(name, summary)| StepView { name, summary }),
                model: self.desk_model_view(),
                context: self.context_view(),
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
                "Waiting for the owner: {} ({}) of {whose}: {}. He answers on its card (or with a short yes \
                 typed right after it); do not repeat it.",
                card.label,
                card.kind,
                clip(&card.text, 200)
            ));
        }
        lines.extend(self.goal_lines());
        lines.extend(self.extension_lines());
        let now = self.toolbox().clock.now_utc();
        for item in self.followups().active() {
            let what = clip(&item.what, 160);
            match (item.next_due(), &item.probe) {
                (Some(next), _) if next - now < chrono::Duration::hours(24) => {
                    lines.push(format!(
                        "Promise {} due {}: \"{what}\".",
                        item.label(),
                        next.with_timezone(&item.zone()).format("%a %m-%d %H:%M")
                    ));
                }
                (_, Some(probe)) => lines.push(format!(
                    "Promise {} watches {}: \"{what}\".",
                    item.label(),
                    probe.describe()
                )),
                _ => {}
            }
        }
        // What of mail and calendar it can see, so it never guesses at what it cannot.
        let secretary = self
            .toolbox()
            .mcp
            .as_ref()
            .map(|connections| kairos_core::secretary::find(&connections.snapshot()))
            .unwrap_or_default();
        lines.push(kairos_core::secretary::situation(&secretary));
        lines
    }

    // ----- jobs ---------------------------------------------------------------------------

    /// Opens a job for `goal` (see [`TaskManager::start_job`]) and says what the desk is told.
    pub fn open_job(
        &self,
        goal: &str,
        done_when: &str,
        unattended: bool,
    ) -> Result<String, TaskError> {
        let (summary, ahead) = self.enqueue_job(goal, done_when, unattended)?;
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
        Ok(self.enqueue_job(goal, done_when, false)?.0)
    }

    fn enqueue_job(
        &self,
        goal: &str,
        done_when: &str,
        unattended: bool,
    ) -> Result<(TaskSummary, usize), TaskError> {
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
        let job = JobState {
            queued_at: Some(now.to_rfc3339()),
            fresh: true,
            unattended,
            ..JobState::default()
        };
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
        // His words wait in the job's queue, where he can still take them back, until it
        // reads them: at its next step when it runs, else when it runs again.
        {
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
            message: format!("일 시작 실패: {message}"),
            answer: None,
            transcript: None,
            report: None,
            reason: None,
            undo: None,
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
        let waiting_words: Vec<QueuedMessage> = entry.lock().queued.clone();
        let mut words: Vec<String> = job.follow_ups.iter().map(|f| f.text.clone()).collect();
        words.extend(
            waiting_words
                .iter()
                .map(|message| format!("{}\n\n{}", host::OWNER_THROUGH_DESK, message.text)),
        );
        let (opener, extra, resume) = if job.fresh || !transcript.exists() {
            let (opener, mut extra) = self.job_opener(&settings, &toolbox, &workdir, &summary);
            extra.extend(words.iter().map(kairos_llm::Block::text));
            (Some(opener), extra, None)
        } else {
            let resume = Transcript::load(&entry.dir)
                .map_err(|error| TaskError::Unavailable(format!("cannot read the job: {error}")))?
                .into_resume();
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
            state.pause = false;
            let delivered = std::mem::take(&mut state.queued);
            drop(state);
            if !delivered.is_empty() {
                entry.live(TaskEvent::Queue { messages: Vec::new() });
            }
            for message in delivered {
                entry.push(TaskEvent::UserMessage {
                    text: message.text,
                    attachments: message.attachments,
                    steered: true,
                });
            }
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
        let profile = toolbox.memory.as_ref().and_then(|_| self.memory().opener());
        let skills = agent::trusted_skills(toolbox);
        let address = self.address();
        let opener = prompt::job_opener(&prompt::JobOpener {
            env: &env,
            address: &address,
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
        if let Ok(report) = &result {
            match report.outcome {
                Outcome::Checkpoint { spent_usd } => {
                    let won = round_won(spent_usd * won_per_usd);
                    let card = self.decisions.park(&id, Ask::Checkpoint { spent_usd, won });
                    let event = TaskEvent::ApprovalRequested {
                        id: card.id,
                        action: checkpoint_sentence(won),
                        reasons: vec!["checkpoint".to_owned()],
                        offer: None,
                        effect: None,
                        tool: None,
                        input: None,
                        grantable: false,
                        expires_at: None,
                        headline: None,
                        noun: None,
                    };
                    self.park_job(entry, event);
                    return;
                }
                Outcome::Paused => {
                    self.set_paused(entry);
                    return;
                }
                _ => {}
            }
        }
        let open = self.decisions.open_for(&id);
        let flying = self.decisions.in_flight_for(&id);
        let finished = finished_event(result, won_per_usd);
        let failed = matches!(finished, TaskEvent::Finished { status: Status::Failed, .. });
        if (!open.is_empty() || !flying.is_empty()) && !failed {
            // Parked on him: the report stays in the job's log until the work ends for real,
            // and the job never reads as ended meanwhile.
            let status = if open.iter().chain(&flying).any(|c| matches!(c.ask, Ask::Action { .. }))
            {
                Status::WaitingApproval
            } else {
                Status::WaitingAnswer
            };
            entry.lock().summary.status = status;
            entry.push_late(finished);
            self.set_waiting(entry, status);
            return;
        }
        if !failed && !entry.lock().job.follow_ups.is_empty() {
            // A card was decided after the job's last step: it goes on with the answer.
            self.requeue_front(entry);
            entry.push_late(finished);
            self.state_changed();
            self.start_next();
            return;
        }
        self.end_job(entry, finished);
    }

    /// The owner's pause reached the job between two steps.
    fn set_paused(&self, entry: &Arc<TaskEntry>) {
        let (id, title) = {
            let mut state = entry.lock();
            state.summary.status = Status::Paused;
            state.pause = false;
            state.step = None;
            state.run_lock = None;
            state.abort = None;
            (state.summary.id.clone(), state.summary.title.clone())
        };
        entry.save();
        entry.report_status();
        self.thread.append(
            Speaker::Job,
            Some(&id),
            TaskEvent::Job { job: id.clone(), title, state: "paused".to_owned() },
        );
        self.state_changed();
        self.start_next();
    }

    /// Back in line at the front: it was there first.
    fn requeue_front(&self, entry: &Arc<TaskEntry>) {
        {
            let mut state = entry.lock();
            state.summary.status = Status::Queued;
            state.job.queued_at = Some(state.summary.created_at.clone());
            state.run_lock = None;
            state.abort = None;
            state.step = None;
        }
        entry.save();
        entry.report_status();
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
            state.pause = false;
            (state.summary.id.clone(), state.summary.title.clone())
        };
        let finished = self.with_undo(finished, &id);
        let status = match &finished {
            TaskEvent::Finished { status, .. } => Some(*status),
            _ => None,
        };
        let note = wake_note(&id, &title, &finished);
        host::announce_event(&self.activity, &id, &title, &finished);
        self.journal_job(entry, &finished);
        // The report is in the thread before the job reads as ended, so nobody who sees the
        // job ended can miss its report.
        self.thread.append(Speaker::Job, Some(&id), finished.clone());
        entry.push(finished);
        for card in self.decisions.close_for(&id) {
            self.draw_decision(&card);
        }
        self.onboarding_job_ended(&id);
        if let Some(status) = status {
            self.draft_skill_soon(&id, status);
        }
        self.wakes.push(WakeKind::JobReport { job: id, text: note });
        self.state_changed();
        self.start_next();
    }

    /// He approved or declined card `id` on the card: `grant` also gives a grant for this kind
    /// of act ("이런 건 앞으로 묻지 말고"); `remember` keeps the choice for the rest of the job.
    pub fn approve(
        &self,
        id: u64,
        approved: bool,
        grant: bool,
        remember: Option<Remember>,
    ) -> Result<(), TaskError> {
        self.decide(id, approved, grant, remember, "card")
    }

    pub(crate) fn decide(
        &self,
        id: u64,
        approved: bool,
        grant: bool,
        remember: Option<Remember>,
        by: &str,
    ) -> Result<(), TaskError> {
        let card = self.decisions.get(id).ok_or(TaskError::NotFound)?;
        // An old client's "always" is a grant.
        let wants_grant = approved && (grant || remember == Some(Remember::Always));
        let remember = remember.filter(|r| approved && *r == Remember::Task);
        match &card.ask {
            Ask::Question { .. } => {
                return Err(TaskError::Conflict("질문에는 답 입력 필요.".to_owned()));
            }
            Ask::Action { offer, .. } => {
                let grantable =
                    offer.as_ref().is_some_and(|o| o.always && grants::grantable(&o.spec));
                if wants_grant && !grantable {
                    return Err(TaskError::BadRequest(
                        "이런 일은 앞으로 묻지 않게 설정 불가. 이번 한 번만 허용 가능.".to_owned(),
                    ));
                }
                if remember.is_some() && offer.is_none() {
                    return Err(TaskError::BadRequest(
                        "이 확인은 기억해 둘 수 없음. 이번 한 번만 허용 가능.".to_owned(),
                    ));
                }
            }
            Ask::Checkpoint { .. } => {}
        }
        let state = match (&card.ask, approved) {
            (_, false) => State::Denied,
            (Ask::Checkpoint { .. }, true) => State::Done,
            _ => State::Approved,
        };
        let card = self.decisions.resolve(id, state, by, |record| record.remember = remember)?;
        self.journal_decision(&card, if approved { "approved" } else { "denied" });
        let mut given = None;
        if wants_grant && let Ask::Action { offer: Some(offer), .. } = &card.ask {
            match self.grants.add(offer.spec.clone(), Some(id), grants::DAYS) {
                Ok(grant) => {
                    self.decisions.note_grant(id, &grant.id);
                    given = Some(grant.id);
                }
                Err(error) => tracing::warn!(%error, "cannot store the grant"),
            }
        }
        let resolved = TaskEvent::ApprovalResolved {
            id,
            approved,
            remember,
            by: Some(by.to_owned()),
            grant: given,
        };
        self.thread.append(Speaker::Owner, owner_job(&card).as_deref(), resolved.clone());
        if let Ok(entry) = self.find(&card.owner) {
            entry.push_late(resolved);
        }
        match (&card.ask, approved) {
            // The host runs the stored call once; the work hears the result.
            (Ask::Action { stored: true, .. }, true) => {
                self.state_changed();
                match self.me() {
                    Some(manager) => {
                        tokio::spawn(async move { manager.run_decision(card).await });
                    }
                    None => tracing::warn!(id, "no manager to run the approved act"),
                }
            }
            (Ask::Action { .. }, true) => {
                let words = format!(
                    "[Kairos] The owner approved {} ({}). It is allowed once: make the same call again now.",
                    card.label(),
                    clip(&action_label(&card), 300)
                );
                self.deliver(&card, words, false);
            }
            (Ask::Action { .. }, false) => {
                let words = format!(
                    "[Kairos] The owner declined {} ({}). Do not try it again; take another way, or report what is blocked.",
                    card.label(),
                    clip(&action_label(&card), 300)
                );
                self.deliver(&card, words, false);
            }
            (Ask::Checkpoint { won, spent_usd }, true) => {
                if let Ok(entry) = self.find(&card.owner) {
                    entry.lock().job.checkpoint_usd =
                        Some(spent_usd + self.settings().per_task_usd);
                }
                let words = format!(
                    "[Kairos] The owner said to go on (about ₩{} spent so far). Continue the work.",
                    group_won(*won)
                );
                self.deliver(&card, words, false);
            }
            (Ask::Checkpoint { .. }, false) => self.deliver(&card, String::new(), true),
            (Ask::Question { .. }, _) => {}
        }
        Ok(())
    }

    /// Runs an approved act exactly as stored, once: the record says `executing` on disk before
    /// it starts. The work it belongs to then hears what happened.
    async fn run_decision(self: Arc<Self>, card: Record) {
        let Ask::Action { tool, input, preconditions, .. } = &card.ask else { return };
        let label = card.label();
        if let Some(path) = decisions::changed_precondition(preconditions) {
            let output = format!(
                "Not run: {path} changed (or is gone) after the card was made, so what he approved is not what would happen now."
            );
            if let Some(done) = self.decisions.finish(card.id, false, &output) {
                self.draw_decision(&done);
            }
            let words = format!(
                "[Kairos] The owner approved {label}, but Kairos did not run it: {output} Tell him, and ask again if it is still needed."
            );
            self.deliver(&card, words, false);
            return;
        }
        if let Some(running) = self.decisions.executing(card.id) {
            self.draw_decision(&running);
        }
        self.state_changed();
        let (lane, workdir) = if card.owner == decisions::DESK {
            (Lane::Desk, self.desk_workdir())
        } else {
            let workdir = self
                .find(&card.owner)
                .map(|entry| PathBuf::from(&entry.lock().summary.workdir))
                .unwrap_or_else(|_| self.default_workdir.clone());
            (Lane::Job, workdir)
        };
        let settings = self.settings_for(lane);
        let toolbox = self.toolbox();
        let task = owner_job(&card);
        // An erase is the host's own act, not a command or a connected tool.
        let ran = if tool == agent::ERASE_HISTORY_TOOL {
            self.run_erase_card(card.id, input).await
        } else {
            agent::run_approved(
                &settings,
                &toolbox,
                &self.dirs,
                &workdir,
                tool,
                input,
                task.as_deref(),
            )
            .await
        };
        let (ok, output) = (ran.ok, ran.output);
        for change in ran.tampers {
            let event = TaskEvent::Tamper {
                id: change.id,
                kind: change.kind.as_str().to_owned(),
                files: change.files.clone(),
                can_restore: change.can_restore,
            };
            let owner = owner_job(&card);
            let title = owner
                .as_deref()
                .and_then(|id| self.find(id).ok())
                .map_or_else(|| "Kairos".to_owned(), |entry| entry.lock().summary.title.clone());
            host::announce_event(
                &self.activity,
                owner.as_deref().unwrap_or("~thread"),
                &title,
                &event,
            );
            self.thread.append(Speaker::Host, owner.as_deref(), event.clone());
            if let Ok(entry) = self.find(&card.owner) {
                entry.push_late(event);
            }
        }
        if card.owner != decisions::DESK {
            let journal = Journal::new(undo::path_for(&self.dirs.root, &card.owner));
            let what = clip(&action_label(&card), 300);
            if let Err(error) = journal.record(Change::Unrecorded { tool: tool.clone(), what }) {
                tracing::warn!(%error, "cannot write the undo record");
            }
        }
        if let Some(done) = self.decisions.finish(card.id, ok, &output) {
            self.draw_decision(&done);
        }
        let words = format!(
            "[Kairos] The owner approved {label} ({}). Kairos ran it once, exactly as you called it; {}. Its output:\n\n{}",
            clip(&action_label(&card), 300),
            if ok { "it worked" } else { "it failed" },
            clip_lines(&output, 4000)
        );
        self.deliver(&card, words, false);
    }

    /// A decided card in the journal.
    fn journal_decision(&self, card: &Record, status: &str) {
        let mut entry = kairos_core::journal::Entry::new(
            &self.toolbox().clock.now().to_rfc3339(),
            "decision",
            &action_label(card),
        );
        entry.status = Some(status.to_owned());
        entry.id = Some(card.label());
        entry.job = owner_job(card);
        entry.did = card.result.clone();
        self.journal(&entry);
    }

    /// Draws a decision's new state into the thread (and its job's log).
    fn draw_decision(&self, card: &Record) {
        if matches!(card.state.as_str(), "done" | "failed" | "expired" | "unknown") {
            self.journal_decision(card, card.state.as_str());
        }
        let result = card.result.as_deref().map(|r| clip_lines(r, 1200));
        let event =
            TaskEvent::Decision { id: card.id, state: card.state.as_str().to_owned(), result };
        self.thread.append(Speaker::Host, owner_job(card).as_deref(), event.clone());
        if let Ok(entry) = self.find(&card.owner) {
            entry.push_late(event);
        }
        self.state_changed();
    }

    /// Acts not decided within 72 hours expire; the work they belong to is told.
    pub(crate) fn expire_due(&self) {
        for card in self.decisions.expire_due() {
            self.draw_decision(&card);
            let words = format!(
                "[Kairos] {} ({}) expired: the owner did not decide within 72 hours, so it was not done. \
                 Do not make the call again unless he asks.",
                card.label(),
                clip(&action_label(&card), 300)
            );
            self.deliver(&card, words, false);
        }
    }

    /// He answered question `id` (an empty answer skips it).
    pub fn answer(&self, id: u64, text: &str) -> Result<(), TaskError> {
        let card = self.decisions.get(id).ok_or(TaskError::NotFound)?;
        let Ask::Question { question } = &card.ask else {
            return Err(TaskError::Conflict("이 확인은 허용이나 거절로 답 필요.".to_owned()));
        };
        let question = question.clone();
        let text = Some(text.trim().to_owned()).filter(|t| !t.is_empty());
        let answer = text.clone();
        let card = self.decisions.resolve(id, State::Answered, "card", |record| {
            record.answer = answer;
        })?;
        let resolved = TaskEvent::QuestionAnswered { id, answer: text.clone() };
        self.thread.append(Speaker::Owner, owner_job(&card).as_deref(), resolved.clone());
        if let Ok(entry) = self.find(&card.owner) {
            entry.push_late(resolved);
        }
        let words = match &text {
            Some(answer) => format!(
                "[Kairos] The owner answered {} (\"{}\"):\n\n{answer}",
                card.label(),
                clip(&question, 300)
            ),
            None => format!(
                "[Kairos] The owner skipped {} (\"{}\"). Decide yourself and say in your report which choice you made.",
                card.label(),
                clip(&question, 300)
            ),
        };
        self.deliver(&card, words, false);
        Ok(())
    }

    /// What the work a card belongs to hears once it is settled: a job's words join its next
    /// step or run (which starts once nothing else of it waits), the desk takes note; the desk's
    /// own card wakes it. `stop` ends the job instead (his no at the checkpoint).
    fn deliver(&self, card: &Record, words: String, stop: bool) {
        if card.owner == decisions::DESK {
            let text = if words.is_empty() {
                format!("[Kairos event] {} was settled.", card.label())
            } else {
                words.replacen("[Kairos]", "[Kairos event]", 1)
            };
            self.wakes.push(WakeKind::Decided { id: card.id, owner: card.owner.clone(), text });
            self.state_changed();
            return;
        }
        let Ok(entry) = self.find(&card.owner) else {
            self.state_changed();
            return;
        };
        if stop {
            let finished = TaskEvent::Finished {
                status: Status::Stopped,
                message: "더 쓰지 말라는 요청으로 멈춤.".to_owned(),
                answer: None,
                transcript: store::transcript_path(&entry.dir),
                report: None,
                reason: None,
                undo: None,
            };
            self.end_job(&entry, finished);
            return;
        }
        if !entry.lock().summary.status.is_active() {
            self.state_changed();
            return;
        }
        if !words.is_empty() {
            entry.lock().job.follow_ups.push(FollowUp { text: words, owner: false });
        }
        let settled = self.decisions.open_for(&card.owner).is_empty()
            && self.decisions.in_flight_for(&card.owner).is_empty();
        if settled && entry.lock().summary.status.is_waiting() {
            self.requeue_front(&entry);
        } else {
            entry.save();
        }
        let note =
            format!("[Kairos event] Card {} of job {} was settled.", card.label(), card.owner);
        self.wakes.push(WakeKind::Decided { id: card.id, owner: card.owner.clone(), text: note });
        self.state_changed();
        self.start_next();
    }

    /// Continues a job that was paused, interrupted or stopped. A paused job goes back to the
    /// front of the line; another joins its end.
    pub fn resume(&self, id: &str) -> Result<TaskSummary, TaskError> {
        let entry = self.find(id)?;
        {
            let mut state = entry.lock();
            if state.summary.kind != TaskKind::Job {
                return Err(TaskError::Conflict("예전 대화는 기록으로만 보기 가능.".to_owned()));
            }
            if state.summary.status == Status::Running && state.pause {
                // Not stopped yet: the pause is taken back.
                state.pause = false;
                drop(state);
                self.state_changed();
                return Ok(entry.lock().summary.clone());
            }
            let paused = state.summary.status == Status::Paused;
            if !paused && !state.summary.status.is_resumable() {
                return Err(TaskError::Conflict("이어서 할 수 없는 일.".to_owned()));
            }
            state.summary.status = Status::Queued;
            state.job.queued_at = Some(if paused {
                state.summary.created_at.clone()
            } else {
                chrono::Local::now().to_rfc3339()
            });
        }
        entry.save();
        entry.report_status();
        self.state_changed();
        self.start_next();
        Ok(entry.lock().summary.clone())
    }

    /// Stops a job: the one at work is killed, a waiting or queued one is ended.
    pub fn stop(&self, id: &str) -> Result<(), TaskError> {
        self.halt(id, Status::Stopped, "요청대로 멈춤.")?;
        tracing::info!(%id, "job stopped");
        Ok(())
    }

    fn halt(&self, id: &str, status: Status, message: &str) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        {
            let mut state = entry.lock();
            if !state.summary.status.is_active() {
                return Err(TaskError::Conflict("이미 끝난 일.".to_owned()));
            }
            if let Some(abort) = state.abort.take() {
                abort.abort();
            }
            state.run += 1;
            state.run_lock = None;
            state.pause = false;
        }
        let finished = TaskEvent::Finished {
            status,
            message: message.to_owned(),
            answer: None,
            transcript: store::transcript_path(&entry.dir),
            report: None,
            reason: None,
            undo: None,
        };
        if status == Status::Interrupted {
            // The app is closing: the job keeps its place and comes back interrupted. The thread
            // has the report before the job reads as ended.
            self.thread.append(Speaker::Job, Some(id), finished.clone());
            let mut state = entry.lock();
            state.summary.status = Status::Interrupted;
            state.log.push(finished);
            drop(state);
            entry.save();
            return Ok(());
        }
        self.end_job(&entry, finished);
        Ok(())
    }

    /// Pauses a job: the one at work stops at its next step (between two steps, never in the
    /// middle of one) and keeps its place; one in line is set aside until he resumes it.
    pub fn pause(&self, id: &str) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        let (status, title) = {
            let state = entry.lock();
            (state.summary.status, state.summary.title.clone())
        };
        match status {
            Status::Running => {
                entry.lock().pause = true;
                self.thread.append(
                    Speaker::Job,
                    Some(id),
                    TaskEvent::Job { job: id.to_owned(), title, state: "pausing".to_owned() },
                );
                self.state_changed();
            }
            Status::Queued => self.set_paused(&entry),
            _ => {
                return Err(TaskError::Conflict(
                    "하고 있거나 차례를 기다리는 일만 쉬기 가능.".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Moves a job in line one place earlier (`by` < 0) or later.
    pub fn move_job(&self, id: &str, by: i64) -> Result<(), TaskError> {
        let mut line: Vec<(String, Arc<TaskEntry>)> = self
            .tasks()
            .iter()
            .filter_map(|entry| {
                let state = entry.lock();
                (state.summary.kind == TaskKind::Job && state.summary.status == Status::Queued)
                    .then(|| (state.job.queued_at.clone().unwrap_or_default(), entry.clone()))
            })
            .collect();
        line.sort_by(|a, b| a.0.cmp(&b.0));
        let at =
            line.iter().position(|(_, entry)| entry.lock().summary.id == id).ok_or_else(|| {
                TaskError::Conflict("차례를 기다리는 일만 순서 변경 가능.".to_owned())
            })?;
        let to = if by < 0 { at.checked_sub(1) } else { Some(at + 1).filter(|n| *n < line.len()) };
        let Some(to) = to else { return Ok(()) };
        let (first, second) = (line[at].1.clone(), line[to].1.clone());
        let (a, b) = (line[at].0.clone(), line[to].0.clone());
        // Equal times would not change the order: the later one gets a moment more.
        let (a, b) = if a == b { (format!("{b}~"), a) } else { (a, b) };
        first.lock().job.queued_at = Some(b);
        second.lock().job.queued_at = Some(a);
        first.save();
        second.save();
        self.state_changed();
        Ok(())
    }

    /// Takes back words of his that wait for a job and have not reached it yet.
    pub fn withdraw(&self, id: &str, message: u64) -> Result<(), TaskError> {
        let entry = self.find(id)?;
        let queued = {
            let mut state = entry.lock();
            let before = state.queued.len();
            state.queued.retain(|m| m.id != message);
            if state.queued.len() == before {
                return Err(TaskError::Conflict("이미 전달됐거나 없는 말.".to_owned()));
            }
            state.queued.clone()
        };
        entry.live(TaskEvent::Queue { messages: queued });
        self.state_changed();
        Ok(())
    }

    /// He has seen a report: it leaves 확인 필요.
    pub fn review(&self, job: &str) -> Result<(), TaskError> {
        let entry = self.find(job)?;
        if entry.lock().summary.status.is_active() {
            return Err(TaskError::Conflict("아직 끝나지 않은 일.".to_owned()));
        }
        self.thread.append(Speaker::Owner, Some(job), TaskEvent::Reviewed { job: job.to_owned() });
        self.state_changed();
        Ok(())
    }

    /// The undo record behind `key`: a job's id, or `desk-<wake>`.
    fn undo_path(&self, key: &str) -> Result<PathBuf, TaskError> {
        let desk = key
            .strip_prefix("desk-")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !desk {
            self.find(key)?;
        }
        let path = undo::path_for(&self.dirs.root, key);
        if !path.exists() {
            return Err(TaskError::NotFound);
        }
        Ok(path)
    }

    /// What a report's undo record holds.
    pub fn undo_entries(&self, key: &str) -> Result<(undo::Summary, Vec<undo::Entry>), TaskError> {
        let path = self.undo_path(key)?;
        Ok((undo::summary(&path), undo::read(&path).0))
    }

    /// Takes back a report's changes, newest first; what changed since is left and named.
    pub fn undo(&self, key: &str) -> Result<UndoView, TaskError> {
        let path = self.undo_path(key)?;
        let job = self.find(key).ok();
        if job.as_ref().is_some_and(|entry| entry.lock().summary.status.is_active()) {
            return Err(TaskError::Conflict(
                "아직 하고 있는 일. 끝나거나 멈춘 뒤에 되돌리기 가능.".to_owned(),
            ));
        }
        let report = undo::undo(&path, &self.held, "owner")
            .map_err(|error| TaskError::Unavailable(format!("cannot undo: {error}")))?;
        let view = UndoView::from(report);
        let event = TaskEvent::Undone { key: key.to_owned(), report: view.clone() };
        let job_id = job.as_ref().map(|entry| entry.id());
        self.thread.append(Speaker::Owner, job_id.as_deref(), event.clone());
        if let Some(entry) = job {
            entry.push_late(event);
        }
        self.state_changed();
        Ok(view)
    }

    /// A report with its undo record, when it has one.
    pub(crate) fn with_undo(&self, finished: TaskEvent, key: &str) -> TaskEvent {
        let summary = undo::summary(&undo::path_for(&self.dirs.root, key));
        let undo = (summary.reversible + summary.unrecorded > 0).then(|| UndoRef {
            key: key.to_owned(),
            reversible: summary.reversible,
            unrecorded: summary.unrecorded,
        });
        match finished {
            TaskEvent::Finished { status, message, answer, transcript, report, reason, .. } => {
                TaskEvent::Finished { status, message, answer, transcript, report, reason, undo }
            }
            other => other,
        }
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
}

/// The id the routes use for the thread itself (its attachments, its working folder).
pub const THREAD_ID: &str = "thread";
/// The prompt of a fresh job: its opener says what to do.
const JOB_START: &str = "[Kairos] Begin the job described above.";

const SHUTDOWN_MESSAGE: &str = "앱이 닫혀 하던 일 멈춤. 다시 열면 이어서 진행 가능.";
const RESTART_MESSAGE: &str = "앱이 다시 시작되어 하던 일 끊김. 이어서 진행 가능.";

/// The card's job, when it is not the desk's.
fn owner_job(card: &Record) -> Option<String> {
    (card.owner != decisions::DESK).then(|| card.owner.clone())
}

/// The act's line, or the question.
fn action_label(card: &Record) -> String {
    match &card.ask {
        Ask::Action { label, .. } => label.clone(),
        Ask::Question { question } => question.clone(),
        Ask::Checkpoint { won, .. } => checkpoint_sentence(*won),
    }
}

/// The words that approve the only card when a message is nothing else.
const TYPED_YES: &[&str] = &[
    "응",
    "네",
    "넵",
    "예",
    "그래",
    "좋아",
    "ㅇㅇ",
    "ㅇㅋ",
    "오케이",
    "보내",
    "보내줘",
    "보내요",
    "허용",
    "허용해",
    "허용할게",
    "승인",
    "해",
    "해줘",
    "진행해",
    "계속해",
    "ok",
    "okay",
    "yes",
];

/// Whether the whole message is a short yes on the fixed list (a closing period or `!` aside).
pub(crate) fn is_typed_yes(text: &str) -> bool {
    let word = text.trim().trim_end_matches(['.', '!', '~', ' ']).to_lowercase();
    TYPED_YES.contains(&word.as_str())
}

/// The first `max` characters of a text, keeping its lines.
fn clip_lines(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// "이 일에 7천 원쯤 사용. 계속 진행?"
pub(crate) fn checkpoint_sentence(won: u64) -> String {
    format!("이 일에 {}쯤 사용. 계속 진행?", spoken_won(won))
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

/// A limit as the budget page shows it: "28,000원" (to the hundred won).
fn limit_won(won: f64) -> String {
    format!("{}원", group_won(((won.max(0.0) / 100.0).round() * 100.0) as u64))
}

/// Money spent as the spending page says it: "약 4,500원", "100원 미만", "0원".
fn spent_won(won: f64) -> String {
    if won <= 0.0 {
        "0원".to_owned()
    } else if won < 100.0 {
        "100원 미만".to_owned()
    } else {
        format!("약 {}원", group_won(((won / 100.0).round() * 100.0) as u64))
    }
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
            "이 일은 다른 곳(예: 터미널의 kairos resume)에서 이미 진행 중.".to_owned(),
        )),
        Err(error) => Err(TaskError::Unavailable(format!("cannot lock the job folder: {error}"))),
    }
}

/// The finished event for a run's result.
pub(crate) fn finished_event(
    result: Result<agent::Report, agent::AgentError>,
    won_per_usd: f64,
) -> TaskEvent {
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
                undo: None,
            };
        }
    };
    let transcript = store::transcript_path(&report.task_dir);
    let mut reason = None;
    let (status, message, answer) = match report.outcome {
        Outcome::Completed { answer } => (Status::Completed, "완료.".to_owned(), Some(answer)),
        Outcome::Partial { answer } => (
            Status::Partial,
            "일부만 완료. 남은 일은 보고 확인.".to_owned(),
            Some(answer).filter(|a| !a.trim().is_empty()),
        ),
        Outcome::Blocked { answer } => (
            Status::Blocked,
            "막혀서 더 진행 못 함.".to_owned(),
            Some(answer).filter(|a| !a.trim().is_empty()),
        ),
        Outcome::NeedsConfirmation { answer, reason: why } => {
            reason = Some(why.code().to_owned());
            let message = match why {
                agent::ConfirmReason::NoReport => {
                    "일을 했지만 결과 보고가 없어 완료 여부 확인 필요.".to_owned()
                }
                agent::ConfirmReason::Mismatch => {
                    "보고한 내용이 실제 파일과 맞지 않아 확인 필요.".to_owned()
                }
                agent::ConfirmReason::Question => "질문 남김. 답 대기.".to_owned(),
                agent::ConfirmReason::ContextWindow => {
                    "대화가 너무 길어져 멈춤. 완료 여부 확인 필요.".to_owned()
                }
                agent::ConfirmReason::EarlyStop { stop_reason } => {
                    format!("예상과 다르게 멈춤(사유: {stop_reason}). 완료 여부 확인 필요.")
                }
                agent::ConfirmReason::Empty => "아무 말 없이 끝남. 확인 필요.".to_owned(),
                agent::ConfirmReason::DeskLimit => {
                    "여기서 할 수 있는 만큼만 완료. 일로 넘겨 이어서 진행.".to_owned()
                }
            };
            (Status::NeedsConfirmation, message, Some(answer).filter(|a| !a.trim().is_empty()))
        }
        Outcome::Refused { category, answer } => (
            Status::Refused,
            format!(
                "이 일은 하지 않음{}.",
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
                format!(
                    "{which} 한도 {}에 닿아 멈춤 (쓴 돈 {}).",
                    limit_won(limit_usd * won_per_usd),
                    spent_won(spent_usd * won_per_usd)
                ),
                None,
            )
        }
        Outcome::Checkpoint { spent_usd } => (
            Status::NeedsConfirmation,
            format!("확인 지점 도달 (쓴 돈 {}).", spent_won(spent_usd * won_per_usd)),
            None,
        ),
        Outcome::TurnLimit { turns } => {
            (Status::TurnLimit, format!("한 번에 할 수 있는 만큼({turns}번) 진행함."), None)
        }
        Outcome::Paused => (Status::Paused, "요청대로 잠시 멈춤.".to_owned(), None),
        Outcome::Stopped { reason } => {
            let message = if reason.contains("Ctrl+Alt+Esc") {
                "비상 정지 단축키(Ctrl+Alt+Esc)로 멈춤.".to_owned()
            } else {
                reason
            };
            (Status::Stopped, message, None)
        }
    };
    let work = report.work.as_ref().map(ReportView::from);
    TaskEvent::Finished { status, message, answer, transcript, report: work, reason, undo: None }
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
        return Err(TaskError::BadRequest("메시지 입력 필요.".to_owned()));
    }
    if text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(TaskError::BadRequest(format!("메시지가 {MAX_MESSAGE_CHARS}자 초과.")));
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
        assert_eq!(checkpoint_sentence(7000), "이 일에 7천 원쯤 사용. 계속 진행?");
        assert_eq!(group_won(1_234_000), "1,234,000");
        assert_eq!(limit_won(20.0 * 1400.0), "28,000원");
        assert_eq!(spent_won(3.21 * 1400.0), "약 4,500원");
        assert_eq!(spent_won(0.01 * 1400.0), "100원 미만");
        assert_eq!(spent_won(0.0), "0원");
    }

    #[test]
    fn only_a_short_yes_is_a_typed_approval() {
        for yes in ["응", "네.", "보내", " 그래! ", "OK", "허용"] {
            assert!(is_typed_yes(yes), "{yes}");
        }
        for no in ["응?", "응 그런데 내일은?", "아니", "보내지 마", "네 근데 잠깐", ""]
        {
            assert!(!is_typed_yes(no), "{no}");
        }
    }
}
