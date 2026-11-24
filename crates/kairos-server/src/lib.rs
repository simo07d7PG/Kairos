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
mod app;
mod attachments;
mod changes;
mod config_api;
mod connections_api;
mod keys;
mod manage;
mod native;
mod preview;
mod proactive;
mod proactive_api;
mod projects;
mod remote;
mod rules_api;
mod search;
mod security_api;
mod skill_exchange;
mod start;
mod tasks;
#[cfg(test)]
mod typegen;
mod update;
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
};

pub use activity::{Activity, Counts, Notable};
pub use app::{AppBridge, AppInfo};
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
use futures_util::{Stream, StreamExt, stream};
use kairos_core::secrets::KeySource;
use kairos_tools::mcp::ConnState;
pub use keys::{KeyStore, SystemKeyStore};
pub use native::{
    Dictation, DictationError, FolderPicker, Opener, SystemBrowser, SystemDictation,
    SystemFolderPicker, SystemOpener,
};
pub use proactive::spawn_loops;
pub use projects::{Project, ProjectBody};
pub use remote::{
    AuditEntry, DeviceView, PairingView, Remote, RemoteView, RouteAccess, SessionView, route_table,
};
pub use rules_api::Remember;
pub use search::{Field as SearchField, Hit as SearchHit};
use serde::{Deserialize, Serialize};
use serde_json::json;
pub use start::{APP_TOKEN_ENV, Access, Listen, Server, start, start_with};
pub use tasks::{
    ClientFactory, ConfigState, NewTask, QueuedMessage, Status, TaskError, TaskEvent, TaskManager,
    TaskOptions, TaskOrigin, TaskPatch, TaskSnapshot, TaskSummary,
};
use tokio::net::TcpListener;
use tokio_stream::wrappers::BroadcastStream;
pub use update::{HttpsFetcher, ManifestFetcher, UpdateOffer, UpdateService, UpdateStatus};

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
    /// Skill files uploaded for import, waiting for the user's decision.
    imports: Arc<skill_exchange::ImportStaging>,
    /// The optional check for a newer version (off until `app.update_url` is set).
    update: Arc<UpdateService>,
    /// Access from paired phones: the listener, the devices and their audit log.
    remote: Arc<Remote>,
}

