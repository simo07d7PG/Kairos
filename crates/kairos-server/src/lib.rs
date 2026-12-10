//! HTTP API server and web UI.
//!
//! Everything under `/api` requires the access token, because the server can
//! run commands on this computer: without the token, any web page open in the
//! browser could send it requests. Request bodies must be JSON, which browsers
//! will not send cross-site without permission. Uploads are the exception:
//! they are raw bytes, but still need the token header, which browsers also
//! refuse to send cross-site without a permission check.
//!
//! In the desktop app the token is made at launch and lives only in memory
//! and in the window's address. `kairos serve` keeps a token file for the
//! link it prints, so a command run on this computer can read the token; for
//! that case every request that changes something (approvals above all)
//! also needs a second secret, made per process, handed to the page in the
//! printed link and never written down. That raises the bar for a command
//! that tries to approve its own requests; it is not isolation.

mod activity;
mod address_api;
mod app;
mod attachments;
mod changes;
mod config_api;
mod connections_api;
mod consolidate;
mod decisions;
mod desk;
mod erase;
mod events;
mod extensions;
mod followups;
mod hands_api;
mod host;
mod initiative;
mod jobs;
mod keys;
mod manage;
mod memory_api;
mod model_api;
mod native;
mod onboarding;
mod permissions_api;
mod preview;
mod reach;
mod rules_api;
mod security_api;
mod skill_drafts;
mod start;
mod store;
mod thread;
#[cfg(test)]
mod typegen;
mod wake;
mod web;

use std::{
    fs,
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub use activity::{Activity, Counts, Notable};
pub use app::{
    AppBridge, AppInfo, UpdateRefusal, UpdateState, UpdateStatus, WindowAction, WindowState,
};
pub use attachments::{AttachmentInfo, Kind as AttachmentKind, Upload};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path as UrlPath, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post, put},
};
pub use changes::ChangedFile;
pub use decisions::call_sha256;
pub use desk::{COLD_ROLL_AT, ROLL_AT, roll_at};
pub use events::{
    PlanStatus, PlanStep, QueuedMessage, ReportView, Status, TaskError, TaskEvent, TaskKind,
    TaskSnapshot, TaskSummary, UndoItem, UndoRef, UndoView,
};
use futures_util::{Stream, StreamExt, stream};
pub use jobs::{ClientFactory, ConfigState, JobView, PendingView, TaskManager, ThreadState};
use kairos_core::secrets::KeySource;
use kairos_tools::mcp::ConnState;
pub use keys::{KeyStore, SystemKeyStore};
pub use native::{
    Dictation, DictationError, FolderPicker, Opener, SystemBrowser, SystemDictation,
    SystemFolderPicker, SystemOpener,
};
pub use reach::{AWAY_AFTER, IdleProbe, MAX_UNSOLICITED};
pub use rules_api::Remember;
use serde::{Deserialize, Serialize};
use serde_json::json;
pub use start::{APP_TOKEN_ENV, Access, Listen, Server, start, start_state, start_with};
pub use thread::{Live, Speaker, ThreadEntry};
use tokio::net::TcpListener;
use tokio_stream::wrappers::{BroadcastStream, WatchStream};
pub use wake::{Wake, WakeKind};

/// How the access token is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenMode {
    /// Made at launch, never written to disk. `env_override`: it came from `KAIROS_APP_TOKEN`.
    Memory { env_override: bool },
    /// Kept in a file in the data folder, for the link `kairos serve` prints.
    File,
}

impl TokenMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Memory { .. } => "memory",
            Self::File => "file",
        }
    }

    pub(crate) fn env_override(self) -> bool {
        matches!(self, Self::Memory { env_override: true })
    }
}

/// Shared state for request handlers.
#[derive(Clone)]
pub struct AppState {
    tasks: Arc<TaskManager>,
    token: Arc<str>,
    token_mode: TokenMode,
    /// A second secret that requests which change something must carry, when set.
    guard: Option<Arc<str>>,
    /// The address the server listens on, once it does.
    listen: Arc<std::sync::OnceLock<SocketAddr>>,
    keys: Arc<dyn KeyStore>,
    picker: Arc<dyn FolderPicker>,
    opener: Arc<dyn Opener>,
    /// Opens Windows voice typing on request.
    dictation: Arc<dyn Dictation>,
    /// Opens sign-in pages for connected services.
    browser: Arc<dyn kairos_tools::mcp::oauth::BrowserOpener>,
    /// Looks for the programs recommended connections need.
    checker: Arc<dyn kairos_core::recommended::Checker>,
    /// Set while the folder dialog is open; a second request is refused.
    dialog_open: Arc<AtomicBool>,
    /// The desktop app around the server, if there is one.
    app: Option<Arc<dyn AppBridge>>,
}

impl AppState {
    pub fn new(tasks: TaskManager, token: String) -> Self {
        let tasks = Arc::new(tasks);
        tasks.bind();
        Self {
            tasks,
            token: token.into(),
            token_mode: TokenMode::Memory { env_override: false },
            guard: None,
            listen: Arc::default(),
            keys: Arc::new(SystemKeyStore),
            picker: Arc::new(SystemFolderPicker),
            opener: Arc::new(SystemOpener),
            dictation: Arc::new(SystemDictation),
            browser: Arc::new(SystemBrowser),
            checker: Arc::new(kairos_core::recommended::SystemChecker),
            dialog_open: Arc::default(),
            app: None,
        }
    }

    /// Requires `secret` (header `X-Kairos-Guard`) on every request that changes something.
    #[must_use]
    pub fn with_guard(mut self, secret: String) -> Self {
        self.guard = Some(secret.into());
        self
    }

    /// Says how the token is kept, for the settings screen.
    #[must_use]
    pub fn with_token_mode(mut self, mode: TokenMode) -> Self {
        self.token_mode = mode;
        self
    }

    pub(crate) fn listen_addr(&self) -> Option<SocketAddr> {
        self.listen.get().copied()
    }

