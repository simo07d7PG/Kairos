//! HTTP API server and web UI.
//!
//! Everything under `/api` requires the access token printed by
//! `kairos serve`, because the server can run commands on this computer:
//! without the token, any web page open in the browser could send it
//! requests. Request bodies must be JSON, which browsers will not send
//! cross-site without permission.

mod tasks;
mod web;

use std::{fs, future::Future, io, net::SocketAddr, path::Path, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path as UrlPath, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
pub use tasks::{
    ClientFactory, NewTask, Status, TaskError, TaskEvent, TaskManager, TaskSnapshot, TaskSummary,
};
use tokio::net::TcpListener;
use tokio_stream::wrappers::BroadcastStream;

/// Shared state for request handlers.
#[derive(Clone)]
pub struct AppState {
    tasks: Arc<TaskManager>,
    token: Arc<str>,
}

impl AppState {
    pub fn new(tasks: TaskManager, token: String) -> Self {
        Self { tasks: Arc::new(tasks), token: token.into() }
    }

    pub fn tasks(&self) -> &TaskManager {
        &self.tasks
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
        .route("/tasks", get(list_tasks).post(create_task))
        .route("/tasks/{id}", get(get_task).delete(delete_task))
        .route("/tasks/{id}/events", get(task_events))
        .route("/tasks/{id}/stop", post(stop_task))
        .route("/tasks/{id}/resume", post(resume_task))
        .route("/tasks/{id}/approvals/{request}", post(approve))
        .route("/tasks/{id}/answers/{request}", post(answer))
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
    let addr = listener.local_addr()?;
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
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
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
            "접근 토큰이 없거나 맞지 않습니다. `kairos serve`가 출력한 링크로 여세요.",
        )
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn task_error(failure: TaskError) -> Response {
    match failure {
        TaskError::NotFound => error(StatusCode::NOT_FOUND, "해당 업무가 없습니다."),
        TaskError::BadRequest(message) => error(StatusCode::BAD_REQUEST, &message),
        TaskError::Conflict(message) => error(StatusCode::CONFLICT, &message),
        TaskError::Unavailable(message) => error(StatusCode::SERVICE_UNAVAILABLE, &message),
    }
}

#[derive(Serialize)]
struct Info {
    version: &'static str,
    model: String,
    effort: &'static str,
    default_workdir: String,
    api_key: bool,
    per_task_usd: f64,
    daily_usd: f64,
    max_running_tasks: usize,
    desktop: bool,
    web: bool,
    mcp: Vec<McpInfo>,
}

#[derive(Serialize)]
struct McpInfo {
    name: String,
    tools: Option<usize>,
    error: Option<String>,
}

async fn info(State(state): State<AppState>) -> Json<Info> {
    let tasks = state.tasks();
    let settings = tasks.settings();
    Json(Info {
        version: kairos_core::VERSION,
        model: settings.model.clone(),
        effort: settings.effort.as_str(),
        default_workdir: tasks.default_workdir().display().to_string(),
        api_key: tasks.client_available(),
        per_task_usd: settings.per_task_usd,
        daily_usd: settings.daily_usd,
        max_running_tasks: tasks.max_running(),
        desktop: tasks.toolbox().desktop.is_some(),
        web: tasks.toolbox().web,
        mcp: tasks
            .toolbox()
            .mcp
            .as_ref()
            .map(|hub| {
                hub.status()
                    .into_iter()
                    .map(|s| McpInfo {
                        name: s.name,
                        tools: s.result.as_ref().ok().copied(),
                        error: s.result.err(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

async fn list_tasks(State(state): State<AppState>) -> Json<Vec<TaskSummary>> {
    Json(state.tasks().list())
}

#[derive(Deserialize)]
struct CreateTask {
    prompt: String,
    #[serde(default)]
    workdir: Option<String>,
    #[serde(default)]
    ask_every_command: bool,
}

async fn create_task(State(state): State<AppState>, Json(body): Json<CreateTask>) -> Response {
    let request = NewTask {
        prompt: body.prompt,
        workdir: body.workdir.map(|dir| dir.trim().into()),
        ask_every_command: body.ask_every_command,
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

#[derive(Deserialize)]
struct ApprovalBody {
    approved: bool,
}

async fn approve(
    State(state): State<AppState>,
    UrlPath((id, request)): UrlPath<(String, u64)>,
    Json(body): Json<ApprovalBody>,
) -> Response {
    match state.tasks().approve(&id, request, body.approved) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}

#[derive(Deserialize)]
struct AnswerBody {
    answer: String,
}

async fn answer(
    State(state): State<AppState>,
    UrlPath((id, request)): UrlPath<(String, u64)>,
    Json(body): Json<AnswerBody>,
) -> Response {
    match state.tasks().answer(&id, request, body.answer) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => task_error(error),
    }
}
