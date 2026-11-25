//! Live probes: asks the real API, once, whether each thing Kairos relies on works for a model.
//!
//! The model table says what Kairos expects; a probe checks it with a real (tiny) request. A
//! feature a model refuses is switched off for that model (the fallback takes over), and a model
//! that cannot answer a plain request leaves the list. Results are kept in `probes.json` so the
//! next start applies them without asking again.
//!
//! Nothing here runs without an API key, and every request is counted against the budget
//! through the usage ledger.

use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

use kairos_llm::{
    Block, Client, LlmError, Message, MessageRequest, Response,
    models::{Capability, Catalog, Finding, Model, Shape},
    pricing,
};
use kairos_tools::{
    fixtures::{self, PdfFont},
    reader,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::usage::Ledger;

pub const FILE: &str = "probes.json";
const CODE_WORD: &str = "PELICAN-77";
const PDF_CODE: &str = "KAIROS-4821";
/// Compaction cannot be triggered below this many input tokens.
const COMPACTION_TRIGGER: u32 = 50_000;

/// What a probe checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    /// Thinking with `display: "summarized"` and an effort level, as the agent sends them.
    Request,
    /// The small request (a title, a check): thinking off or short, text comes back.
    Small,
    /// A `role: "system"` message in the middle of the conversation.
    SystemMessage,
    /// A PDF `document` block inside a tool result.
    DocumentInToolResult,
    /// `fallbacks: "default"` with its beta.
    Fallbacks,
    /// The compaction request is accepted.
    CompactionAccepted,
    /// Compaction really runs, and its summary is read from the stream.
    CompactionDelta,
    /// The second identical request reads the cache.
    CacheRead,
}

impl Probe {
    pub const ALL: [Probe; 8] = [
        Self::Request,
        Self::Small,
        Self::SystemMessage,
        Self::DocumentInToolResult,
        Self::Fallbacks,
        Self::CompactionAccepted,
        Self::CompactionDelta,
        Self::CacheRead,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Small => "small_request",
            Self::SystemMessage => "system_message",
            Self::DocumentInToolResult => "document_in_tool_result",
            Self::Fallbacks => "fallbacks",
            Self::CompactionAccepted => "compaction_accepted",
            Self::CompactionDelta => "compaction_delta",
            Self::CacheRead => "cache_read",
        }
    }

    /// What the fallback is when the probe fails.
    pub fn fallback(self) -> &'static str {
        match self {
            Self::Request => "the model leaves the list",
            Self::Small => "none (titles and checks use the main request shape)",
            Self::SystemMessage => "the clock note goes into the user message as a text block",
            Self::DocumentInToolResult => "read_file returns extracted text instead of the PDF",
            Self::Fallbacks => "a refusal is reported as one",
            Self::CompactionAccepted | Self::CompactionDelta => "no compaction for the model",
            Self::CacheRead => "none (costs more, still works)",
        }
    }

    /// The feature a failure of this probe switches off.
    fn capability(self) -> Option<Capability> {
        match self {
            Self::Request => Some(Capability::Request),
            Self::SystemMessage => Some(Capability::SystemMessages),
            Self::DocumentInToolResult => Some(Capability::DocumentToolResults),
            Self::Fallbacks => Some(Capability::Fallbacks),
            Self::CompactionAccepted | Self::CompactionDelta => Some(Capability::Compaction),
            Self::Small | Self::CacheRead => None,
        }
    }
}

impl fmt::Display for Probe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    /// The API refused the feature, or accepted it and did not do it.
    Fail,
    /// The feature failed and the built-in fallback takes over.
    Fallback,
    /// The probe could not decide: network, rate limit, overload, a missing key.
    Error,
    Skipped,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "FAIL",
            Self::Fallback => "fallback-used",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub model: String,
    pub probe: Probe,
    pub verdict: Verdict,
    pub detail: String,
}

impl Outcome {
    fn new(model: &str, probe: Probe, verdict: Verdict, detail: impl Into<String>) -> Self {
        Self { model: model.to_owned(), probe, verdict, detail: detail.into() }
    }
}