impl AppState {
    pub fn new(tasks: TaskManager, token: String) -> Self {
        let tasks = Arc::new(tasks);
        tasks.bind();
        let update = Arc::new(UpdateService::standard(tasks.data_dir()));
        let remote = Arc::new(Remote::new(&tasks.dirs().root));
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
            imports: Arc::default(),
            update,
            remote,
        }
    }

    /// Remote access: the listener for paired devices, the devices and their audit log.
    pub fn remote(&self) -> &Remote {
        &self.remote
    }

    /// Starts, restarts or stops the listener for paired devices to match `config`. A problem
    /// (a busy port, a bad certificate) is kept in the remote status, not returned.
    pub async fn apply_remote(&self, config: &kairos_core::config::RemoteConfig) {
        remote::apply(self, config).await;
    }

    pub fn update(&self) -> Arc<UpdateService> {
        self.update.clone()
    }

    /// Replaces the version check (tests use a fake that makes no request).
    #[must_use]
    pub fn with_update_service(mut self, update: UpdateService) -> Self {
        self.update = Arc::new(update);
        self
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

    pub(crate) fn imports(&self) -> Arc<skill_exchange::ImportStaging> {
        self.imports.clone()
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

    pub(crate) fn tasks_arc(&self) -> Arc<TaskManager> {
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
        .route("/skill-exchange/export", get(manage::skills_export))
        .route("/skill-exchange/preview", post(manage::skills_import_preview))
        .route("/skill-exchange/import", post(manage::skills_import))
        .route("/memory", get(manage::memory_list))
        .route(
            "/memory/file",
            get(manage::memory_read).put(manage::memory_write).delete(manage::memory_delete),
        )
        .route("/memory/rename", post(manage::memory_rename))
        .route("/memory/history", get(manage::memory_history))
        .route("/memory/version", get(manage::memory_version))
        .route("/memory/restore", post(manage::memory_restore))
        .route("/usage", get(manage::usage))
        .route("/rules", get(manage::rules_list))
        .route("/rules/{id}", axum::routing::delete(manage::rules_delete))
        .route("/config", get(get_config).put(put_config))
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
        .route("/update", get(update_status))
        .route("/update/check", post(update_check))
        .route("/update/open", post(update_open))
        .route("/app/quit", post(app_quit))
        .route("/app/quick/close", post(quick_close))
        .route("/app/quick/hold", post(quick_hold))
        .route("/app/test-notification", post(test_notification))
        .route("/app/dictation", post(dictation))
        .route(
            "/schedules",
            get(proactive_api::list_schedules).post(proactive_api::create_schedule),
        )
        .route(
            "/schedules/{id}",
            axum::routing::patch(proactive_api::update_schedule)
                .delete(proactive_api::delete_schedule),
        )
        .route("/schedules/{id}/run", post(proactive_api::run_schedule))
        .route("/backlog", get(proactive_api::list_backlog).post(proactive_api::create_backlog))
        .route(
            "/backlog/{id}",
            axum::routing::patch(proactive_api::update_backlog)
                .delete(proactive_api::delete_backlog),
        )
        .route("/backlog/{id}/start", post(proactive_api::start_backlog))
        .route("/backlog/{id}/move", post(proactive_api::move_backlog))
        .route("/backlog/{id}/answer", post(proactive_api::answer_backlog))
        .route("/watchers", get(proactive_api::list_watchers).post(proactive_api::create_watcher))
        .route(
            "/watchers/{id}",
            axum::routing::patch(proactive_api::update_watcher)
                .delete(proactive_api::delete_watcher),
        )
        .route("/watchers/{id}/run", post(proactive_api::run_watcher))
        .route("/watchers/{id}/runs", get(proactive_api::watcher_runs))
        .route("/proactive", get(proactive_api::get_status))
        .route("/proactive/tick", post(proactive_api::tick_now))
        .route("/proactive/briefing", post(proactive_api::briefing_offer))
        .route("/proactive/history/{kind}", get(proactive_api::history))
        .route("/presence", put(put_presence))
        .route("/notable", get(notable_events))
        .route("/key", put(save_key).delete(delete_key))
        .route("/tasks", get(list_tasks).post(create_task))
        .route("/tasks/{id}", get(get_task).patch(patch_task).delete(delete_task))
        .route("/tasks/{id}/events", get(task_events))
        .route("/tasks/{id}/stop", post(stop_task))
        .route("/tasks/{id}/resume", post(resume_task))
        .route("/tasks/{id}/messages", post(send_message))
        .route("/tasks/{id}/messages/{message}", axum::routing::delete(cancel_message))
        .route("/tasks/{id}/regenerate", post(regenerate_task))
        .route("/tasks/{id}/edit", post(edit_task))
        .route("/search", get(search_tasks))
        .route("/projects", get(list_projects).post(create_project))
        .route("/projects/{id}", axum::routing::patch(update_project).delete(delete_project))
        .route("/tasks/{id}/open", post(open_in_desktop))
        .route("/tasks/{id}/attachments/{name}", get(attachment))
        .route("/tasks/{id}/screens/{name}", get(screen))
        .route("/tasks/{id}/file", get(task_file))
        .route("/uploads", post(upload))
        .route("/dialogs/folder", post(pick_folder))
        .route("/tasks/{id}/approvals/{request}", post(approve))
        .route("/tasks/{id}/answers/{request}", post(answer))
        .route("/remote", get(remote::view_get))
        .route("/remote/settings", put(remote::settings_put))
        .route("/remote/pairing", post(remote::start_pairing).delete(remote::clear_pairing))
        .route("/remote/devices", axum::routing::delete(remote::devices_delete_all))
        .route(
            "/remote/devices/{id}",
            axum::routing::patch(remote::device_patch).delete(remote::device_delete),
        )
        .route("/remote/certificate/rotate", post(remote::rotate))
        .route("/remote/sign-out", post(remote::sign_out))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_guard))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token))
        .route_layer(middleware::from_fn_with_state(state.clone(), remote::require_capability))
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
    let result = axum::serve(listener, router(state)).with_graceful_shutdown(shutdown).await;
    tasks.stop_all();
    result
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
    // A paired device was authenticated by the remote listener's gate (which inserts this
    // marker; a request cannot carry one), and may not use the PC's token at all.
    if request.extensions().get::<remote::RemoteCaller>().is_some() {
        return next.run(request).await;
    }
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
            "접근 토큰이 없거나 맞지 않습니다. `kairos serve`가 출력한 링크로 여세요.",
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
    ];
    if harmless_exact.contains(&path) {
        return false;
    }
    // Stopping a task and opening its folder grant nothing.
    let tail = path.strip_prefix("/tasks/").and_then(|rest| rest.split_once('/'));
    !matches!(tail, Some((_, "stop" | "open")))
}

