use std::{fmt, time::Duration};

use futures_util::StreamExt;
use serde_json::Value;

use crate::{
    error::LlmError,
    sse::SseDecoder,
    stream::{Accumulator, StreamEvent},
    types::{MessageRequest, Response},
};

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// Value of the `anthropic-version` header.
pub const API_VERSION: &str = "2026-10-21";

const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub base_url: String,
    /// Extra attempts after the first for retryable failures.
    pub max_retries: u32,
    /// Delay before the first retry; doubles with each attempt.
    pub initial_backoff: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            max_retries: 3,
            initial_backoff: Duration::from_secs(2),
        }
    }
}

/// Claude Messages API client.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    api_key: String,
    options: ClientOptions,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").field("options", &self.options).finish_non_exhaustive()
    }
}

impl Client {
    pub fn new(api_key: impl Into<String>, options: ClientOptions) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("kairos/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(30))
            // Pings keep long responses alive; this only catches stalls.
            .read_timeout(Duration::from_secs(600))
            .build()
            .map_err(LlmError::Transport)?;
        Ok(Self { http, api_key: api_key.into(), options })
    }

    /// Sends a streaming request and returns the accumulated response,
    /// retrying transient failures.
    pub async fn stream(
        &self,
        request: &MessageRequest,
        on_event: &mut (dyn FnMut(StreamEvent<'_>) + Send),
    ) -> Result<Response, LlmError> {
        let mut body = serde_json::to_value(request)
            .map_err(|error| LlmError::Protocol(format!("cannot encode request: {error}")))?;
        body["stream"] = Value::Bool(true);

        let mut attempt = 0;
        loop {
            match self.attempt(&body, &request.betas, on_event).await {
                Ok(response) => return Ok(response),
                Err(error) if error.is_retryable() && attempt < self.options.max_retries => {
                    attempt += 1;
                    let backoff = self.options.initial_backoff.saturating_mul(1 << (attempt - 1));
                    let delay = error.retry_after().unwrap_or(backoff).min(MAX_BACKOFF);
                    tracing::warn!(%error, attempt, ?delay, "retrying Claude API request");
                    on_event(StreamEvent::Retrying { attempt });
                    tokio::time::sleep(delay).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// GET `path` (with its query) on the API and returns the JSON body. One
    /// attempt, no streaming; used for the Models API.
    pub async fn get_json(&self, path: &str) -> Result<Value, LlmError> {
        let url = format!("{}{path}", self.options.base_url.trim_end_matches('/'));
        let response = self
            .http
            .get(url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(LlmError::Transport)?;
        if !response.status().is_success() {
            return Err(api_error(response).await);
        }
        response.json().await.map_err(LlmError::Transport)
    }

    async fn attempt(
        &self,
        body: &Value,
        betas: &[String],
        on_event: &mut (dyn FnMut(StreamEvent<'_>) + Send),
    ) -> Result<Response, LlmError> {
        let url = format!("{}/v1/messages", self.options.base_url.trim_end_matches('/'));
        let mut request = self
            .http
            .post(url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .json(body);
        if !betas.is_empty() {
            request = request.header("anthropic-beta", betas.join(","));
        }

        let response = request.send().await.map_err(LlmError::Transport)?;
        if !response.status().is_success() {
            return Err(api_error(response).await);
        }

        let mut bytes = response.bytes_stream();
        let mut decoder = SseDecoder::default();
        let mut accumulator = Accumulator::default();
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(LlmError::Transport)?;
            for event in decoder.push(&chunk) {
                if !event.data.trim().is_empty() {
                    accumulator.apply(&event.data, on_event)?;
                }
            }
        }
        if let Some(event) = decoder.finish().filter(|event| !event.data.trim().is_empty()) {
            accumulator.apply(&event.data, on_event)?;
        }
        accumulator.finish()
    }
}

async fn api_error(response: reqwest::Response) -> LlmError {
    let status = response.status().as_u16();
    let header = |name: &str| {
        response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned)
    };
    let request_id = header("request-id");
    let retry_after = header("retry-after")
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64);

    let text = response.text().await.unwrap_or_default();
    let (kind, message) = match serde_json::from_str::<Value>(&text) {
        Ok(json) => {
            let error = json.get("error").cloned().unwrap_or(Value::Null);
            let field = |name: &str| error.get(name).and_then(Value::as_str).map(str::to_owned);
            (
                field("type").unwrap_or_else(|| "unknown_error".to_owned()),
                field("message").unwrap_or_else(|| text.clone()),
            )
        }
        Err(_) => ("unknown_error".to_owned(), text.chars().take(500).collect()),
    };
    LlmError::Api { status, kind, message, request_id, retry_after }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        testing::{MockReply, MockServer, message_stream},
        types::Message,
    };

    fn client(server: &MockServer) -> Client {
        let options = ClientOptions {
            base_url: server.base_url.clone(),
            max_retries: 2,
            initial_backoff: Duration::from_millis(1),
        };
        Client::new("test-key", options).expect("client")
    }

    fn request() -> MessageRequest {
        let mut request =
            MessageRequest::new("claude-opus-5-5", 1000, vec![Message::user_text("hi")]);
        request.betas = vec!["beta-a".into(), "beta-b".into()];
        request
    }

    #[tokio::test]
    async fn streams_and_sends_required_headers() {
        let server = MockServer::start(vec![MockReply::Stream(message_stream(
            vec![json!({"type": "text", "text": "Hello there"})],
            "end_turn",
        ))])
        .await;

        let mut text = String::new();
        let response = client(&server)
            .stream(&request(), &mut |event| {
                if let StreamEvent::TextDelta(delta) = event {
                    text.push_str(delta);
                }
            })
            .await
            .expect("response");

        assert_eq!(response.answer_text(), "Hello there");
        assert_eq!(text, "Hello there");

        let recorded = server.requests();
        assert_eq!(recorded.len(), 1);
        let request = &recorded[0];
        assert_eq!(request.header("x-api-key"), Some("test-key"));
        assert_eq!(request.header("anthropic-version"), Some(API_VERSION));
        assert_eq!(request.header("anthropic-beta"), Some("beta-a,beta-b"));
        assert_eq!(request.body["stream"], true);
        assert_eq!(request.body["model"], "claude-opus-5-5");
        assert!(request.body.get("temperature").is_none());
    }

    #[tokio::test]
    async fn retries_overload_then_succeeds() {
        let server = MockServer::start(vec![
            MockReply::status(529, "overloaded_error", "Overloaded"),
            MockReply::Stream(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"x\"}}\n\n\
                 event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n"
                    .to_owned(),
            ),
            MockReply::Stream(message_stream(vec![json!({"type": "text", "text": "ok"})], "end_turn")),
        ])
        .await;

        let mut retries = Vec::new();
        let response = client(&server)
            .stream(&request(), &mut |event| {
                if let StreamEvent::Retrying { attempt } = event {
                    retries.push(attempt);
                }
            })
            .await
            .expect("succeeds on third attempt");
        assert_eq!(response.answer_text(), "ok");
        assert_eq!(retries, [1, 2]);
        assert_eq!(server.requests().len(), 3);
    }

    #[tokio::test]
    async fn gives_up_after_max_retries() {
        let server = MockServer::start(vec![
            MockReply::status(500, "api_error", "boom"),
            MockReply::status(500, "api_error", "boom"),
            MockReply::status(500, "api_error", "boom"),
        ])
        .await;
        let error = client(&server).stream(&request(), &mut |_| {}).await.expect_err("fails");
        assert!(matches!(error, LlmError::Api { status: 500, .. }), "{error}");
        assert_eq!(server.requests().len(), 3);
    }

    #[tokio::test]
    async fn does_not_retry_client_errors() {
        let server = MockServer::start(vec![MockReply::status(
            400,
            "invalid_request_error",
            "messages: roles must alternate",
        )])
        .await;
        let error = client(&server).stream(&request(), &mut |_| {}).await.expect_err("fails");
        match error {
            LlmError::Api { status, kind, message, .. } => {
                assert_eq!(status, 400);
                assert_eq!(kind, "invalid_request_error");
                assert!(message.contains("alternate"));
            }
            other => panic!("unexpected error {other}"),
        }
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn debug_output_hides_the_key() {
        let client = Client::new("sk-secret", ClientOptions::default()).expect("client");
        assert!(!format!("{client:?}").contains("sk-secret"));
    }
}