/// What the probes cost and how the API answered.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counters {
    pub requests: u32,
    /// Answers that were HTTP 400 (the request was refused as invalid).
    pub http_400: u32,
    /// Other failures: network, overload, rate limits, authentication.
    pub other_errors: u32,
    pub cost_usd: f64,
}

/// Why a probe request produced no response.
#[derive(Debug)]
enum Refused {
    /// The API said the request is invalid: the feature is not accepted.
    Invalid(String),
    /// Something else went wrong; the probe cannot tell.
    Unknown(String),
    BudgetReached,
}

pub struct Prober<'a> {
    client: &'a Client,
    ledger: Ledger,
    start_usd: f64,
    cap_usd: f64,
    pub counters: Counters,
}

impl<'a> Prober<'a> {
    /// A prober that may spend `cap_usd` more than the ledger shows now.
    pub fn new(client: &'a Client, ledger: Ledger, cap_usd: f64) -> Self {
        let start_usd = ledger.today();
        Self { client, ledger, start_usd, cap_usd, counters: Counters::default() }
    }

    /// What the probes have spent so far, from the usage ledger.
    pub fn spent(&self) -> f64 {
        (self.ledger.today() - self.start_usd).max(0.0)
    }

    pub fn exhausted(&self) -> bool {
        self.spent() >= self.cap_usd
    }

    async fn send(&mut self, request: &MessageRequest) -> Result<Response, Refused> {
        if self.exhausted() {
            return Err(Refused::BudgetReached);
        }
        self.counters.requests += 1;
        match self.client.stream(request, &mut |_| {}).await {
            Ok(response) => {
                let cost = pricing::estimate_cost(&request.model, &response.usage);
                self.counters.cost_usd += cost;
                if let Err(error) = self.ledger.add_for(&request.model, cost) {
                    tracing::warn!(%error, "cannot record the cost of a probe request");
                }
                Ok(response)
            }
            Err(LlmError::Api { status: 400 | 422, message, .. }) => {
                self.counters.http_400 += 1;
                Err(Refused::Invalid(message))
            }
            Err(error) => {
                self.counters.other_errors += 1;
                Err(Refused::Unknown(error.to_string()))
            }
        }
    }

