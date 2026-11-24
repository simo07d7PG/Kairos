//! Scripted stand-in for the Messages API, for tests.
//!
//! Enabled with the `testing` feature. Each request takes the next scripted
//! reply; the request body and headers are recorded for assertions.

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
    routing::post,
};
use serde_json::{Value, json};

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
}

/// Chooses a reply from the request body (and how many requests came before it).
pub type Responder = Box<dyn Fn(&Value, usize) -> MockReply + Send + Sync>;

#[derive(Default)]
struct Shared {
    replies: Mutex<VecDeque<MockReply>>,
    requests: Mutex<Vec<RecordedRequest>>,
    responder: Option<Responder>,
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
        let app = Router::new().route("/v1/messages", post(handle)).with_state(shared.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mock server");
        let addr = listener.local_addr().expect("mock server address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base_url: format!("http://{addr}"), shared, task }
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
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
                let (first, second) = input.split_at(input.len() / 2);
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