    /// Connects the desktop app, so the page can ask it to quit and the
    /// settings can show what it can do.
    #[must_use]
    pub fn with_app(mut self, app: Arc<dyn AppBridge>) -> Self {
        self.app = Some(app);
        self
    }

    /// Whether the native folder dialog is open right now.
    pub fn folder_dialog_open(&self) -> bool {
        self.dialog_open.load(Ordering::Acquire)
    }

    /// Replaces the native folder dialog.
    #[must_use]
    pub fn with_folder_picker(mut self, picker: Arc<dyn FolderPicker>) -> Self {
        self.picker = picker;
        self
    }

    /// Replaces how files and folders are opened on the desktop.
    #[must_use]
    pub fn with_opener(mut self, opener: Arc<dyn Opener>) -> Self {
        self.opener = opener;
        self
    }

    /// Replaces how voice typing is opened.
    #[must_use]
    pub fn with_dictation(mut self, dictation: Arc<dyn Dictation>) -> Self {
        self.dictation = dictation;
        self
    }

    /// Replaces how sign-in pages are opened.
    #[must_use]
    pub fn with_browser(
        mut self,
        browser: Arc<dyn kairos_tools::mcp::oauth::BrowserOpener>,
    ) -> Self {
        self.browser = browser;
        self
    }

    /// Replaces how the programs recommended connections need are looked for.
    #[must_use]
    pub fn with_checker(mut self, checker: Arc<dyn kairos_core::recommended::Checker>) -> Self {
        self.checker = checker;
        self
    }

    /// Replaces where `/api/key` saves the key.
    #[must_use]
    pub fn with_key_store(mut self, keys: Arc<dyn KeyStore>) -> Self {
        self.keys = keys;
        self
    }

    pub fn tasks(&self) -> &TaskManager {
        &self.tasks
    }

    pub fn tasks_arc(&self) -> Arc<TaskManager> {
        self.tasks.clone()
    }
}

#[derive(Debug, Serialize)]
struct Health {
    status: &'static str,
    name: &'static str,
    version: &'static str,
}

async fn healthz() -> Json<Health> {
    Json(Health { status: "ok", name: "kairos", version: kairos_core::VERSION })
}

/// Routes served by the API server.
pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/info", get(info))
        .route("/security", get(security_api::view))
        .route("/security/changes/{id}", get(security_api::change_diff))
        .route("/security/changes/{id}/resolve", post(security_api::resolve))
        .route("/skills", get(list_skills))
        .route(
            "/skills/{name}",
            get(manage::skill_read).put(manage::skill_write).delete(manage::skill_delete),
        )
        .route("/skills/{name}/file", get(manage::skill_file))
        .route("/skills/{name}/rename", post(manage::skill_rename))
        .route("/skills/{name}/history", get(manage::skill_history))
        .route("/skills/{name}/version", get(manage::skill_version))
        .route("/skills/{name}/restore", post(manage::skill_restore))
        .route("/deleted-skills", get(manage::skills_deleted))
        .route("/memory", get(memory_api::overview))
        .route(
            "/memory/lines/{id}",
            axum::routing::patch(memory_api::edit_line).delete(memory_api::forget_line),
        )
        .route("/memory/lines/{id}/cancel", post(memory_api::cancel_line))
        .route("/memory/lines/{id}/history", get(memory_api::line_history))
        .route("/memory/lines/{id}/restore", post(memory_api::restore_line))
        .route("/memory/proposals/{id}", post(consolidate::answer))
        .route("/skill-drafts/{id}", post(skill_drafts::answer))
        .route("/suggestions/{id}", post(initiative::answer))
        .route("/initiative", get(initiative::view))
        .route("/goals/{id}/close", post(initiative::close_goal))
        .route("/extensions", get(extensions::list))
        .route("/extensions/panels", get(extensions::panels))
        .route("/extensions/{id}", axum::routing::delete(extensions::remove))
        .route("/extensions/{id}/enabled", post(extensions::set_enabled))
        .route("/extensions/{id}/restore", post(extensions::restore))
        .route("/extensions/{id}/history", get(extensions::history))
        .route("/extensions/{id}/revert", post(extensions::revert))
        .route("/extensions/{id}/revise", post(extensions::revise))
        .route("/extensions/{id}/refresh", post(extensions::refresh))
        .route("/extension-drafts/{id}", post(extensions::answer_draft))
        .route("/extension-drafts/{id}/revise", post(extensions::revise_draft))
        .route("/journal", get(memory_api::journal_day))
        .route("/onboarding", get(onboarding::view))
        .route("/onboarding/start", post(onboarding::start))
        .route("/usage", get(manage::usage))
        .route("/grants", get(hands_api::grants))
        .route("/grants/{id}", axum::routing::delete(hands_api::revoke))
        .route("/permissions", get(permissions_api::get))
        .route("/permissions/move", post(permissions_api::move_to))
        .route("/permissions/grants", post(permissions_api::grant))
        .route("/undo/{key}", get(hands_api::undo_view).post(hands_api::undo))
        .route("/held", get(hands_api::held_list))
        .route("/held/{id}/restore", post(hands_api::held_restore))
        .route("/held/{id}/empty", post(hands_api::held_empty))
        .route("/config", get(get_config).put(put_config))
        .route("/address", get(address_api::get).put(address_api::put))
        .route("/history/erase", post(erase::erase))
        .route("/history/erased", get(erase::list))
        .route("/history/erased/{id}/restore", post(erase::restore))
        .route("/history/erased/{id}/purge", post(erase::purge))
        .route("/connections", get(connections_api::list).post(connections_api::add))
        .route("/connections/recommended", get(connections_api::recommended))
        .route(
            "/connections/{name}",
            axum::routing::put(connections_api::edit)
                .patch(connections_api::patch)
                .delete(connections_api::remove),
        )
        .route("/connections/{name}/tools", get(connections_api::tools))
        .route("/connections/{name}/reconnect", post(connections_api::reconnect))
        .route("/connections/{name}/login", post(connections_api::login))
        .route("/connections/{name}/login/cancel", post(connections_api::cancel_login))
        .route("/connections/{name}/logout", post(connections_api::logout))
        .route("/app/quit", post(app_quit))
        .route("/app/quick/close", post(quick_close))
        .route("/app/quick/hold", post(quick_hold))
        .route("/app/test-notification", post(test_notification))
        .route("/app/dictation", post(dictation))
        .route("/app/window", get(window_state).post(window_action))
        .route("/app/update", get(update_status))
        .route("/app/update/check", post(update_check))
        .route("/app/update/install", post(update_install))
        .route("/followups", get(followups::list))
        .route("/followups/{id}", axum::routing::patch(followups::edit))
        .route("/followups/{id}/snooze", post(followups::snooze))
        .route("/followups/{id}/cancel", post(followups::cancel))
        .route("/presence", put(put_presence))
        .route("/notable", get(notable_events))
        .route("/key", put(save_key).delete(delete_key))
        .route("/thread", get(thread_window))
        .route("/thread/events", get(thread_events))
        .route("/thread/state", get(thread_state))
        .route("/thread/model", get(model_api::get).put(model_api::put))
        .route("/thread/messages", post(post_message))
        .route("/thread/reviewed", post(reviewed))
        .route("/decisions/{id}/approve", post(approve))
        .route("/decisions/{id}/answer", post(answer))
        .route("/records", get(list_records))
        .route("/tasks", get(list_tasks))
        .route("/tasks/{id}", get(get_task))
        .route("/tasks/{id}/events", get(task_events))
        .route("/tasks/{id}/stop", post(stop_task))
        .route("/tasks/{id}/pause", post(pause_task))
        .route("/tasks/{id}/resume", post(resume_task))
        .route("/tasks/{id}/move", post(move_task))
        .route("/tasks/{id}/queued/{message}", axum::routing::delete(withdraw_message))
        .route("/tasks/{id}/open", post(open_in_desktop))
        .route("/tasks/{id}/attachments/{name}", get(attachment))
        .route("/tasks/{id}/screens/{name}", get(screen))
        .route("/tasks/{id}/file", get(task_file))
        .route("/uploads", post(upload))
        .route("/dialogs/folder", post(pick_folder))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_guard))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token))
        .with_state(state);

    Router::new().route("/healthz", get(healthz)).nest("/api", api).fallback(web::static_file)
}