    /// Every probe that applies to `model`. `compaction_delta` runs only when asked, because it
    /// needs a request of about 60,000 tokens.
    pub async fn run_model(&mut self, model: &Model, compaction_delta: bool) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        for probe in Probe::ALL {
            let outcome = match probe {
                Probe::SystemMessage if !model.system_messages => {
                    skipped(model, probe, "the table says this model takes none")
                }
                Probe::DocumentInToolResult if !model.document_tool_results => {
                    skipped(model, probe, "the table says this model takes none")
                }
                Probe::Fallbacks if !model.fallbacks => {
                    skipped(model, probe, "the table says this model has none")
                }
                Probe::CompactionAccepted if !model.compaction => {
                    skipped(model, probe, "the table says this model has none")
                }
                Probe::CompactionDelta if !model.compaction => {
                    skipped(model, probe, "the table says this model has none")
                }
                Probe::CompactionDelta if !compaction_delta => {
                    skipped(model, probe, "runs on one model only")
                }
                _ => self.run(model, probe).await,
            };
            outcomes.push(outcome);
        }
        outcomes
    }

    /// One probe against one model.
    pub async fn run(&mut self, model: &Model, probe: Probe) -> Outcome {
        let result = match probe {
            Probe::Request => self.request(model).await,
            Probe::Small => self.small(model).await,
            Probe::SystemMessage => self.system_message(model).await,
            Probe::DocumentInToolResult => self.document(model).await,
            Probe::Fallbacks => self.fallbacks(model).await,
            Probe::CompactionAccepted => self.compaction_accepted(model).await,
            Probe::CompactionDelta => self.compaction_delta(model).await,
            Probe::CacheRead => self.cache_read(model).await,
        };
        match result {
            Ok(detail) => Outcome::new(&model.id, probe, Verdict::Pass, detail),
            Err(Failure::Wrong(detail)) | Err(Failure::Refused(Refused::Invalid(detail))) => {
                // A feature with a built-in fallback falls back; a plain request or a probe that
                // switches nothing off fails.
                let verdict = match probe.capability() {
                    Some(capability) if capability != Capability::Request => Verdict::Fallback,
                    _ => Verdict::Fail,
                };
                Outcome::new(&model.id, probe, verdict, detail)
            }
            Err(Failure::Refused(Refused::Unknown(detail))) => {
                Outcome::new(&model.id, probe, Verdict::Error, detail)
            }
            Err(Failure::Refused(Refused::BudgetReached)) => {
                Outcome::new(&model.id, probe, Verdict::Skipped, "the budget for probes is used up")
            }
        }
    }

    fn base(&self, model: &Model, messages: Vec<Message>) -> MessageRequest {
        let mut request = MessageRequest::new(&model.id, 4000, messages);
        model.shape(
            &mut request,
            &Shape {
                effort: "medium",
                compact_at_tokens: 0,
                refusal_fallback: false,
                relax_binding: false,
            },
        );
        request
    }

    async fn request(&mut self, model: &Model) -> Result<String, Failure> {
        let request = self.base(model, vec![Message::user_text("Reply with the single word: ok")]);
        let response = self.send(&request).await?;
        let text = answered(&response)?;
        let thinking = response.content.iter().any(|block| block.kind() == "thinking");
        Ok(format!(
            "answered {text:?}; thinking block {}",
            if thinking { "returned" } else { "not returned" }
        ))
    }

    async fn small(&mut self, model: &Model) -> Result<String, Failure> {
        let mut request = MessageRequest::new(
            &model.id,
            64,
            vec![Message::user_text("Reply with the single word: ok")],
        );
        model.shape_small(&mut request, 64);
        let response = self.send(&request).await?;
        let text = answered(&response)?;
        Ok(format!("answered {text:?} with max_tokens {}", request.max_tokens))
    }

    async fn system_message(&mut self, model: &Model) -> Result<String, Failure> {
        let request = self.base(
            model,
            vec![
                Message::user_text("What is the code word? Answer with the code word alone."),
                Message::system_text(format!("The code word is {CODE_WORD}.")),
            ],
        );
        let response = self.send(&request).await?;
        let text = answered(&response)?;
        if text.contains(CODE_WORD) {
            Ok("the note in the middle of the conversation was read".to_owned())
        } else {
            Err(Failure::Wrong(format!(
                "accepted, but the model did not use it (it said {text:?})"
            )))
        }
    }

    async fn document(&mut self, model: &Model) -> Result<String, Failure> {
        let pdf = fixtures::pdf(&[vec![format!("Probe code: {PDF_CODE}")]], PdfFont::Latin);
        let tool = reader::definition();
        let ask = Message::user_text(
            "Call read_file with the path probe.pdf, then tell me the probe code written in the document. Answer with the code alone.",
        );
        let mut first = self.base(model, vec![ask.clone()]);
        first.tools = vec![tool.clone()];
        let response = self.send(&first).await?;
        let Some(call) = response.tool_uses().first().map(|call| call.id.to_owned()) else {
            return Err(Failure::Refused(Refused::Unknown(
                "the model did not call read_file, so the document could not be offered".to_owned(),
            )));
        };
        let content = reader::Output {
            parts: vec![
                reader::Part::Text("File: probe.pdf (PDF, 1 pages)".to_owned()),
                reader::Part::Pdf { title: "probe.pdf".to_owned(), data: pdf },
            ],
        }
        .to_content();
        let mut second = self.base(
            model,
            vec![
                ask,
                Message::assistant(response.content_for_history()),
                Message::user(vec![Block::tool_result_content(&call, content, false)]),
            ],
        );
        second.tools = vec![tool];
        let answer = self.send(&second).await?;
        let text = answered(&answer)?;
        if text.contains(PDF_CODE) {
            Ok("the model read the PDF inside the tool result".to_owned())
        } else {
            Err(Failure::Wrong(format!(
                "accepted, but the model did not see the PDF (it said {text:?})"
            )))
        }
    }

    async fn fallbacks(&mut self, model: &Model) -> Result<String, Failure> {
        let mut request = MessageRequest::new(
            &model.id,
            4000,
            vec![Message::user_text("Reply with the single word: ok")],
        );
        model.shape(
            &mut request,
            &Shape {
                effort: "medium",
                compact_at_tokens: 0,
                refusal_fallback: true,
                relax_binding: false,
            },
        );
        if request.fallbacks.is_none() {
            return Err(Failure::Wrong("the request carried no fallbacks".to_owned()));
        }
        let response = self.send(&request).await?;
        answered(&response)?;
        Ok(format!("accepted; answered by {}", response.model))
    }

    async fn compaction_accepted(&mut self, model: &Model) -> Result<String, Failure> {
        let mut request = MessageRequest::new(
            &model.id,
            4000,
            vec![Message::user_text("Reply with the single word: ok")],
        );
        model.shape(
            &mut request,
            &Shape {
                effort: "medium",
                compact_at_tokens: 150_000,
                refusal_fallback: false,
                relax_binding: false,
            },
        );
        if request.context_management.is_none() {
            return Err(Failure::Wrong("the request carried no compaction setting".to_owned()));
        }
        let response = self.send(&request).await?;
        answered(&response)?;
        Ok("accepted (not triggered)".to_owned())
    }

    async fn compaction_delta(&mut self, model: &Model) -> Result<String, Failure> {
        let mut request = MessageRequest::new(
            &model.id,
            4000,
            vec![Message::user_text(format!(
                "{}\n\nReply with the single word: ok",
                filler(260_000)
            ))],
        );
        model.shape(
            &mut request,
            &Shape {
                effort: "low",
                compact_at_tokens: COMPACTION_TRIGGER,
                refusal_fallback: false,
                relax_binding: false,
            },
        );
        let response = self.send(&request).await?;
        let summary = response.content.iter().find(|block| block.kind() == "compaction");
        match summary {
            None => Err(Failure::Wrong(format!(
                "no compaction block came back for {} input tokens (trigger {COMPACTION_TRIGGER})",
                response.usage().input_tokens
            ))),
            Some(block) => {
                let text = block.0.get("content").and_then(Value::as_str).unwrap_or("");
                if text.trim().is_empty() {
                    Err(Failure::Wrong(
                        "a compaction block came back without a summary Kairos could read (the delta key names differ from content, summary and text)".to_owned(),
                    ))
                } else {
                    Ok(format!("the summary was read ({} characters)", text.chars().count()))
                }
            }
        }
    }

    async fn cache_read(&mut self, model: &Model) -> Result<String, Failure> {
        let mut request =
            self.base(model, vec![Message::user_text("Reply with the single word: ok")]);
        request.system =
            vec![Block::text(format!("You are a probe. Ignore this filler.\n{}", filler(30_000)))];
        request.cache_control = Some(json!({"type": "ephemeral"}));
        let first = self.send(&request).await?;
        answered(&first)?;
        let second = self.send(&request).await?;
        answered(&second)?;
        let (created, read) =
            (first.usage().cache_creation_input_tokens, second.usage().cache_read_input_tokens);
        if read > 0 {
            Ok(format!("request 1 wrote {created} tokens, request 2 read {read}"))
        } else {
            Err(Failure::Wrong(format!(
                "request 2 read nothing from the cache (request 1 wrote {created} tokens)"
            )))
        }
    }
}