async fn require_guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if request.extensions().get::<remote::RemoteCaller>().is_some() {
        return next.run(request).await;
    }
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
            "이 요청은 `kairos serve`가 출력한 링크로 연 화면에서만 보낼 수 있습니다. 터미널에 나온 링크(주소 끝의 guard 포함)로 다시 여세요.",
        )
    }
}

pub(crate) fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(crate) fn task_error(failure: TaskError) -> Response {
    match failure {
        TaskError::NotFound => error(StatusCode::NOT_FOUND, "해당 업무가 없습니다."),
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
    /// A newer version named by the update manifest, when `app.update_url` is set.
    #[cfg_attr(test, ts(optional = nullable))]
    update_available: Option<String>,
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
    max_running_tasks: usize,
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
    /// Voice input: the settings and which route this server offers.
    voice: VoiceInfo,
    /// Suggestions, questions and notes waiting for the user (the 할 일 badge).
    backlog_suggested: usize,
    /// `off`, `suggest` or `act`.
    #[cfg_attr(test, ts(type = "\"off\" | \"suggest\" | \"act\""))]
    proactive_mode: &'static str,
    /// What protects Kairos itself: isolation, token handling, command review, tamper checks.
    security: security_api::SecurityInfo,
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

async fn info(
    State(state): State<AppState>,
    caller: Option<axum::Extension<remote::RemoteCaller>>,
) -> Json<Info> {
    let mut info = full_info(&state);
    if caller.is_some() {
        // A paired device does not need the PC's folders, and nothing it cannot use.
        info.data_dir = String::new();
        info.default_workdir = String::new();
        info.folder_dialog = false;
        info.can_save_key = false;
        // The app's tray, shortcuts and Windows voice typing are the PC's.
        info.app = AppInfo::browser();
        info.voice.windows = false;
    }
    Json(info)
}

fn full_info(state: &AppState) -> Info {
    let tasks = state.tasks();
    let settings = tasks.settings();
    let toolbox = tasks.toolbox();
    Info {
        version: kairos_core::VERSION,
        commit: kairos_core::GIT_COMMIT,
        build_date: kairos_core::BUILD_DATE,
        update_available: state.update.offer().map(|offer| offer.version),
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
        max_running_tasks: tasks.max_running(),
        desktop: toolbox.desktop.is_some(),
        web: toolbox.web,
        memory: toolbox.memory.is_some(),
        skills: toolbox.skills.is_some(),
        desktop_supported: tasks.desktop_supported(),
        models: kairos_llm::pricing::KNOWN_MODELS.iter().map(|m| (*m).to_owned()).collect(),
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
        voice: voice_info(state),
        backlog_suggested: tasks.backlog().suggested_count(),
        proactive_mode: tasks.proactive_config().mode.as_str(),
        security: security_api::info(state),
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

const KEY_UNSUPPORTED: &str = "이 PC에서는 앱에서 키를 저장할 수 없습니다. ANTHROPIC_API_KEY 환경 변수를 설정한 뒤 다시 시작하세요.";

// The key is never logged or echoed, here or in errors.
async fn save_key(State(state): State<AppState>, Json(body): Json<KeyBody>) -> Response {
    if !state.keys.supported() {
        return error(StatusCode::NOT_IMPLEMENTED, KEY_UNSUPPORTED);
    }
    let key = match kairos_core::secrets::validate_key(&body.key) {
        Ok(key) => key,
        Err(_) if body.key.trim().is_empty() => {
            return error(StatusCode::BAD_REQUEST, "키를 입력하세요.");
        }
        Err(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "키에 공백이 들어 있습니다. 키만 그대로 붙여 넣으세요.",
            );
        }
    };
    match state.keys.save(key) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => {
            tracing::warn!(error = %failure, "cannot save the API key");
            error(StatusCode::INTERNAL_SERVER_ERROR, "키를 저장하지 못했습니다. 로그를 확인하세요.")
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
            error(StatusCode::INTERNAL_SERVER_ERROR, "키를 삭제하지 못했습니다. 로그를 확인하세요.")
        }
    }
}

async fn list_tasks(State(state): State<AppState>) -> Json<Vec<TaskSummary>> {
    Json(state.tasks().list())
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "CreateTaskBody"))]
#[derive(Deserialize)]
struct CreateTask {
    prompt: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    workdir: Option<String>,
    #[serde(default)]
    ask_every_command: bool,
    /// Ids returned by `POST /api/uploads`.
    #[serde(default)]
    uploads: Vec<String>,
    /// The project the conversation belongs to; its folder is used when `workdir` is empty.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    project_id: Option<String>,
    /// Model, effort and tools for this conversation only.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    options: Option<TaskOptions>,
}

