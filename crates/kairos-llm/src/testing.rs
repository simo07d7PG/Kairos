//! Scripted stand-in for the Messages API, for tests.
//!
//! Enabled with the `testing` feature. Each request takes the next scripted
//! reply; the request body and headers are recorded for assertions. Replies kept as data
//! files, which can also be recorded from the real API, are in [`cassette`].

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};

pub mod cassette;

#[derive(Debug, Clone)]
pub enum MockReply {
    /// A 200 response whose body is this server-sent event text.
    Stream(String),
    /// An error response.
    Status { status: u16, body: String },
    /// The reply, sent after a pause.
    Delayed(std::time::Duration, Box<MockReply>),
}

impl MockReply {
    pub fn status(status: u16, kind: &str, message: &str) -> Self {
        let body = json!({"type": "error", "error": {"type": kind, "message": message}});
        Self::Status { status, body: body.to_string() }
    }
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub headers: HashMap<String, String>,
    pub body: Value,
}

impl RecordedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// The request's messages without the clock notes (`system` role) the agent loop adds, so a
    /// test can count and index the conversation itself.
    pub fn conversation(&self) -> Vec<Value> {
        conversation(&self.body)
    }
}

/// Chooses a reply from the request body (and how many requests came before it).
pub type Responder = Box<dyn Fn(&Value, usize) -> MockReply + Send + Sync>;

#[derive(Default)]
struct Shared {
    replies: Mutex<VecDeque<MockReply>>,
    requests: Mutex<Vec<RecordedRequest>>,
    responder: Option<Responder>,
    /// The answer of `GET /v1/models`; none means 404.
    models: Mutex<Option<Value>>,
    model_requests: Mutex<Vec<RecordedRequest>>,
}

