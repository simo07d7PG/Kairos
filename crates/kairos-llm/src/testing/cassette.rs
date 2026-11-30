//! Recorded Messages API exchanges ("cassettes") for end-to-end tests.
//!
//! A cassette is a JSON file holding the responses of one scenario in the order they were
//! asked for, each with a few loose checks on its request (never a byte match: prompts change).
//! [`MODE_ENV`] picks what a test does with it:
//!
//! - `replay` (the default): the file is served by a [`MockServer`]. No network.
//! - `live`: the requests go to the real API with the key in [`KEY_ENV`]; nothing is written.
//! - `record`: like `live`, and the exchanges are written as a new cassette.
//!
//! Without a key, `live` and `record` print that they skipped, and the test passes. In both,
//! Kairos talks to a local proxy with [`PLACEHOLDER_KEY`]; only the proxy holds the real key.
//! Request headers are never kept, request bodies only in memory, and a recording that still
//! contains the key after scrubbing is not written.
//!
//! Callers that make requests concurrently (the desk and a job) pass a lane function: each
//! request belongs to one lane, and the exchanges of a lane replay in file order.

use std::{
    collections::{HashMap, VecDeque},
    fmt, fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::post,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{MockReply, MockServer, RecordedRequest, sse};
use crate::{ClientOptions, DEFAULT_BASE_URL, pricing, sse::SseDecoder, stream::merge};

/// `replay` (or unset), `live` or `record`.
pub const MODE_ENV: &str = "KAIROS_CASSETTE";
/// Where `record` writes; the test's cassette folder when unset.
pub const OUT_ENV: &str = "KAIROS_CASSETTE_DIR";
/// The real key, read by the proxy only.
pub const KEY_ENV: &str = "ANTHROPIC_API_KEY";
/// The key Kairos is given in every mode. The proxy sends the real one instead.
pub const PLACEHOLDER_KEY: &str = "cassette-placeholder-key";

const REDACTED: &str = "[redacted]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Replay,
    Live,
    Record,
}

impl Mode {
    /// The mode [`MODE_ENV`] names. Panics on a value it does not know, so a typo cannot pass
    /// as a replay.
    pub fn from_env() -> Self {
        let value = std::env::var(MODE_ENV).unwrap_or_default();
        Self::parse(&value)
            .unwrap_or_else(|| panic!("{MODE_ENV}={value:?}: use replay, live or record"))
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "replay" => Some(Self::Replay),
            "live" => Some(Self::Live),
            "record" => Some(Self::Record),
            _ => None,
        }
    }

    /// Whether requests reach the real API (and the model's wording is not known in advance).
    pub fn is_real(self) -> bool {
        self != Self::Replay
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Replay => "replay",
            Self::Live => "live",
            Self::Record => "record",
        })
    }
}

/// Names the lane of a request body.
pub type LaneOf = Arc<dyn Fn(&Value) -> String + Send + Sync>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cassette {
    /// What the scenario is, for people reading the file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    #[serde(default)]
    pub exchanges: Vec<Exchange>,
}

/// One request and its response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Exchange {
    #[serde(default)]
    pub lane: String,
    #[serde(default, skip_serializing_if = "Expect::is_empty")]
    pub expect: Expect,
    /// 200 with `events`, or an error status with `body`.
    pub status: u16,
    /// The server-sent events of the response, as JSON.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Value>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
}

/// Loose checks on a request, so a replay fails when the conversation went somewhere else.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Expect {
    /// Each appears in the last user message (its text and its tool results).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_user_contains: Vec<String>,
    /// The last user message answers these tool calls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_results_for: Vec<String>,
    /// The request offers these tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools_offered: Vec<String>,
}

impl Expect {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// What does not hold for this request body; empty when it fits.
    pub fn check(&self, body: &Value) -> Vec<String> {
        let mut problems = Vec::new();
        let text = last_user_text(body);
        for wanted in &self.last_user_contains {
            if !text.contains(wanted.as_str()) {
                problems.push(format!("the last user message does not contain {wanted:?}"));
            }
        }
        let answered = tool_result_ids(body);
        for id in &self.tool_results_for {
            if !answered.contains(id) {
                problems.push(format!("no tool result for {id} (it answers {answered:?})"));
            }
        }
        let offered: Vec<&str> = body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        for name in &self.tools_offered {
            if !offered.contains(&name.as_str()) {
                problems.push(format!("the tool {name} is not offered"));
            }
        }
        problems
    }
}

impl Exchange {
    /// The usage the client ends up with: `message_start`'s, then `message_delta`'s on top.
    pub fn usage(&self) -> Map<String, Value> {
        let mut usage = Map::new();
        for event in &self.events {
            let source = match event["type"].as_str() {
                Some("message_start") => &event["message"]["usage"],
                Some("message_delta") => &event["usage"],
                _ => continue,
            };
            if let Value::Object(source) = source {
                merge(&mut usage, source);
            }
        }
        usage
    }