async fn create_task(
    State(state): State<AppState>,
    caller: Option<axum::Extension<remote::RemoteCaller>>,
    Json(body): Json<CreateTask>,
) -> Response {
    // A paired device picks a project, not an arbitrary folder, and cannot widen the tools.
    let has_folder = body.workdir.as_deref().is_some_and(|dir| !dir.trim().is_empty());
    if caller.is_some() && (has_folder || body.options.is_some()) {
        return remote::pc_only_response();
    }
    let request = NewTask {
        prompt: body.prompt,
        workdir: body.workdir.map(|dir| dir.trim().into()),
        ask_every_command: body.ask_every_command,
        uploads: body.uploads,
        project_id: body.project_id,
        options: body.options.unwrap_or_default(),
        ..NewTask::user("")
    };
    match state.tasks().start(request) {
        Ok(summary) => (StatusCode::CREATED, Json(summary)).into_response(),
        Err(error) => task_error(error),
    }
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
    let events: std::pin::Pin<Box<dyn Stream<Item = Result<Event, axum::Error>> + Send>> =
        Box::pin(first.chain(rest));
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}

async fn stop_task(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().stop(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

async fn delete_task(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().delete(&id) {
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

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct MessageBody {
    text: String,
    /// Ids returned by `POST /api/uploads`.
    #[serde(default)]
    uploads: Vec<String>,
}

async fn send_message(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<MessageBody>,
) -> Response {
    match state.tasks().send_message(&id, &body.text, &body.uploads) {
        Ok(summary) => Json(summary).into_response(),
        Err(error) => task_error(error),
    }
}

async fn cancel_message(
    State(state): State<AppState>,
    UrlPath((id, message)): UrlPath<(String, u64)>,
) -> Response {
    match state.tasks().cancel_queued(&id, message) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

async fn regenerate_task(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().regenerate(&id) {
        Ok(summary) => Json(summary).into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct EditBody {
    /// The new text of the user's last message.
    text: String,
}

async fn edit_task(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<EditBody>,
) -> Response {
    match state.tasks().edit_last(&id, &body.text) {
        Ok(summary) => Json(summary).into_response(),
        Err(error) => task_error(error),
    }
}

async fn patch_task(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<TaskPatch>,
) -> Response {
    match state.tasks().update(&id, body) {
        Ok(summary) => Json(summary).into_response(),
        Err(error) => task_error(error),
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

async fn search_tasks(State(state): State<AppState>, Query(query): Query<SearchQuery>) -> Response {
    // Scanning many conversations must not hold up the server's other requests.
    let found = tokio::task::spawn_blocking(move || state.tasks().search(&query.q)).await;
    match found {
        Ok(hits) => Json(hits).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "검색하지 못했습니다."),
    }
}

async fn list_projects(State(state): State<AppState>) -> Json<Vec<Project>> {
    Json(state.tasks().projects())
}

async fn create_project(State(state): State<AppState>, Json(body): Json<ProjectBody>) -> Response {
    match state.tasks().create_project(body) {
        Ok(project) => (StatusCode::CREATED, Json(project)).into_response(),
        Err(error) => task_error(error),
    }
}

async fn update_project(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<ProjectBody>,
) -> Response {
    match state.tasks().update_project(&id, body) {
        Ok(project) => Json(project).into_response(),
        Err(error) => task_error(error),
    }
}

async fn delete_project(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match state.tasks().delete_project(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct ApprovalBody {
    approved: bool,
    /// With an approval: remember it for this conversation or as a rule.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    remember: Option<Remember>,
}

async fn approve(
    State(state): State<AppState>,
    UrlPath((id, request)): UrlPath<(String, u64)>,
    caller: Option<axum::Extension<remote::RemoteCaller>>,
    Json(body): Json<ApprovalBody>,
) -> Response {
    let caller = caller.map(|caller| caller.0);
    // Rules and allowances that outlive one decision are made at the PC.
    if caller.is_some() && body.remember.is_some() {
        return error(
            StatusCode::FORBIDDEN,
            "휴대폰에서는 이번 한 번만 허용하거나 거부할 수 있습니다. 규칙은 PC에서 만드세요.",
        );
    }
    let via = caller.as_ref().map(|caller| caller.name.as_str());
    match state.tasks().approve_via(&id, request, body.approved, body.remember, via) {
        Ok(()) => {
            if let Some(caller) = &caller {
                let action = if body.approved { "approve" } else { "deny" };
                state.remote().record(caller, action, &format!("tasks/{id}/approvals/{request}"));
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => task_error(error),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Deserialize)]
struct AnswerBody {
    answer: String,
}

async fn answer(
    State(state): State<AppState>,
    UrlPath((id, request)): UrlPath<(String, u64)>,
    caller: Option<axum::Extension<remote::RemoteCaller>>,
    Json(body): Json<AnswerBody>,
) -> Response {
    let via = caller.as_ref().map(|caller| caller.0.name.as_str());
    match state.tasks().answer_via(&id, request, body.answer, via) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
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
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "파일을 저장하지 못했습니다."),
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
        return error(StatusCode::NOT_FOUND, "파일을 읽을 수 없습니다.");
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
        return error(StatusCode::NOT_FOUND, "파일을 읽을 수 없습니다.");
    };
    if attachments::image_type(&bytes[..bytes.len().min(32)]) != Some("image/png") {
        return error(StatusCode::NOT_FOUND, "파일을 읽을 수 없습니다.");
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
        return error(StatusCode::BAD_REQUEST, "파일 경로가 필요합니다.");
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
        return error(StatusCode::BAD_REQUEST, "폴더는 미리 볼 수 없습니다.");
    }
    let read = tokio::task::spawn_blocking(move || preview::read(&path)).await;
    let (content_type, bytes) = match read {
        Ok(Ok(preview::Preview::File { content_type, bytes })) => (content_type, bytes),
        Ok(Ok(preview::Preview::TooLarge { size })) => {
            let message = format!(
                "파일이 커서 미리 볼 수 없습니다 ({}MB 초과).",
                preview::MAX_PREVIEW_BYTES / (1024 * 1024)
            );
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": message, "size": size })),
            )
                .into_response();
        }
        Ok(Err(_)) | Err(_) => {
            return error(StatusCode::NOT_FOUND, "파일을 읽을 수 없습니다.");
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
        return error(
            StatusCode::FORBIDDEN,
            "실행 파일은 바로 열지 않습니다. '폴더에서 보기'를 사용하세요.",
        );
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
            error(StatusCode::INTERNAL_SERVER_ERROR, "파일을 열지 못했습니다. 로그를 확인하세요.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "파일을 열지 못했습니다."),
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
            "이 PC에서는 폴더 선택 창을 쓸 수 없습니다. 폴더 경로를 직접 입력하세요.",
        );
    }
    if state.dialog_open.swap(true, Ordering::AcqRel) {
        return error(StatusCode::CONFLICT, "폴더 선택 창이 이미 열려 있습니다.");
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
            path: path.map(|path| tasks::strip_verbatim(path).display().to_string()),
        })
        .into_response(),
        Ok(Err(failure)) => {
            tracing::warn!(error = %failure, "folder dialog failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "폴더 선택 창을 열지 못했습니다.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "폴더 선택 창을 열지 못했습니다."),
    }
}

async fn get_config(State(state): State<AppState>) -> Response {
    match state.tasks().config_state() {
        Some(config) => Json(config_api::view(&config)).into_response(),
        None => {
            error(StatusCode::SERVICE_UNAVAILABLE, "이 실행 방식에서는 설정을 바꿀 수 없습니다.")
        }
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
        if let Some(Ok(config)) = &saved {
            state.update.set_url(&config.running.app.update_url);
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
        Ok(None) => {
            error(StatusCode::SERVICE_UNAVAILABLE, "이 실행 방식에서는 설정을 바꿀 수 없습니다.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "설정을 저장하지 못했습니다."),
    }
}

async fn update_status(State(state): State<AppState>) -> Json<UpdateStatus> {
    Json(state.update.status())
}

/// "업데이트 확인": asks the manifest address now. Nothing is requested while none is set.
async fn update_check(State(state): State<AppState>) -> Json<UpdateStatus> {
    Json(state.update.check(chrono::Utc::now()).await)
}

/// Opens the download page of the version the last check found in the system browser. The
/// address comes from the stored, validated manifest, never from the request.
async fn update_open(State(state): State<AppState>) -> Response {
    let Some(offer) = state.update.offer() else {
        return error(StatusCode::NOT_FOUND, "열 수 있는 새 버전 정보가 없습니다.");
    };
    let browser = state.browser.clone();
    let opened = tokio::task::spawn_blocking(move || browser.open(&offer.download_url)).await;
    match opened {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "브라우저를 열지 못했습니다."),
    }
}

const NO_APP: &str = "이 실행 방식(브라우저)에서는 지원하지 않습니다. Kairos 앱에서 사용하세요.";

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
            error(StatusCode::INTERNAL_SERVER_ERROR, "알림을 보내지 못했습니다. 로그를 확인하세요.")
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "알림을 보내지 못했습니다."),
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
        return error(StatusCode::CONFLICT, "음성 입력이 꺼져 있습니다. 설정의 음성에서 켜세요.");
    }
    if !state.dictation.available() {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "이 PC에서는 Windows 음성 입력을 쓸 수 없습니다.",
        );
    }
    // The task using the screen holds this lock for as long as it controls it.
    let lock = state.tasks().toolbox().desktop_lock.clone();
    let Ok(_screen) = lock.try_lock() else {
        return error(
            StatusCode::CONFLICT,
            "Claude가 화면을 조작하는 중이라 지금은 음성 입력을 열 수 없습니다. 끝난 뒤에 다시 시도하세요.",
        );
    };
    let dictation = state.dictation.clone();
    match tokio::task::spawn_blocking(move || dictation.start()).await {
        Ok(Ok(())) => (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response(),
        Ok(Err(DictationError::NotFocused)) => error(
            StatusCode::CONFLICT,
            "Kairos 창이 맨 앞에 있을 때만 음성 입력을 열 수 있습니다. 창을 한 번 누른 뒤 다시 시도하세요.",
        ),
        Ok(Err(DictationError::Failed(message))) => {
            tracing::warn!(%message, "cannot open voice typing");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "음성 입력을 열지 못했습니다. Windows 설정에서 음성 입력이 켜져 있는지 확인하세요.",
            )
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "음성 입력을 열지 못했습니다."),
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
    let events: std::pin::Pin<Box<dyn Stream<Item = Result<Event, axum::Error>> + Send>> =
        Box::pin(events);
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}