pub struct MockServer {
    pub base_url: String,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockServer {
    pub async fn start(replies: Vec<MockReply>) -> Self {
        Self::serve(Shared { replies: Mutex::new(replies.into()), ..Shared::default() }).await
    }

    /// A server that picks each reply from the request, for tests where
    /// concurrent callers make the order of requests unpredictable.
    pub async fn start_with(
        responder: impl Fn(&Value, usize) -> MockReply + Send + Sync + 'static,
    ) -> Self {
        Self::serve(Shared { responder: Some(Box::new(responder)), ..Shared::default() }).await
    }

    async fn serve(shared: Shared) -> Self {
        let shared = Arc::new(shared);
        let app = Router::new()
            .route("/v1/messages", post(handle))
            .route("/v1/models", get(handle_models))
            // The real API takes 32 MB; the default of axum is 2 MB.
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
            .with_state(shared.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mock server");
        let addr = listener.local_addr().expect("mock server address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base_url: format!("http://{addr}"), shared, task }
    }

    /// Makes `GET /v1/models` answer with `body` (a page: `{"data": [...]}`).
    pub fn set_models(&self, body: Value) {
        *self.shared.models.lock().unwrap_or_else(PoisonError::into_inner) = Some(body);
    }

    /// The `GET /v1/models` requests received (the body is `null`).
    pub fn model_requests(&self) -> Vec<RecordedRequest> {
        self.shared.model_requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

async fn handle_models(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let headers = headers
        .iter()
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
        .collect();
    shared
        .model_requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RecordedRequest { headers, body: Value::Null });
    let body = shared.models.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let (status, body) = match body {
        Some(body) => (200, body.to_string()),
        None => (
            404,
            r#"{"type":"error","error":{"type":"not_found_error","message":"no models"}}"#
                .to_owned(),
        ),
    };
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap_or_default()
}

async fn handle(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: String) -> Response {
    let headers = headers
        .iter()
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
        .collect();
    let body = serde_json::from_str(&body).unwrap_or(Value::String(body));
    let before = {
        let mut requests = shared.requests.lock().unwrap_or_else(PoisonError::into_inner);
        requests.push(RecordedRequest { headers, body: body.clone() });
        requests.len() - 1
    };

    let mut reply = match &shared.responder {
        Some(responder) => Some(responder(&body, before)),
        None => shared.replies.lock().unwrap_or_else(PoisonError::into_inner).pop_front(),
    };
    while let Some(MockReply::Delayed(pause, inner)) = reply {
        tokio::time::sleep(pause).await;
        reply = Some(*inner);
    }
    let (status, content_type, body) = match reply {
        Some(MockReply::Stream(text)) => (200, "text/event-stream", text),
        Some(MockReply::Status { status, body }) => (status, "application/json", body),
        // Delays were resolved above, so only a missing reply is left.
        Some(MockReply::Delayed(..)) | None => (
            500,
            "application/json",
            r#"{"error":{"type":"api_error","message":"no scripted reply left"}}"#.to_owned(),
        ),
    };
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap_or_default()
}

/// The messages of a request body without the clock notes (`system` role) the agent loop adds.
pub fn conversation(body: &Value) -> Vec<Value> {
    body["messages"]
        .as_array()
        .map(|messages| messages.iter().filter(|m| m["role"] != "system").cloned().collect())
        .unwrap_or_default()
}

/// A reply in which the model calls the `report` tool with a clean "done" report, the way a run
/// that changed things ends before its closing message.
pub fn report_reply() -> MockReply {
    MockReply::Stream(message_stream(
        vec![json!({
            "type": "tool_use", "id": "toolu_report", "name": "report",
            "input": {
                "status": "done", "did": "Did what was asked.", "evidence": ["Checked the result."],
                "not_verified": [], "pending": [], "files": [],
            },
        })],
        "tool_use",
    ))
}

/// Encodes events as server-sent event text.
pub fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            let name = event.get("type").and_then(Value::as_str).unwrap_or("message");
            format!("event: {name}\ndata: {event}\n\n")
        })
        .collect()
}

/// A full stream that produces `blocks` with the given stop reason, using
/// the same delta types the real API sends.
pub fn message_stream(blocks: Vec<Value>, stop_reason: &str) -> String {
    message_stream_with(
        blocks,
        json!({"stop_reason": stop_reason}),
        json!({"input_tokens": 100, "output_tokens": 50}),
    )
}

/// Like [`message_stream`] with an explicit `message_delta.delta` and usage.
pub fn message_stream_with(blocks: Vec<Value>, delta: Value, usage: Value) -> String {
    let mut events = vec![json!({
        "type": "message_start",
        "message": {"id": "msg_mock", "type": "message", "role": "assistant",
                    "model": "claude-opus-5-5", "content": [], "usage": {"input_tokens": usage["input_tokens"]}},
    })];
    for (index, block) in blocks.into_iter().enumerate() {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
        let mut start = block.clone();
        let mut deltas = Vec::new();
        match kind.as_str() {
            "text" => {
                start["text"] = json!("");
                deltas.push(json!({"type": "text_delta", "text": block["text"]}));
            }
            "thinking" => {
                start["thinking"] = json!("");
                start["signature"] = json!("");
                deltas.push(json!({"type": "thinking_delta", "thinking": block["thinking"]}));
                deltas.push(json!({"type": "signature_delta", "signature": block["signature"]}));
            }
            "tool_use" => {
                start["input"] = json!({});
                let input = block.get("input").map(Value::to_string).unwrap_or_default();
                // Split in the middle, but never inside a multi-byte character.
                let mut middle = input.len() / 2;
                while !input.is_char_boundary(middle) {
                    middle += 1;
                }
                let (first, second) = input.split_at(middle);
                for part in ["", first, second] {
                    deltas.push(json!({"type": "input_json_delta", "partial_json": part}));
                }
            }
            _ => {}
        }
        events.push(json!({"type": "content_block_start", "index": index, "content_block": start}));
        for delta in deltas {
            events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        }
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.push(json!({"type": "message_delta", "delta": delta, "usage": usage}));
    events.push(json!({"type": "message_stop"}));
    sse(&events)
}