fn skipped(model: &Model, probe: Probe, why: &str) -> Outcome {
    Outcome::new(&model.id, probe, Verdict::Skipped, why)
}

enum Failure {
    /// The API took the request and the result is wrong.
    Wrong(String),
    Refused(Refused),
}

impl From<Refused> for Failure {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

/// The text of a finished answer, or why it is no proof.
fn answered(response: &Response) -> Result<String, Failure> {
    let text = response.answer_text();
    if response.stop_reason.as_deref() == Some("refusal") {
        return Err(Failure::Refused(Refused::Unknown("the model declined the probe".to_owned())));
    }
    if text.trim().is_empty() {
        return Err(Failure::Wrong(format!(
            "no text came back (stop reason {})",
            response.stop_reason.as_deref().unwrap_or("none")
        )));
    }
    Ok(text.trim().chars().take(60).collect())
}

/// Deterministic text of about `chars` characters, for requests that must be long.
fn filler(chars: usize) -> String {
    let mut text = String::with_capacity(chars + 80);
    let mut line = 0u32;
    while text.len() < chars {
        line += 1;
        text.push_str(&format!(
            "Record {line:05}: the quick brown fox files report {line} with the totals checked twice.\n"
        ));
    }
    text
}

// --- what the probes found, kept between runs --------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Findings {
    /// When the probes ran, as text.
    #[serde(default)]
    pub checked_at: String,
    #[serde(default)]
    pub results: Vec<Outcome>,
}