/// Serves on `bind` until `shutdown` completes, then stops running tasks.
pub async fn serve(
    bind: SocketAddr,
    state: AppState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let listener = TcpListener::bind(bind).await?;
    serve_listener(listener, state, shutdown).await
}

/// How long requests still open may hold up shutdown. Event streams end at once; this only
/// bounds a request that never finishes on its own, such as a folder dialog left open.
pub const DRAIN_LIMIT: Duration = Duration::from_secs(3);

/// Like [`serve`], on a listener that is already bound.
pub(crate) async fn serve_listener(
    listener: TcpListener,
    state: AppState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let addr = listener.local_addr()?;
    let _ = state.listen.set(addr);
    kairos_core::policy::register_listen_addr(addr);
    if !addr.ip().is_loopback() {
        tracing::warn!(%addr, "listening on a non-loopback address; protect the access token");
    }
    tracing::info!(%addr, "server listening");
    let tasks = state.tasks.clone();
    let signal = {
        let tasks = tasks.clone();
        async move {
            shutdown.await;
            // Graceful shutdown waits for every response to end, event streams included.
            tasks.begin_shutdown();
        }
    };
    let serving = axum::serve(listener, router(state)).with_graceful_shutdown(signal).into_future();
    let closed = tasks.closed();
    let drain_limit = async move {
        closed.await;
        tokio::time::sleep(DRAIN_LIMIT).await;
    };
    let result = tokio::select! {
        result = serving => result,
        () = drain_limit => {
            tracing::warn!(
                seconds = DRAIN_LIMIT.as_secs(),
                "requests were still open after the shutdown signal; stopping without them"
            );
            Ok(())
        }
    };
    tasks.stop_all();
    result
}

/// An event stream response that ends when the server starts closing, so a page that follows
/// it never holds up shutdown. Every server-sent event stream goes through here.
fn event_stream(
    state: &AppState,
    events: impl Stream<Item = Result<Event, axum::Error>> + Send + 'static,
) -> Response {
    let events = events.take_until(state.tasks().closed());
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}

/// Reads the access token from `path`, creating a random one if needed.
pub fn load_or_create_token(path: &Path) -> io::Result<String> {
    if let Ok(existing) = fs::read_to_string(path) {
        let token = existing.trim();
        if token.len() >= 32 {
            return Ok(token.to_owned());
        }
    }
    let token = start::random_hex()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, &token)?;
    Ok(token)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn require_token(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let supplied = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    if constant_time_eq(supplied.as_bytes(), state.token.as_bytes()) {
        next.run(request).await
    } else {
        error(
            StatusCode::UNAUTHORIZED,
            "접근 토큰이 없거나 맞지 않음. `kairos serve`가 출력한 링크로 열기.",
        )
    }
}

/// Requests that change nothing that matters, or only what the page must be able to do
/// without the second secret.
fn needs_guard(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return false;
    }
    let path = path.strip_prefix("/api").unwrap_or(path);
    let harmless_exact = [
        "/presence",
        "/uploads",
        "/dialogs/folder",
        "/app/quick/close",
        "/app/quick/hold",
        "/app/test-notification",
        "/app/window",
    ];
    if harmless_exact.contains(&path) {
        return false;
    }
    // Stopping or pausing a job and opening its folder grant nothing.
    let tail = path.strip_prefix("/tasks/").and_then(|rest| rest.split_once('/'));
    !matches!(tail, Some((_, "stop" | "pause" | "open")))
}