    /// What the agent loop books for this response when it runs `model`.
    pub fn cost_usd(&self, model: &str) -> f64 {
        if self.status == 200 { pricing::estimate_cost(model, &self.usage()) } else { 0.0 }
    }

    /// The model the response says it came from.
    pub fn model(&self) -> &str {
        self.events
            .iter()
            .find(|event| event["type"] == "message_start")
            .and_then(|event| event["message"]["model"].as_str())
            .unwrap_or("")
    }

    /// The names of the tools the response calls, in order.
    pub fn tool_calls(&self) -> Vec<String> {
        self.tool_uses()
            .iter()
            .filter_map(|call| call["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// The tool calls of the response as the client puts them together: `id`, `name` and the
    /// `input` streamed in pieces.
    pub fn tool_uses(&self) -> Vec<Value> {
        let mut calls: Vec<(Value, Value, String)> = Vec::new();
        for event in &self.events {
            match event["type"].as_str() {
                Some("content_block_start") if event["content_block"]["type"] == "tool_use" => {
                    let block = &event["content_block"];
                    calls.push((event["index"].clone(), block.clone(), String::new()));
                }
                Some("content_block_delta") if event["delta"]["type"] == "input_json_delta" => {
                    if let Some(call) = calls.iter_mut().find(|call| call.0 == event["index"]) {
                        call.2.push_str(event["delta"]["partial_json"].as_str().unwrap_or(""));
                    }
                }
                _ => {}
            }
        }
        calls
            .into_iter()
            .map(|(_, block, input)| {
                let input = serde_json::from_str(&input).unwrap_or_else(|_| block["input"].clone());
                json!({"id": block["id"], "name": block["name"], "input": input})
            })
            .collect()
    }

    fn reply(&self) -> MockReply {
        if self.status == 200 {
            MockReply::Stream(sse(&self.events))
        } else {
            let body = match &self.body {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            MockReply::Status { status: self.status, body }
        }
    }
}

impl Cassette {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|error| format!("{} is not a cassette: {error}", path.display()))
    }

    /// What the agent loop books for every response when it runs `model`.
    pub fn cost_usd(&self, model: &str) -> f64 {
        self.exchanges.iter().map(|exchange| exchange.cost_usd(model)).sum()
    }

    /// The file text: plain JSON with one event per line, so a person can read and diff it.
    pub fn to_text(&self) -> String {
        let mut out = String::from("{\n");
        if !self.about.is_empty() {
            out.push_str(&format!("  \"about\": {},\n", Value::from(self.about.as_str())));
        }
        out.push_str("  \"exchanges\": [");
        for (index, exchange) in self.exchanges.iter().enumerate() {
            out.push_str(if index == 0 { "\n    {\n" } else { ",\n    {\n" });
            let mut fields = vec![format!("\"lane\": {}", Value::from(exchange.lane.as_str()))];
            if !exchange.expect.is_empty() {
                let expect = serde_json::to_value(&exchange.expect).unwrap_or_default();
                fields.push(format!("\"expect\": {expect}"));
            }
            fields.push(format!("\"status\": {}", exchange.status));
            if !exchange.events.is_empty() {
                let events: Vec<String> =
                    exchange.events.iter().map(|event| format!("        {event}")).collect();
                fields.push(format!("\"events\": [\n{}\n      ]", events.join(",\n")));
            }
            if !exchange.body.is_null() {
                fields.push(format!("\"body\": {}", exchange.body));
            }
            let fields: Vec<String> = fields.iter().map(|field| format!("      {field}")).collect();
            out.push_str(&fields.join(",\n"));
            out.push_str("\n    }");
        }
        out.push_str(if self.exchanges.is_empty() { "]\n}\n" } else { "\n  ]\n}\n" });
        out
    }
}

/// The text of the last user message: its text blocks and its tool results.
pub fn last_user_text(body: &Value) -> String {
    let Some(message) = last_user(body) else { return String::new() };
    let mut parts = Vec::new();
    collect_text(&message["content"], &mut parts);
    parts.join("\n")
}

fn last_user(body: &Value) -> Option<&Value> {
    body["messages"].as_array()?.iter().rev().find(|message| message["role"] == "user")
}

fn collect_text(content: &Value, parts: &mut Vec<String>) {
    match content {
        Value::String(text) => parts.push(text.clone()),
        Value::Array(blocks) => {
            for block in blocks {
                match block["type"].as_str() {
                    Some("text") => {
                        parts.push(block["text"].as_str().unwrap_or_default().to_owned());
                    }
                    Some("tool_result") => collect_text(&block["content"], parts),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// The ids of the tool calls the last user message answers.
pub fn tool_result_ids(body: &Value) -> Vec<String> {
    last_user(body)
        .and_then(|message| message["content"].as_array())
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "tool_result")
        .filter_map(|block| block["tool_use_id"].as_str().map(str::to_owned))
        .collect()
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(max).collect();
    clipped.push('…');
    clipped
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serves a cassette (replay) or stands between Kairos and the real API (live, record).
pub struct CassetteServer {
    /// The address to give Kairos's client.
    pub base_url: String,
    mode: Mode,
    name: String,
    /// Where `record` writes.
    out: PathBuf,
    inner: Inner,
    finished: bool,
}

enum Inner {
    Replay { server: MockServer, state: Arc<Replay> },
    Proxy { state: Arc<Proxy>, task: tokio::task::JoinHandle<()> },
}

impl CassetteServer {
    /// Starts in the mode [`MODE_ENV`] names, for the cassette `<dir>/<name>.json`. `None`
    /// when that mode needs [`KEY_ENV`] and it is not set: the caller skips its test.
    pub async fn start(
        dir: impl Into<PathBuf>,
        name: &str,
        lane_of: impl Fn(&Value) -> String + Send + Sync + 'static,
    ) -> Option<Self> {
        Self::start_in(Mode::from_env(), dir, name, lane_of).await
    }

    pub async fn start_in(
        mode: Mode,
        dir: impl Into<PathBuf>,
        name: &str,
        lane_of: impl Fn(&Value) -> String + Send + Sync + 'static,
    ) -> Option<Self> {
        let dir = dir.into();
        let lane_of: LaneOf = Arc::new(lane_of);
        if mode == Mode::Replay {
            let path = dir.join(format!("{name}.json"));
            let cassette = Cassette::load(&path).unwrap_or_else(|error| panic!("{error}"));
            let state = Arc::new(Replay::new(name, cassette, lane_of));
            let responder = state.clone();
            let server =
                MockServer::start_with(move |body, before| responder.reply(body, before)).await;
            return Some(Self {
                base_url: server.base_url.clone(),
                mode,
                name: name.to_owned(),
                out: dir,
                inner: Inner::Replay { server, state },
                finished: false,
            });
        }
        let Some(key) = std::env::var(KEY_ENV).ok().filter(|key| !key.trim().is_empty()) else {
            println!("skipped: no {KEY_ENV} ({MODE_ENV}={mode}, cassette {name})");
            return None;
        };
        let out = std::env::var_os(OUT_ENV).map_or(dir, PathBuf::from);
        let key = key.trim().to_owned();
        Some(Self::proxy(mode, out, name, lane_of, key, DEFAULT_BASE_URL.to_owned()).await)
    }

    /// The proxy in front of `upstream`, which is the real API outside this module's tests.
    async fn proxy(
        mode: Mode,
        out: PathBuf,
        name: &str,
        lane_of: LaneOf,
        key: String,
        upstream: String,
    ) -> Self {
        let state = Arc::new(Proxy::new(key, upstream, lane_of));
        let (base_url, task) = state.clone().serve().await;
        Self {
            base_url,
            mode,
            name: name.to_owned(),
            out,
            inner: Inner::Proxy { state, task },
            finished: false,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The key to give Kairos's client: never the real one.
    pub fn api_key(&self) -> &'static str {
        PLACEHOLDER_KEY
    }

    /// Client options for this server: no retries on a replay (every request is one exchange),
    /// the usual retries against the real API.
    pub fn client_options(&self) -> ClientOptions {
        if self.mode.is_real() {
            ClientOptions { base_url: self.base_url.clone(), ..ClientOptions::default() }
        } else {
            ClientOptions {
                base_url: self.base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            }
        }
    }

    /// The cassette being replayed.
    pub fn cassette(&self) -> Option<&Cassette> {
        match &self.inner {
            Inner::Replay { state, .. } => Some(&state.cassette),
            Inner::Proxy { .. } => None,
        }
    }

    /// The requests received so far (bodies only, in memory).
    pub fn requests(&self) -> Vec<RecordedRequest> {
        match &self.inner {
            Inner::Replay { server, .. } => server.requests(),
            Inner::Proxy { state, .. } => lock(&state.requests).clone(),
        }
    }

    /// The requests a replay's cassette did not fit or had no answer for. Against the real API
    /// there are none: what the model did is judged by the test's outcomes.
    pub fn failures(&self) -> Vec<String> {
        match &self.inner {
            Inner::Replay { state, .. } => lock(&state.failures).clone(),
            Inner::Proxy { .. } => Vec::new(),
        }
    }

    /// Panics with the failures so far, if any. Call it while waiting, so a replay that went
    /// off its cassette fails with the reason instead of a timeout.
    pub fn check(&self) {
        let failures = self.failures();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Ends the run: a replay must have used every exchange; a recording is written (to
    /// [`OUT_ENV`] when set); a live run prints what it asked and spent.
    pub fn finish(mut self) {
        self.finished = true;
        self.check();
        match &self.inner {
            Inner::Replay { state, .. } => {
                let left = state.left();
                assert!(
                    left.is_empty(),
                    "cassette {}: never asked for: {}",
                    self.name,
                    left.join(", ")
                );
            }
            Inner::Proxy { state, .. } => {
                let cassette = state.cassette();
                let count = cassette.exchanges.len();
                let cost: f64 = cassette
                    .exchanges
                    .iter()
                    .map(|exchange| exchange.cost_usd(exchange.model()))
                    .sum();
                if self.mode == Mode::Record {
                    let path = self
                        .write(state, &cassette, &format!("{}.json", self.name))
                        .unwrap_or_else(|error| panic!("{error}"));
                    println!(
                        "cassette {}: recorded {count} exchanges (about ${cost:.4}) to {}",
                        self.name,
                        path.display()
                    );
                } else {
                    println!(
                        "cassette {}: live run, {count} exchanges, about ${cost:.4}; nothing written",
                        self.name
                    );
                }
            }
        }
    }

    /// Writes a recording, scrubbed. Refuses when the key is still in it, and deletes the file
    /// if it is found there on reading it back.
    fn write(&self, proxy: &Proxy, cassette: &Cassette, file: &str) -> Result<PathBuf, String> {
        let path = self.out.join(file);
        let text = scrub(&cassette.to_text(), &proxy.key);
        if contains_key(text.as_bytes(), &proxy.key) {
            return Err(format!(
                "cassette {}: the recording contains the API key; nothing was written",
                self.name
            ));
        }
        fs::create_dir_all(&self.out).and_then(|()| fs::write(&path, &text)).map_err(|error| {
            format!("cassette {}: cannot write {}: {error}", self.name, path.display())
        })?;
        // Read back what is on disk, as the exam does with its records.
        if fs::read(&path).is_ok_and(|bytes| contains_key(&bytes, &proxy.key)) {
            let _ = fs::remove_file(&path);
            return Err(format!(
                "cassette {}: the written file contained the API key; deleted",
                self.name
            ));
        }
        Ok(path)
    }
}

impl Drop for CassetteServer {
    fn drop(&mut self) {
        if let Inner::Proxy { state, task } = &self.inner {
            task.abort();
            // A recording whose test failed is kept apart, to see what the model did.
            if self.mode == Mode::Record && !self.finished && std::thread::panicking() {
                let cassette = state.cassette();
                match self.write(state, &cassette, &format!("{}.failed.json", self.name)) {
                    Ok(path) => {
                        println!(
                            "cassette {}: the test failed; recording kept at {}",
                            self.name,
                            path.display()
                        );
                    }
                    Err(error) => println!("{error}"),
                }
            }
        }
    }
}

struct Replay {
    name: String,
    cassette: Cassette,
    lane_of: LaneOf,
    /// Per lane, the exchanges not served yet, with their place in the file.
    queues: Mutex<HashMap<String, VecDeque<usize>>>,
    failures: Mutex<Vec<String>>,
}

impl Replay {
    fn new(name: &str, cassette: Cassette, lane_of: LaneOf) -> Self {
        let mut queues: HashMap<String, VecDeque<usize>> = HashMap::new();
        for (index, exchange) in cassette.exchanges.iter().enumerate() {
            queues.entry(exchange.lane.clone()).or_default().push_back(index);
        }
        Self {
            name: name.to_owned(),
            cassette,
            lane_of,
            queues: Mutex::new(queues),
            failures: Mutex::new(Vec::new()),
        }
    }

    fn reply(&self, body: &Value, before: usize) -> MockReply {
        let lane = (self.lane_of)(body);
        let said = clip(&last_user_text(body), 400);
        let next = lock(&self.queues).get_mut(&lane).and_then(VecDeque::pop_front);
        let Some(index) = next else {
            return self.fail(format!(
                "request {} (lane {lane:?}) has no exchange left; its last user message: {said}",
                before + 1
            ));
        };
        let exchange = &self.cassette.exchanges[index];
        let problems = exchange.expect.check(body);
        if !problems.is_empty() {
            return self.fail(format!(
                "exchange {} (lane {lane:?}) does not fit request {}: {}; its last user message: {said}",
                index + 1,
                before + 1,
                problems.join("; ")
            ));
        }
        exchange.reply()
    }

    /// Notes the failure and answers with an error the client does not retry.
    fn fail(&self, message: String) -> MockReply {
        let message = format!("cassette {}: {message}", self.name);
        lock(&self.failures).push(message.clone());
        MockReply::status(400, "invalid_request_error", &message)
    }

    fn left(&self) -> Vec<String> {
        let queues = lock(&self.queues);
        let mut left: Vec<usize> = queues.values().flatten().copied().collect();
        left.sort_unstable();
        left.iter()
            .map(|&index| {
                format!("exchange {} (lane {:?})", index + 1, self.cassette.exchanges[index].lane)
            })
            .collect()
    }
}

/// The recording proxy. Holds the key; has no `Debug`, so it cannot be printed.
struct Proxy {
    key: String,
    upstream: String,
    http: reqwest::Client,
    lane_of: LaneOf,
    exchanges: Mutex<Vec<Pending>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

/// An exchange as it streams: the response bytes grow while the client reads them.
struct Pending {
    lane: String,
    tool_results: Vec<String>,
    status: u16,
    raw: Arc<Mutex<Vec<u8>>>,
}

impl Proxy {
    fn new(key: String, upstream: String, lane_of: LaneOf) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(600))
            .build()
            .unwrap_or_default();
        Self {
            key,
            upstream,
            http,
            lane_of,
            exchanges: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
        }
    }

    async fn serve(self: Arc<Self>) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route("/v1/messages", post(forward))
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
            .with_state(self);
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind cassette proxy");
        let addr = listener.local_addr().expect("cassette proxy address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), task)
    }

    /// The exchanges so far as a cassette. Answers the client retried (overload, a stream
    /// that broke off) are left out, since a replay does not retry.
    fn cassette(&self) -> Cassette {
        let exchanges = lock(&self.exchanges);
        let mut out = Vec::new();
        for pending in exchanges.iter() {
            let raw = lock(&pending.raw).clone();
            if pending.status == 0 || retryable(pending.status) {
                continue;
            }
            let mut exchange = Exchange {
                lane: pending.lane.clone(),
                expect: Expect {
                    tool_results_for: pending.tool_results.clone(),
                    ..Expect::default()
                },
                status: pending.status,
                events: Vec::new(),
                body: Value::Null,
            };
            if pending.status == 200 {
                exchange.events = events_of(&raw);
                let broken = exchange.events.iter().any(|event| event["type"] == "error")
                    || exchange.events.last().is_none_or(|event| event["type"] != "message_stop");
                if broken {
                    continue;
                }
                for name in exchange.tool_calls() {
                    if !exchange.expect.tools_offered.contains(&name) {
                        exchange.expect.tools_offered.push(name);
                    }
                }
            } else {
                exchange.body = serde_json::from_slice(&raw)
                    .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
            }
            out.push(exchange);
        }
        Cassette { about: String::new(), exchanges: out }
    }
}

/// Statuses the client retries.
fn retryable(status: u16) -> bool {
    matches!(status, 408 | 409 | 429) || status >= 500
}

/// The JSON events of a recorded stream, without keep-alive pings.
fn events_of(raw: &[u8]) -> Vec<Value> {
    let mut decoder = SseDecoder::default();
    let mut events = decoder.push(raw);
    events.extend(decoder.finish());
    events
        .into_iter()
        .filter_map(|event| serde_json::from_str::<Value>(&event.data).ok())
        .filter(|event| event["type"] != "ping")
        .collect()
}

async fn forward(State(proxy): State<Arc<Proxy>>, headers: HeaderMap, body: Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let raw = Arc::new(Mutex::new(Vec::new()));
    let index = {
        let mut exchanges = lock(&proxy.exchanges);
        exchanges.push(Pending {
            lane: (proxy.lane_of)(&request),
            tool_results: tool_result_ids(&request),
            status: 0,
            raw: raw.clone(),
        });
        exchanges.len() - 1
    };
    lock(&proxy.requests).push(RecordedRequest { headers: HashMap::new(), body: request });

    let mut upstream = proxy
        .http
        .post(format!("{}/v1/messages", proxy.upstream.trim_end_matches('/')))
        .header("x-api-key", &proxy.key)
        .header("content-type", "application/json")
        .body(body);
    for name in ["anthropic-version", "anthropic-beta"] {
        if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
            upstream = upstream.header(name, value);
        }
    }
    let response = match upstream.send().await {
        Ok(response) => response,
        Err(error) => {
            // A 502, which the client retries. The error names the URL, never the headers.
            let message = format!("the real API could not be reached: {error}");
            println!("cassette proxy: {message}");
            lock(&proxy.exchanges)[index].status = StatusCode::BAD_GATEWAY.as_u16();
            let body = json!({"type": "error", "error": {"type": "api_error", "message": message}});
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap_or_default();
        }
    };
    let status = response.status().as_u16();
    lock(&proxy.exchanges)[index].status = status;
    let mut builder = Response::builder().status(status);
    for name in ["content-type", "retry-after", "request-id"] {
        if let Some(value) = response.headers().get(name).and_then(|value| value.to_str().ok()) {
            builder = builder.header(name, value);
        }
    }
    let sink = raw;
    let stream = response.bytes_stream().map(move |chunk| {
        if let Ok(bytes) = &chunk {
            lock(&sink).extend_from_slice(bytes);
        }
        chunk
    });
    builder.body(Body::from_stream(stream)).unwrap_or_default()
}

/// Removes the key and anything shaped like an Anthropic key.
fn scrub(text: &str, key: &str) -> String {
    let text = if key.len() >= 8 { text.replace(key, REDACTED) } else { text.to_owned() };
    const PREFIX: &str = "sk-ant-";
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find(PREFIX) {
        out.push_str(&rest[..at]);
        out.push_str(REDACTED);
        let tail = &rest[at + PREFIX.len()..];
        let end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn contains_key(haystack: &[u8], key: &str) -> bool {
    let needle = key.as_bytes();
    needle.len() >= 8 && haystack.windows(needle.len()).any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::message_stream;

    fn exchange(lane: &str, expect: Expect, blocks: Vec<Value>, stop: &str) -> Exchange {
        let text = message_stream(blocks, stop);
        Exchange {
            lane: lane.to_owned(),
            expect,
            status: 200,
            events: events_of(text.as_bytes()),
            body: Value::Null,
        }
    }

    fn body(last_user: Value, tools: &[&str]) -> Value {
        let tools: Vec<Value> = tools.iter().map(|name| json!({"name": name})).collect();
        json!({"messages": [{"role": "user", "content": "opener"}, {"role": "assistant", "content": "a"}, last_user], "tools": tools})
    }

    #[test]
    fn modes_parse_and_unknown_values_are_refused() {
        assert_eq!(Mode::parse(""), Some(Mode::Replay));
        assert_eq!(Mode::parse(" Record "), Some(Mode::Record));
        assert_eq!(Mode::parse("live"), Some(Mode::Live));
        assert_eq!(Mode::parse("replay"), Some(Mode::Replay));
        assert_eq!(Mode::parse("recrod"), None);
        assert!(Mode::Live.is_real() && !Mode::Replay.is_real());
    }

    #[test]
    fn expectations_read_the_last_user_message_and_the_tools() {
        let expect = Expect {
            last_user_contains: vec!["보내 줘".to_owned()],
            tool_results_for: vec!["toolu_1".to_owned()],
            tools_offered: vec!["report".to_owned()],
        };
        let fits = body(
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "ok"}]},
                {"type": "text", "text": "메일 보내 줘"},
            ]}),
            &["report", "start_job"],
        );
        assert!(expect.check(&fits).is_empty(), "{:?}", expect.check(&fits));
        let off = body(json!({"role": "user", "content": "다른 말"}), &["start_job"]);
        assert_eq!(expect.check(&off).len(), 3, "{:?}", expect.check(&off));
    }

    #[test]
    fn usage_and_cost_follow_the_client() {
        let stream = message_stream(vec![json!({"type": "text", "text": "hi"})], "end_turn");
        let exchange = Exchange {
            lane: String::new(),
            expect: Expect::default(),
            status: 200,
            events: events_of(stream.as_bytes()),
            body: Value::Null,
        };
        assert_eq!(exchange.usage()["input_tokens"], 100);
        assert_eq!(exchange.usage()["output_tokens"], 50);
        let expected = pricing::estimate_cost(
            "claude-opus-5-5",
            json!({"input_tokens": 100, "output_tokens": 50}).as_object().expect("map"),
        );
        assert!((exchange.cost_usd("claude-opus-5-5") - expected).abs() < 1e-12);
        assert_eq!(exchange.model(), "claude-opus-5-5");
    }

    #[test]
    fn the_file_text_reads_back_as_the_same_cassette() {
        let cassette = Cassette {
            about: "둘".to_owned(),
            exchanges: vec![
                exchange(
                    "desk",
                    Expect { last_user_contains: vec!["안녕".to_owned()], ..Expect::default() },
                    vec![
                        json!({"type": "tool_use", "id": "t", "name": "report", "input": {"a": 1}}),
                    ],
                    "tool_use",
                ),
                Exchange {
                    lane: "job".to_owned(),
                    expect: Expect::default(),
                    status: 400,
                    events: Vec::new(),
                    body: json!({"type": "error"}),
                },
            ],
        };
        let text = cassette.to_text();
        let back: Cassette = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(back.to_text(), text);
        assert_eq!(back.exchanges[0].tool_calls(), ["report"]);
        assert_eq!(
            back.exchanges[0].tool_uses(),
            [json!({"id": "t", "name": "report", "input": {"a": 1}})]
        );
        // One event per line.
        assert!(
            text.lines().any(|line| line.trim_start().starts_with("{\"type\":\"message_stop\"}"))
        );
        assert_eq!(Cassette::default().to_text(), "{\n  \"exchanges\": []\n}\n");
    }

    #[test]
    fn scrubbing_drops_the_key_and_key_shaped_strings() {
        let key = "sk-ant-api03-SECRETsecret_123";
        let text = format!("a {key} b sk-ant-other-KEY9 c x-sk-ant- d");
        let clean = scrub(&text, key);
        assert!(!clean.contains("SECRET") && !clean.contains("KEY9"), "{clean}");
        assert_eq!(clean, "a [redacted] b [redacted] c x-[redacted] d");
        assert!(contains_key(text.as_bytes(), key) && !contains_key(clean.as_bytes(), key));
        assert!(!contains_key(b"short", "abc"));
    }

    #[tokio::test]
    async fn a_replay_serves_each_lane_in_order_and_names_what_does_not_fit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let text = |blocks: &str| vec![json!({"type": "text", "text": blocks})];
        let cassette = Cassette {
            about: String::new(),
            exchanges: vec![
                exchange("a", Expect::default(), text("a1"), "end_turn"),
                exchange("b", Expect::default(), text("b1"), "end_turn"),
                exchange(
                    "a",
                    Expect { last_user_contains: vec!["둘째".to_owned()], ..Expect::default() },
                    text("a2"),
                    "end_turn",
                ),
            ],
        };
        fs::write(dir.path().join("c.json"), cassette.to_text()).expect("write");
        // The lane is what the message says before its colon.
        let lane = |body: &Value| {
            let said = last_user_text(body);
            said.split_once(':').map(|(lane, _)| lane.to_owned()).unwrap_or_default()
        };
        let server = CassetteServer::start_in(Mode::Replay, dir.path(), "c", lane)
            .await
            .expect("replay starts");
        assert_eq!(server.api_key(), PLACEHOLDER_KEY);
        let client = crate::Client::new(server.api_key(), server.client_options()).expect("client");
        let ask = |text: &str| {
            crate::MessageRequest::new(
                "claude-opus-5-5",
                100,
                vec![crate::Message::user_text(text)],
            )
        };
        let b = client.stream(&ask("b: x"), &mut |_| {}).await.expect("b1");
        assert_eq!(b.answer_text(), "b1");
        let a = client.stream(&ask("a: 첫째"), &mut |_| {}).await.expect("a1");
        assert_eq!(a.answer_text(), "a1");
        assert!(client.stream(&ask("a: 셋째"), &mut |_| {}).await.is_err());
        let failures = server.failures();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].contains("exchange 3") && failures[0].contains("둘째"), "{failures:?}");
        assert!(client.stream(&ask("b: y"), &mut |_| {}).await.is_err());
        assert!(server.failures()[1].contains("no exchange left"), "{:?}", server.failures());
        assert_eq!(server.requests().len(), 4);
    }

    #[tokio::test]
    async fn a_replay_that_leaves_exchanges_unused_fails_at_the_end() {
        let dir = tempfile::tempdir().expect("temp dir");
        let cassette = Cassette {
            about: String::new(),
            exchanges: vec![exchange(
                "",
                Expect::default(),
                vec![json!({"type": "text", "text": "x"})],
                "end_turn",
            )],
        };
        fs::write(dir.path().join("c.json"), cassette.to_text()).expect("write");
        let server = CassetteServer::start_in(Mode::Replay, dir.path(), "c", |_| String::new())
            .await
            .expect("replay starts");
        let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| server.finish()));
        let message = finished.expect_err("unused exchange");
        let message = message.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(message.contains("never asked for: exchange 1"), "{message}");
    }

    /// Recording through the proxy, with a local mock standing in for the real API.
    #[tokio::test]
    async fn a_recording_keeps_the_answers_without_the_key_and_replays() {
        const KEY: &str = "sk-ant-test-0123456789SECRET";
        let upstream = MockServer::start(vec![
            MockReply::status(529, "overloaded_error", "Overloaded"),
            MockReply::Stream(message_stream(
                vec![
                    json!({"type": "text", "text": format!("I saw {KEY} somewhere.")}),
                    json!({"type": "tool_use", "id": "toolu_x", "name": "report", "input": {}}),
                ],
                "tool_use",
            )),
            MockReply::Stream(message_stream(
                vec![json!({"type": "text", "text": "끝"})],
                "end_turn",
            )),
        ])
        .await;
        let out = tempfile::tempdir().expect("temp dir");
        let lane = |body: &Value| {
            let said = last_user_text(body);
            if said.contains("tool result") { "two" } else { "one" }.to_owned()
        };
        let lane_of: LaneOf = Arc::new(lane);
        let server = CassetteServer::proxy(
            Mode::Record,
            out.path().to_path_buf(),
            "rec",
            lane_of.clone(),
            KEY.to_owned(),
            upstream.base_url.clone(),
        )
        .await;
        let options = ClientOptions {
            base_url: server.base_url.clone(),
            max_retries: 1,
            initial_backoff: Duration::from_millis(1),
        };
        let client = crate::Client::new(server.api_key(), options).expect("client");
        let mut first = crate::MessageRequest::new(
            "claude-opus-5-5",
            100,
            vec![crate::Message::user_text("hello")],
        );
        first.tools = vec![json!({"name": "report", "input_schema": {"type": "object"}})];
        let mut second = first.clone();
        second.messages.push(crate::Message {
            role: crate::Role::Assistant,
            content: vec![crate::Block(
                json!({"type": "tool_use", "id": "toolu_x", "name": "report", "input": {}}),
            )],
        });
        second.messages.push(crate::Message {
            role: crate::Role::User,
            content: vec![crate::Block::tool_result("toolu_x", "tool result", false)],
        });
        let answer = client.stream(&first, &mut |_| {}).await.expect("after one retry");
        assert!(answer.answer_text().contains(KEY));
        client.stream(&second, &mut |_| {}).await.expect("second");
        // The real key went upstream; Kairos only ever had the placeholder.
        let seen = upstream.requests();
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|r| r.header("x-api-key") == Some(KEY)));
        assert_eq!(seen[0].header("anthropic-version"), Some(crate::API_VERSION));
        assert!(server.requests().iter().all(|r| r.headers.is_empty()), "no headers are kept");
        server.finish();

        let text = fs::read_to_string(out.path().join("rec.json")).expect("written");
        assert!(!text.contains(KEY) && !text.contains("SECRET"), "{text}");
        assert!(text.contains("I saw [redacted] somewhere."), "{text}");
        let cassette = Cassette::load(&out.path().join("rec.json")).expect("loads");
        // The overloaded answer the client retried is left out.
        assert_eq!(cassette.exchanges.len(), 2);
        assert_eq!(cassette.exchanges[0].lane, "one");
        assert_eq!(cassette.exchanges[0].expect.tools_offered, ["report"]);
        assert_eq!(cassette.exchanges[1].lane, "two");
        assert_eq!(cassette.exchanges[1].expect.tool_results_for, ["toolu_x"]);

        // The recording replays: the same requests get the same (scrubbed) answers.
        let replay = CassetteServer::start_in(Mode::Replay, out.path(), "rec", lane)
            .await
            .expect("replay starts");
        let client = crate::Client::new(replay.api_key(), replay.client_options()).expect("client");
        let answer = client.stream(&first, &mut |_| {}).await.expect("first");
        assert_eq!(answer.answer_text(), "I saw [redacted] somewhere.");
        client.stream(&second, &mut |_| {}).await.expect("second");
        replay.finish();
    }

    #[tokio::test]
    async fn a_live_run_writes_nothing_and_a_failed_recording_is_kept_apart() {
        let upstream = MockServer::start(vec![
            MockReply::Stream(message_stream(
                vec![json!({"type": "text", "text": "a"})],
                "end_turn",
            )),
            MockReply::Stream(message_stream(
                vec![json!({"type": "text", "text": "b"})],
                "end_turn",
            )),
        ])
        .await;
        let out = tempfile::tempdir().expect("temp dir");
        let request = crate::MessageRequest::new(
            "claude-opus-5-5",
            100,
            vec![crate::Message::user_text("hi")],
        );
        for mode in [Mode::Live, Mode::Record] {
            let lane_of: LaneOf = Arc::new(|_: &Value| String::new());
            let server = CassetteServer::proxy(
                mode,
                out.path().to_path_buf(),
                "run",
                lane_of,
                "sk-ant-test-key-material".to_owned(),
                upstream.base_url.clone(),
            )
            .await;
            assert_eq!(server.client_options().max_retries, ClientOptions::default().max_retries);
            let options = ClientOptions { max_retries: 0, ..server.client_options() };
            let client = crate::Client::new(server.api_key(), options).expect("client");
            client.stream(&request, &mut |_| {}).await.expect("answer");
            if mode == Mode::Live {
                server.finish();
            } else {
                // The test fails while the recording is open.
                let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let _server = server;
                    panic!("the journey failed");
                }));
                assert!(failed.is_err());
            }
        }
        let names: Vec<String> = fs::read_dir(out.path())
            .expect("dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["run.failed.json"]);
        let kept = Cassette::load(&out.path().join("run.failed.json")).expect("loads");
        assert_eq!(kept.exchanges.len(), 1);
    }

    #[tokio::test]
    async fn live_and_record_skip_without_a_key() {
        // Only meaningful where the key is absent, as in CI's test job.
        if std::env::var(KEY_ENV).is_ok_and(|key| !key.trim().is_empty()) {
            return;
        }
        let dir = tempfile::tempdir().expect("temp dir");
        for mode in [Mode::Live, Mode::Record] {
            let server =
                CassetteServer::start_in(mode, dir.path(), "none", |_| String::new()).await;
            assert!(server.is_none());
        }
        assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 0, "nothing written");
    }
}