impl Findings {
    /// What the catalog should change: only decided probes count (a network error decides
    /// nothing).
    pub fn to_findings(&self) -> Vec<Finding> {
        self.results
            .iter()
            .filter(|outcome| {
                matches!(outcome.verdict, Verdict::Pass | Verdict::Fail | Verdict::Fallback)
            })
            .filter_map(|outcome| {
                let capability = outcome.probe.capability()?;
                let model = if outcome.probe == Probe::CompactionDelta {
                    "*".to_owned()
                } else {
                    outcome.model.clone()
                };
                Some(Finding { model, capability, ok: outcome.verdict == Verdict::Pass })
            })
            .collect()
    }

    /// Replaces the stored results for the models in `fresh`, keeping those of other models.
    pub fn merge(&mut self, fresh: &[Outcome]) {
        let decided = |outcome: &Outcome| {
            matches!(outcome.verdict, Verdict::Pass | Verdict::Fail | Verdict::Fallback)
        };
        for outcome in fresh.iter().filter(|o| decided(o)) {
            self.results.retain(|old| !(old.model == outcome.model && old.probe == outcome.probe));
            self.results.push(outcome.clone());
        }
        self.checked_at = chrono::Local::now().to_rfc3339();
    }
}

pub fn path(data_root: &Path) -> PathBuf {
    data_root.join(FILE)
}

/// The stored results; none when the file is missing or unreadable.
pub fn load(file: &Path) -> Findings {
    fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save(file: &Path, findings: &Findings) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(findings).map_err(std::io::Error::other)?;
    fs::write(file, text)
}

/// The catalog with the stored probe results applied.
pub fn apply(catalog: &Catalog, file: &Path) -> Catalog {
    catalog.with_findings(&load(file).to_findings())
}