async fn require_guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(secret) = state.guard.clone() else { return next.run(request).await };
    if !needs_guard(request.method(), request.uri().path()) {
        return next.run(request).await;
    }
    let supplied =
        request.headers().get("x-kairos-guard").and_then(|value| value.to_str().ok()).unwrap_or("");
    if constant_time_eq(supplied.as_bytes(), secret.as_bytes()) {
        next.run(request).await
    } else {
        error(
            StatusCode::FORBIDDEN,
            "이 요청은 `kairos serve`가 출력한 링크로 연 화면에서만 전송 가능. 터미널에 나온 링크(주소 끝의 guard 포함)로 다시 열기.",
        )
    }
}

pub(crate) fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(crate) fn task_error(failure: TaskError) -> Response {
    match failure {
        TaskError::NotFound => error(StatusCode::NOT_FOUND, "해당 일 없음."),
        TaskError::BadRequest(message) => error(StatusCode::BAD_REQUEST, &message),
        TaskError::Forbidden(message) => error(StatusCode::FORBIDDEN, &message),
        TaskError::Conflict(message) => error(StatusCode::CONFLICT, &message),
        TaskError::Unavailable(message) => error(StatusCode::SERVICE_UNAVAILABLE, &message),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
struct Info {
    version: &'static str,
    /// Short git commit of the build (`unknown` when it was built without git).
    commit: &'static str,
    /// UTC build date, `YYYY-MM-DD`.
    build_date: &'static str,
    model: String,
    effort: &'static str,
    default_workdir: String,
    data_dir: String,
    api_key: bool,
    /// `"env"` or `"store"`; the environment variable wins over the store.
    #[cfg_attr(test, ts(type = "\"env\" | \"store\" | null"))]
    key_source: Option<&'static str>,
    /// Whether this PC can save a key from the UI.
    can_save_key: bool,
    /// Whether the server can open the native folder dialog.
    folder_dialog: bool,
    per_task_usd: f64,
    daily_usd: f64,
    /// Won per US dollar, for the amounts shown in won.
    won_per_usd: f64,
    /// Screen control is on and available.
    desktop: bool,
    web: bool,
    memory: bool,
    skills: bool,
    /// This PC can control the screen at all (the setting may be off).
    desktop_supported: bool,
    /// Models to offer, newest first.
    models: Vec<String>,
    /// Largest memory file, in bytes.
    #[cfg_attr(test, ts(type = "number"))]
    memory_max_bytes: usize,
    #[cfg_attr(test, ts(type = "number"))]
    skill_max_bytes: usize,
    #[cfg_attr(test, ts(type = "number"))]
    skill_max_description: usize,
    mcp: Vec<McpInfo>,
    /// What the desktop app around the server can do (all off in a browser).
    app: AppInfo,
    /// The app's own update (never supported in a browser).
    update: UpdateStatus,
    /// Voice input: the settings and which route this server offers.
    voice: VoiceInfo,
    /// What protects Kairos itself: token handling, command review, tamper checks.
    security: security_api::SecurityInfo,
    /// How Kairos addresses the owner (`[owner] address`), for the screens' own words.
    address: String,
}

/// Voice input as the page needs it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
struct VoiceInfo {
    /// `voice.enabled`.
    enabled: bool,
    /// `voice.language`: `auto`, `ko-KR` or `en-US`.
    language: String,
    /// The app can open Windows voice typing for the page (`POST /api/app/dictation`).
    /// Without it the page falls back to the browser's own speech recognition, if any.
    windows: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
struct McpInfo {
    name: String,
    /// Tools offered, when the service is connected.
    tools: Option<usize>,
    error: Option<String>,
    /// `connecting`, `connected`, `failed`, `needs_login`, `logging_in` or `disabled`.
    state: String,
}

fn voice_info(state: &AppState) -> VoiceInfo {
    let voice = state.tasks().config_state().map(|config| config.running.voice).unwrap_or_default();
    VoiceInfo {
        enabled: voice.enabled,
        language: voice.language,
        windows: state.app.is_some() && state.dictation.available(),
    }
}

async fn info(State(state): State<AppState>) -> Json<Info> {
    Json(full_info(&state))
}

fn full_info(state: &AppState) -> Info {
    let tasks = state.tasks();
    let settings = tasks.settings();
    let toolbox = tasks.toolbox();
    Info {
        version: kairos_core::VERSION,
        commit: kairos_core::GIT_COMMIT,
        build_date: kairos_core::BUILD_DATE,
        model: settings.model.clone(),
        effort: settings.effort.as_str(),
        default_workdir: tasks.default_workdir().display().to_string(),
        data_dir: tasks.data_dir().display().to_string(),
        api_key: tasks.client_available(),
        key_source: state.keys.active_source().map(|source| match source {
            KeySource::Environment => "env",
            KeySource::CredentialManager => "store",
        }),
        can_save_key: state.keys.supported(),
        folder_dialog: state.picker.available(),
        per_task_usd: settings.per_task_usd,
        daily_usd: settings.daily_usd,
        won_per_usd: settings.won_per_usd,
        desktop: toolbox.desktop.is_some(),
        web: toolbox.web,
        memory: toolbox.memory.is_some(),
        skills: toolbox.skills.is_some(),
        desktop_supported: tasks.desktop_supported(),
        models: kairos_llm::models::current().offered(),
        memory_max_bytes: kairos_tools::memory::MAX_FILE_BYTES,
        skill_max_bytes: kairos_tools::skills::MAX_BODY_BYTES,
        skill_max_description: kairos_tools::skills::MAX_DESCRIPTION_CHARS,
        mcp: toolbox
            .mcp
            .as_ref()
            .map(|connections| {
                connections
                    .hub()
                    .status()
                    .into_iter()
                    .map(|s| McpInfo {
                        tools: matches!(s.state, ConnState::Connected).then_some(s.tools),
                        state: connections_api::state_name(&s.state).to_owned(),
                        error: s.result().err().filter(|_| {
                            matches!(s.state, ConnState::Failed(_) | ConnState::NeedsLogin(_))
                        }),
                        name: s.name,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        app: state.app.as_ref().map_or_else(AppInfo::browser, |app| app.info()),
        update: update_view(state),
        voice: voice_info(state),
        security: security_api::info(state),
        address: tasks.address(),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "Skill"))]
#[derive(Serialize)]
struct SkillItem {
    name: String,
    description: String,
    /// RFC 3339.
    updated: String,
}

/// Saved skills, most recently updated first.
async fn list_skills(State(state): State<AppState>) -> Json<Vec<SkillItem>> {
    let skills = kairos_tools::skills::Skills::new(state.tasks().dirs().skills.clone()).list();
    Json(
        skills
            .into_iter()
            .map(|skill| SkillItem {
                name: skill.name,
                description: skill.description,
                updated: chrono::DateTime::<chrono::Utc>::from(skill.updated).to_rfc3339(),
            })
            .collect(),
    )
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "SaveKeyBody"))]
#[derive(Deserialize)]
struct KeyBody {
    key: String,
}

const KEY_UNSUPPORTED: &str =
    "이 PC에서는 앱에서 키 저장 불가. ANTHROPIC_API_KEY 환경 변수를 설정한 뒤 다시 시작 필요.";

// The key is never logged or echoed, here or in errors.
async fn save_key(State(state): State<AppState>, Json(body): Json<KeyBody>) -> Response {
    if !state.keys.supported() {
        return error(StatusCode::NOT_IMPLEMENTED, KEY_UNSUPPORTED);
    }
    let key = match kairos_core::secrets::validate_key(&body.key) {
        Ok(key) => key,
        Err(_) if body.key.trim().is_empty() => {
            return error(StatusCode::BAD_REQUEST, "키 입력 필요.");
        }
        Err(_) => {
            return error(StatusCode::BAD_REQUEST, "키에 공백 있음. 키만 그대로 붙여 넣기.");
        }
    };
    match state.keys.save(key) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => {
            tracing::warn!(error = %failure, "cannot save the API key");
            error(StatusCode::INTERNAL_SERVER_ERROR, "키 저장 실패. 로그 확인 필요.")
        }
    }
}

async fn delete_key(State(state): State<AppState>) -> Response {
    if !state.keys.supported() {
        return error(StatusCode::NOT_IMPLEMENTED, KEY_UNSUPPORTED);
    }
    match state.keys.delete() {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => {
            tracing::warn!(error = %failure, "cannot delete the API key");
            error(StatusCode::INTERNAL_SERVER_ERROR, "키 삭제 실패. 로그 확인 필요.")
        }
    }
}

async fn list_tasks(State(state): State<AppState>) -> Json<Vec<TaskSummary>> {
    Json(state.tasks().list())
}

async fn get_task(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().snapshot(&id) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => task_error(error),
    }
}

/// Server-sent events: a `snapshot` with everything so far, then one
/// `event` per update. A `resync` event means updates were missed and the
/// client should reconnect.
async fn task_events(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let (snapshot, receiver) = match state.tasks().subscribe(&id) {
        Ok(pair) => pair,
        Err(error) => return task_error(error),
    };
    let first = stream::once(async move { Event::default().event("snapshot").json_data(snapshot) });
    let rest = BroadcastStream::new(receiver).map(|item| match item {
        Ok(event) => Event::default().event("event").json_data(event),
        Err(_) => Ok(Event::default().event("resync").data("{}")),
    });
    event_stream(&state, first.chain(rest))
}

async fn stop_task(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().stop(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

async fn resume_task(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().resume(&id) {
        Ok(summary) => Json(summary).into_response(),
        Err(error) => task_error(error),
    }
}

/// The job at work stops at its next step and keeps its place; one in line is set aside.
async fn pause_task(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().pause(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct MoveBody {
    /// -1: one place earlier in line; 1: one place later.
    #[cfg_attr(test, ts(type = "number"))]
    by: i64,
}

async fn move_task(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<MoveBody>,
) -> Response {
    match state.tasks().move_job(&id, body.by) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

/// He takes back words that wait for a job.
async fn withdraw_message(
    State(state): State<AppState>,
    UrlPath((id, message)): UrlPath<(String, u64)>,
) -> Response {
    match state.tasks().withdraw(&id, message) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct ReviewedBody {
    job: String,
}

/// He has seen a report.
async fn reviewed(State(state): State<AppState>, Json(body): Json<ReviewedBody>) -> Response {
    match state.tasks().review(&body.job) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct ApprovalBody {
    approved: bool,
    /// With an approval: give a grant for this kind of act ("이런 건 앞으로 묻지 말고").
    #[serde(default)]
    grant: bool,
    /// With an approval: remember it for the rest of this job.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    remember: Option<Remember>,
}

/// He answers a decision card (or the checkpoint: approved goes on, declined stops).
async fn approve(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<ApprovalBody>,
) -> Response {
    match state.tasks().approve(id, body.approved, body.grant, body.remember) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct AnswerBody {
    /// Empty skips the question.
    answer: String,
}

async fn answer(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<AnswerBody>,
) -> Response {
    match state.tasks().answer(id, &body.answer) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[derive(Deserialize)]
struct WindowQuery {
    /// Entries before this number; the newest when absent.
    #[serde(default)]
    before: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
}

/// A page of the thread, oldest first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
struct ThreadWindow {
    entries: Vec<ThreadEntry>,
    /// Older entries remain before the first one.
    has_more: bool,
}

async fn thread_window(
    State(state): State<AppState>,
    Query(query): Query<WindowQuery>,
) -> Json<ThreadWindow> {
    let limit = query.limit.unwrap_or(thread::PAGE).clamp(1, 1000);
    let (entries, has_more) = state.tasks().thread().window(query.before, limit);
    Json(ThreadWindow { entries, has_more })
}

async fn thread_state(State(state): State<AppState>) -> Json<ThreadState> {
    Json(state.tasks().thread_state())
}

/// What `/thread/events` sends first: the newest page and the state.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
struct ThreadSnapshot {
    entries: Vec<ThreadEntry>,
    has_more: bool,
    state: ThreadState,
    /// Changes when entries were taken out or put back: a client that kept older pages from
    /// another epoch drops them.
    #[cfg_attr(test, ts(type = "number"))]
    epoch: u64,
}

/// Server-sent events: a `snapshot` (the newest page and the state), then an `entry` per new
/// entry (pieces of streamed text carry the number of the entry they grow) and a `state` when
/// the job lane, the desk or the cards change. A `resync` means entries were missed and the
/// client should reconnect; a `reset` means entries were erased or brought back, and the
/// client reconnects and keeps nothing from before.
async fn thread_events(State(state): State<AppState>) -> Response {
    let manager = state.tasks_arc();
    let epoch = manager.thread().epoch();
    let (entries, has_more, receiver) = manager.thread().follow(thread::PAGE);
    let mut watch = manager.state_watch();
    watch.mark_unchanged();
    let snapshot = ThreadSnapshot { entries, has_more, state: manager.thread_state(), epoch };
    let first = stream::once(async move { Event::default().event("snapshot").json_data(snapshot) });
    let entries = BroadcastStream::new(receiver).map(|item| match item {
        Ok(thread::Live::Entry(entry)) => Event::default().event("entry").json_data(entry),
        Ok(thread::Live::Reset) => Ok(Event::default().event("reset").data("{}")),
        Err(_) => Ok(Event::default().event("resync").data("{}")),
    });
    let states = WatchStream::from_changes(watch)
        .map(move |_| Event::default().event("state").json_data(manager.thread_state()));
    event_stream(&state, first.chain(stream::select(entries, states)))
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "ThreadMessageBody"))]
#[derive(Deserialize)]
struct MessageBody {
    text: String,
    /// Ids returned by `POST /api/uploads`.
    #[serde(default)]
    uploads: Vec<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
struct Posted {
    /// The message's number in the thread.
    #[cfg_attr(test, ts(type = "number"))]
    seq: u64,
}

async fn post_message(State(state): State<AppState>, Json(body): Json<MessageBody>) -> Response {
    match state.tasks().post_message(&body.text, &body.uploads) {
        Ok(seq) => (StatusCode::ACCEPTED, Json(Posted { seq })).into_response(),
        Err(error) => task_error(error),
    }
}

/// 기록: old conversations and the jobs that ended, newest first.
async fn list_records(State(state): State<AppState>) -> Json<Vec<TaskSummary>> {
    Json(state.tasks().records())
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    name: String,
}

/// Stores one file, sent as the raw request body with its name in `?name=`.
/// The content type the client claims is ignored.
async fn upload(
    State(state): State<AppState>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Response {
    let bytes = match axum::body::to_bytes(body, attachments::MAX_FILE_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return task_error(TaskError::BadRequest(attachments::UploadError::TooLarge.message()));
        }
    };
    let name = query.name;
    // Writing a large file must not hold up the server's other requests.
    let stored = tokio::task::spawn_blocking(move || state.tasks().upload(&name, &bytes)).await;
    match stored {
        Ok(Ok(upload)) => (StatusCode::CREATED, Json(upload)).into_response(),
        Ok(Err(failure)) => task_error(failure),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "파일 저장 실패."),
    }
}

/// An attachment of a task, for the timeline's thumbnails. Only plain file
/// names inside that task's attachments folder are served.
async fn attachment(
    State(state): State<AppState>,
    UrlPath((id, name)): UrlPath<(String, String)>,
) -> Response {
    let path = match state.tasks().attachment_file(&id, &name) {
        Ok(path) => path,
        Err(failure) => return task_error(failure),
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return error(StatusCode::NOT_FOUND, "파일 읽기 불가.");
    };
    // The type comes from the bytes, and anything but a picture is a download.
    let kind = attachments::image_type(&bytes[..bytes.len().min(32)]);
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(kind.unwrap_or("application/octet-stream")),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    headers
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, max-age=3600"));
    if kind.is_none() {
        headers.insert(header::CONTENT_DISPOSITION, header::HeaderValue::from_static("attachment"));
    }
    response
}

/// A screenshot Claude took during the task, for the timeline and its viewer.
/// Only the numbered PNG files in that task's screens folder are served.
async fn screen(
    State(state): State<AppState>,
    UrlPath((id, name)): UrlPath<(String, String)>,
) -> Response {
    let path = match state.tasks().screen_file(&id, &name) {
        Ok(path) => path,
        Err(failure) => return task_error(failure),
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return error(StatusCode::NOT_FOUND, "파일 읽기 불가.");
    };
    if attachments::image_type(&bytes[..bytes.len().min(32)]) != Some("image/png") {
        return error(StatusCode::NOT_FOUND, "파일 읽기 불가.");
    }
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static("image/png"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    headers
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, max-age=3600"));
    response
}

#[derive(Deserialize)]
struct FileQuery {
    #[serde(default)]
    path: String,
    /// `attachments` reads from the task's attachments folder, by name. Otherwise
    /// the path is in the working folder (relative, or absolute).
    #[serde(default)]
    from: String,
}

/// A file of the task for the preview panel. Same containment as `open`; the
/// content type comes from a short list (see `preview`), and a file over the
/// size cap answers 413 with its size.
async fn task_file(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Query(query): Query<FileQuery>,
) -> Response {
    if query.path.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "파일 경로 필요.");
    }
    let target = if query.from == "attachments" {
        state.tasks().attachment_file(&id, &query.path)
    } else {
        state.tasks().open_target(&id, Some(&query.path))
    };
    let path = match target {
        Ok(path) => path,
        Err(failure) => return task_error(failure),
    };
    if !path.is_file() {
        return error(StatusCode::BAD_REQUEST, "폴더는 미리 보기 불가.");
    }
    let read = tokio::task::spawn_blocking(move || preview::read(&path)).await;
    let (content_type, bytes) = match read {
        Ok(Ok(preview::Preview::File { content_type, bytes })) => (content_type, bytes),
        Ok(Ok(preview::Preview::TooLarge { size })) => {
            let message = format!(
                "파일이 커서 미리 보기 불가 ({}MB 초과).",
                preview::MAX_PREVIEW_BYTES / (1024 * 1024)
            );
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": message, "size": size })),
            )
                .into_response();
        }
        Ok(Err(_)) | Err(_) => {
            return error(StatusCode::NOT_FOUND, "파일 읽기 불가.");
        }
    };
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(content_type));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    // If a response is ever opened as a page, it can do nothing.
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    headers.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    if content_type == preview::BINARY {
        headers.insert(header::CONTENT_DISPOSITION, header::HeaderValue::from_static("attachment"));
    }
    response
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "OpenBody"))]
#[derive(Deserialize)]
struct OpenRequest {
    /// Absolute, or relative to the working folder. The working folder itself when omitted.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    path: Option<String>,
    /// Show the file in the file manager instead of opening it.
    #[serde(default)]
    reveal: bool,
}

async fn open_in_desktop(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<OpenRequest>,
) -> Response {
    let target = match state.tasks().open_target(&id, body.path.as_deref()) {
        Ok(path) => path,
        Err(failure) => return task_error(failure),
    };
    // Opening would start a program; showing it in its folder is safe.
    if !body.reveal && target.is_file() && native::runs_code(&target) {
        return error(StatusCode::FORBIDDEN, "실행 파일은 바로 열지 않음. '폴더에서 보기' 사용.");
    }
    let opener = state.opener.clone();
    let reveal = body.reveal;
    let done = tokio::task::spawn_blocking(move || {
        if reveal { opener.reveal(&target) } else { opener.open(&target) }
    })
    .await;
    match done {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(failure)) => {
            tracing::warn!(error = %failure, "cannot open a path");
            error(StatusCode::INTERNAL_SERVER_ERROR, "파일 열기 실패. 로그 확인 필요.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "파일 열기 실패."),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "FolderDialogBody"))]
#[derive(Deserialize)]
struct FolderRequest {
    /// Folder the dialog starts in.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    start: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "FolderDialogResult"))]
#[derive(Serialize)]
struct FolderChoice {
    /// The chosen folder, or null when the dialog was cancelled.
    path: Option<String>,
}

/// Clears the "dialog open" flag however the request ends.
struct DialogGuard(Arc<AtomicBool>);

impl Drop for DialogGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

async fn pick_folder(State(state): State<AppState>, body: Option<Json<FolderRequest>>) -> Response {
    if !state.picker.available() {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "이 PC에서는 폴더 선택 창 사용 불가. 폴더 경로 직접 입력 필요.",
        );
    }
    if state.dialog_open.swap(true, Ordering::AcqRel) {
        return error(StatusCode::CONFLICT, "폴더 선택 창이 이미 열려 있음.");
    }
    let guard = DialogGuard(state.dialog_open.clone());
    let start = body.and_then(|Json(body)| body.start).map(PathBuf::from);
    let picker = state.picker.clone();
    // The dialog waits for the user, so it runs on a thread of its own.
    let chosen = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        picker.pick(start.as_deref())
    })
    .await;
    match chosen {
        Ok(Ok(path)) => Json(FolderChoice {
            path: path.map(|path| store::strip_verbatim(path).display().to_string()),
        })
        .into_response(),
        Ok(Err(failure)) => {
            tracing::warn!(error = %failure, "folder dialog failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "폴더 선택 창 열기 실패.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "폴더 선택 창 열기 실패."),
    }
}

async fn get_config(State(state): State<AppState>) -> Response {
    match state.tasks().config_state() {
        Some(config) => Json(config_api::view(&config)).into_response(),
        None => error(StatusCode::SERVICE_UNAVAILABLE, "이렇게 실행할 때는 설정 변경 불가."),
    }
}

async fn put_config(
    State(state): State<AppState>,
    Json(body): Json<config_api::ConfigChanges>,
) -> Response {
    let saved = tokio::task::spawn_blocking(move || {
        let saved = state.tasks().update_config(|current| config_api::save(current, &body));
        // The app applies what lives in its process (autostart, shortcut) before the
        // answer goes out, so the settings page reads the outcome right after saving.
        if let (Some(Ok(config)), Some(app)) = (&saved, &state.app) {
            app.apply_config(&config.running);
        }
        saved.map(|result| result.map(|config| config_api::view(&config)))
    })
    .await;
    match saved {
        Ok(Some(Ok(view))) => Json(view).into_response(),
        Ok(Some(Err(config_api::ChangeError::Invalid { message, fields }))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": message, "fields": fields })))
                .into_response()
        }
        Ok(Some(Err(config_api::ChangeError::File(message)))) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
        Ok(None) => error(StatusCode::SERVICE_UNAVAILABLE, "이렇게 실행할 때는 설정 변경 불가."),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "설정 저장 실패."),
    }
}

const NO_APP: &str = "브라우저로 열었을 때는 불가. Kairos 앱에서 진행 필요.";

/// Asks the app to exit cleanly. Answers before the app starts closing.
async fn app_quit(State(state): State<AppState>) -> Response {
    let Some(app) = state.app.clone() else {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    };
    app.quit();
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn quick_close(State(state): State<AppState>) -> Response {
    let Some(app) = state.app.clone() else {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    };
    app.quick_close();
    StatusCode::NO_CONTENT.into_response()
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct HoldBody {
    hold: bool,
}

async fn quick_hold(State(state): State<AppState>, Json(body): Json<HoldBody>) -> Response {
    let Some(app) = state.app.clone() else {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    };
    app.quick_hold(body.hold);
    StatusCode::NO_CONTENT.into_response()
}

async fn test_notification(State(state): State<AppState>) -> Response {
    let Some(app) = state.app.clone() else {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    };
    match tokio::task::spawn_blocking(move || app.test_notification()).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(message)) => {
            tracing::warn!(%message, "test notification failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "알림 전송 실패. 로그 확인 필요.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "알림 전송 실패."),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct WindowBody {
    action: WindowAction,
}

/// The window's state, for the page's own title bar.
async fn window_state(State(state): State<AppState>) -> Response {
    window_call(&state, None).await
}

/// Minimizes, maximizes, closes or starts moving the window for the page's own title bar.
async fn window_action(State(state): State<AppState>, Json(body): Json<WindowBody>) -> Response {
    window_call(&state, Some(body.action)).await
}

async fn window_call(state: &AppState, action: Option<WindowAction>) -> Response {
    let Some(app) = state.app.clone() else {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    };
    match tokio::task::spawn_blocking(move || app.window(action)).await {
        Ok(Ok(window)) => Json(window).into_response(),
        Ok(Err(message)) => {
            tracing::debug!(%message, "window action not done");
            error(StatusCode::NOT_IMPLEMENTED, "이 창에서는 불가.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "창 변경 실패."),
    }
}

/// The app's own update with what the server knows better: the version and the setting.
fn update_view(state: &AppState) -> UpdateStatus {
    let mut status =
        state.app.as_ref().map_or_else(UpdateStatus::unsupported, |app| app.update_status());
    status.current = kairos_core::VERSION.to_owned();
    status.auto_check =
        state.tasks().config_state().is_none_or(|config| config.running.app.update_check);
    status
}

/// A job at work or the desk answering: what installing an update would cut off.
fn work_in_progress(state: &AppState) -> bool {
    let thread = state.tasks().thread_state();
    thread.desk.busy || thread.jobs.iter().any(|job| job.status == Status::Running)
}

fn update_refused(refusal: UpdateRefusal) -> Response {
    match refusal {
        UpdateRefusal::Unsupported => error(
            StatusCode::NOT_IMPLEMENTED,
            "이 빌드는 앱 안에서 업데이트 불가. 새 버전은 GitHub 릴리스 페이지에서 받기.",
        ),
        UpdateRefusal::NothingToInstall => {
            error(StatusCode::CONFLICT, "설치할 새 버전 없음. 먼저 업데이트 확인 필요.")
        }
    }
}

/// Where the app's update stands. A browser tab gets an unsupported status, not an error.
async fn update_status(State(state): State<AppState>) -> Json<UpdateStatus> {
    Json(update_view(&state))
}

/// Starts a check for a newer version; the page follows `GET /api/app/update`.
async fn update_check(State(state): State<AppState>) -> Response {
    let Some(app) = state.app.clone() else {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    };
    match tokio::task::spawn_blocking(move || app.check_update()).await {
        Ok(Ok(())) => (StatusCode::ACCEPTED, Json(update_view(&state))).into_response(),
        Ok(Err(refusal)) => update_refused(refusal),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "업데이트 확인 실패."),
    }
}

/// Starts downloading the newer version; when it is verified the app closes, the installer
/// runs and Kairos starts again. Never while work is under way, which would be cut off.
async fn update_install(State(state): State<AppState>) -> Response {
    let Some(app) = state.app.clone() else {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    };
    if work_in_progress(&state) {
        return error(
            StatusCode::CONFLICT,
            "지금 하고 있는 일이 있어 설치 불가. 일이 끝난 뒤 다시 시도.",
        );
    }
    match tokio::task::spawn_blocking(move || app.install_update()).await {
        Ok(Ok(())) => (StatusCode::ACCEPTED, Json(update_view(&state))).into_response(),
        Ok(Err(refusal)) => update_refused(refusal),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "업데이트 시작 실패."),
    }
}

/// Opens Windows voice typing for the field the page just focused. Never while a task is
/// using the screen (the panel would take the keyboard from it), and only with the Kairos
/// window in front.
async fn dictation(State(state): State<AppState>) -> Response {
    if state.app.is_none() {
        return error(StatusCode::NOT_IMPLEMENTED, NO_APP);
    }
    let enabled = state.tasks().config_state().is_none_or(|config| config.running.voice.enabled);
    if !enabled {
        return error(StatusCode::CONFLICT, "음성 입력 꺼짐. 설정 파일의 [voice]에서 켜기 필요.");
    }
    if !state.dictation.available() {
        return error(StatusCode::NOT_IMPLEMENTED, "이 PC에서는 Windows 음성 입력 사용 불가.");
    }
    // The task using the screen holds this lock for as long as it controls it.
    let lock = state.tasks().toolbox().desktop_lock.clone();
    let Ok(_screen) = lock.try_lock() else {
        return error(
            StatusCode::CONFLICT,
            "Kairos가 화면 사용 중이라 지금은 음성 입력 불가. 끝난 뒤 다시 시도.",
        );
    };
    let dictation = state.dictation.clone();
    match tokio::task::spawn_blocking(move || dictation.start()).await {
        Ok(Ok(())) => (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response(),
        Ok(Err(DictationError::NotFocused)) => error(
            StatusCode::CONFLICT,
            "Kairos 창이 맨 앞에 있을 때만 음성 입력 가능. 창을 한 번 누른 뒤 다시 시도.",
        ),
        Ok(Err(DictationError::Failed(message))) => {
            tracing::warn!(%message, "cannot open voice typing");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "음성 입력 열기 실패. Windows 설정에서 음성 입력이 켜져 있는지 확인 필요.",
            )
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "음성 입력 열기 실패."),
    }
}

/// What the page shows: the open conversation and whether the page has focus.
/// Sent when either changes and every few seconds, so a closed tab stops counting.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct PresenceBody {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    task: Option<String>,
    focused: bool,
}

async fn put_presence(State(state): State<AppState>, Json(body): Json<PresenceBody>) -> Response {
    let task = body.task.filter(|id| !id.is_empty() && id.len() <= 200);
    state
        .tasks()
        .activity()
        .set_presence(Some(kairos_core::notify::Presence { task, focused: body.focused }));
    state.tasks().presence(body.focused).await;
    StatusCode::NO_CONTENT.into_response()
}

/// Server-sent events: one `notable` event per thing worth telling the user,
/// from every task. A browser page turns the ones with `show` into notifications.
async fn notable_events(State(state): State<AppState>) -> Response {
    let receiver = state.tasks().activity().subscribe();
    let events = BroadcastStream::new(receiver).filter_map(|item| async move {
        // A lagging page misses some notifications; that is better than none after.
        item.ok().map(|event| Event::default().event("notable").json_data(event))
    });
    event_stream(&state, events)
}