/// The cheapest model of the catalog that has compaction, for the probe that needs a long request.
pub fn cheapest_with_compaction(catalog: &Catalog, ids: &[String]) -> Option<String> {
    ids.iter()
        .filter(|id| catalog.find(id).compaction)
        .min_by(|a, b| {
            let cost = |id: &str| pricing::price_for(id).map_or(f64::MAX, |price| price.input);
            cost(a).total_cmp(&cost(b))
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use kairos_llm::{
        ClientOptions,
        testing::{MockReply, MockServer, message_stream, message_stream_with},
    };
    use std::time::Duration;

    use super::*;

    fn client(server: &MockServer) -> Client {
        Client::new(
            "test-key",
            ClientOptions {
                base_url: server.base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            },
        )
        .expect("client")
    }

    fn text_reply(text: &str) -> MockReply {
        MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
    }

    fn prober<'a>(client: &'a Client, dir: &Path, cap: f64) -> Prober<'a> {
        Prober::new(client, Ledger::new(dir.join("usage")), cap)
    }

    #[tokio::test]
    async fn a_refused_feature_is_a_fallback_and_is_remembered() {
        let temp = tempfile::tempdir().expect("temp");
        let server = MockServer::start(vec![MockReply::status(
            400,
            "invalid_request_error",
            "messages: role system is not allowed",
        )])
        .await;
        let client = client(&server);
        let mut prober = prober(&client, temp.path(), 5.0);
        let model = kairos_llm::models::find("claude-opus-5-5");
        let outcome = prober.run(&model, Probe::SystemMessage).await;
        assert_eq!(outcome.verdict, Verdict::Fallback, "{outcome:?}");
        assert!(outcome.detail.contains("not allowed"));
        assert_eq!((prober.counters.requests, prober.counters.http_400), (1, 1));

        let mut findings = Findings::default();
        findings.merge(&[outcome]);
        let file = path(temp.path());
        save(&file, &findings).expect("save");
        let catalog = apply(&Catalog::builtin(), &file);
        assert!(!catalog.find("claude-opus-5-5").system_messages);
        assert!(catalog.find("claude-opus-5-5").document_tool_results, "other features stay on");
    }

    #[tokio::test]
    async fn a_model_that_ignores_the_system_message_fails_the_probe() {
        let temp = tempfile::tempdir().expect("temp");
        let server = MockServer::start(vec![text_reply("I do not know")]).await;
        let client = client(&server);
        let mut prober = prober(&client, temp.path(), 5.0);
        let outcome =
            prober.run(&kairos_llm::models::find("claude-opus-5-5"), Probe::SystemMessage).await;
        assert_eq!(outcome.verdict, Verdict::Fallback);
        assert!(outcome.detail.contains("did not use it"), "{outcome:?}");
        let body = &server.requests()[0].body;
        assert_eq!(body["messages"][1]["role"], "system");
        assert!(body["messages"][1]["content"].is_string());
    }

    #[tokio::test]
    async fn the_note_is_read_and_the_pdf_round_trip_works() {
        let temp = tempfile::tempdir().expect("temp");
        let call = MockReply::Stream(message_stream(
            vec![
                json!({"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "probe.pdf"}}),
            ],
            "tool_use",
        ));
        let server =
            MockServer::start(vec![text_reply(CODE_WORD), call, text_reply(PDF_CODE)]).await;
        let client = client(&server);
        let mut prober = prober(&client, temp.path(), 5.0);
        let model = kairos_llm::models::find("claude-opus-5-5");
        assert_eq!(prober.run(&model, Probe::SystemMessage).await.verdict, Verdict::Pass);
        assert_eq!(prober.run(&model, Probe::DocumentInToolResult).await.verdict, Verdict::Pass);
        let requests = server.requests();
        let result = &requests[2].body["messages"][2]["content"][0];
        assert_eq!(result["type"], "tool_result");
        assert_eq!(result["content"][1]["type"], "document");
        assert_eq!(result["content"][1]["source"]["media_type"], "application/pdf");
    }

    #[tokio::test]
    async fn the_cache_probe_needs_a_read_on_the_second_request() {
        let temp = tempfile::tempdir().expect("temp");
        let usage = |read: u64| json!({"input_tokens": 100, "output_tokens": 5, "cache_creation_input_tokens": 7000, "cache_read_input_tokens": read});
        let stream = |read| {
            MockReply::Stream(message_stream_with(
                vec![json!({"type": "text", "text": "ok"})],
                json!({"stop_reason": "end_turn"}),
                usage(read),
            ))
        };
        let server = MockServer::start(vec![stream(0), stream(7000), stream(0), stream(0)]).await;
        let client = client(&server);
        let mut prober = prober(&client, temp.path(), 5.0);
        let model = kairos_llm::models::find("claude-opus-5-5");
        let ok = prober.run(&model, Probe::CacheRead).await;
        assert_eq!(ok.verdict, Verdict::Pass, "{ok:?}");
        let bad = prober.run(&model, Probe::CacheRead).await;
        assert_eq!(bad.verdict, Verdict::Fail, "{bad:?}");
        assert!(bad.detail.contains("read nothing"));
        // The two requests are the same bytes apart from nothing: that is what makes a read possible.
        let requests = server.requests();
        assert_eq!(requests[0].body, requests[1].body);
    }

    #[tokio::test]
    async fn compaction_must_return_a_summary_the_stream_parser_can_read() {
        let temp = tempfile::tempdir().expect("temp");
        let with_summary = MockReply::Stream(message_stream(
            vec![
                json!({"type": "compaction", "content": null}),
                json!({"type": "text", "text": "ok"}),
            ],
            "end_turn",
        ));
        // The mock cannot send a compaction delta, so the block carries its summary in the
        // start event; the probe only reads the accumulated block.
        let server = MockServer::start(vec![with_summary]).await;
        let client = client(&server);
        let mut prober = prober(&client, temp.path(), 5.0);
        let model = kairos_llm::models::find("claude-haiku-5-5");
        let outcome = prober.run(&model, Probe::CompactionDelta).await;
        assert_eq!(outcome.verdict, Verdict::Fallback, "{outcome:?}");
        assert!(outcome.detail.contains("without a summary"), "{outcome:?}");
        let request = &server.requests()[0].body;
        assert_eq!(
            request["context_management"]["edits"][0]["trigger"]["value"],
            COMPACTION_TRIGGER
        );
        assert!(
            request["messages"][0]["content"][0]["text"].as_str().expect("text").len() > 250_000
        );
    }

    #[tokio::test]
    async fn errors_other_than_400_decide_nothing_and_the_budget_stops_the_run() {
        let temp = tempfile::tempdir().expect("temp");
        let server =
            MockServer::start(vec![MockReply::status(529, "overloaded_error", "busy")]).await;
        let client = client(&server);
        let mut prober = prober(&client, temp.path(), 5.0);
        let model = kairos_llm::models::find("claude-opus-5-5");
        let outcome = prober.run(&model, Probe::Request).await;
        assert_eq!(outcome.verdict, Verdict::Error);
        assert_eq!((prober.counters.http_400, prober.counters.other_errors), (0, 1));
        let mut findings = Findings::default();
        findings.merge(&[outcome]);
        assert!(findings.to_findings().is_empty(), "an error is not a finding");

        // A spent budget refuses to send anything.
        let mut broke = Prober::new(&client, Ledger::new(temp.path().join("usage")), 0.0);
        let outcome = broke.run(&model, Probe::Request).await;
        assert_eq!(outcome.verdict, Verdict::Skipped);
        assert_eq!(broke.counters.requests, 0);
    }

    #[tokio::test]
    async fn every_request_is_recorded_in_the_ledger_and_counts_against_the_cap() {
        let temp = tempfile::tempdir().expect("temp");
        let reply = || {
            MockReply::Stream(message_stream_with(
                vec![json!({"type": "text", "text": "ok"})],
                json!({"stop_reason": "end_turn"}),
                json!({"input_tokens": 1_000_000, "output_tokens": 0}),
            ))
        };
        // One million input tokens on Opus 5.5 cost four dollars.
        let server = MockServer::start(vec![reply(), reply()]).await;
        let client = client(&server);
        let mut prober = prober(&client, temp.path(), 3.0);
        let model = kairos_llm::models::find("claude-opus-5-5");
        assert_eq!(prober.run(&model, Probe::Request).await.verdict, Verdict::Pass);
        assert!((prober.spent() - 4.0).abs() < 1e-6, "{}", prober.spent());
        assert!(prober.exhausted());
        let next = prober.run(&model, Probe::Small).await;
        assert_eq!(next.verdict, Verdict::Skipped);
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn stored_results_merge_by_model_and_probe() {
        let outcome = |model: &str, verdict| Outcome::new(model, Probe::Fallbacks, verdict, "x");
        let mut findings = Findings::default();
        findings.merge(&[outcome("a", Verdict::Fail), outcome("b", Verdict::Pass)]);
        findings.merge(&[outcome("a", Verdict::Pass), outcome("c", Verdict::Error)]);
        assert_eq!(findings.results.len(), 2);
        assert!(findings.to_findings().iter().all(|f| f.ok));
    }

    #[test]
    fn the_cheapest_compaction_row_is_chosen() {
        let catalog = Catalog::builtin();
        let ids = catalog.offered();
        assert_eq!(cheapest_with_compaction(&catalog, &ids).as_deref(), Some("claude-haiku-5-5"));
    }
}
